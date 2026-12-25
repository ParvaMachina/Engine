//! Province labels, and drawing the labels of a view.
//!
//! Province labels are straight text at the province's label anchor, placed in screen space.
//! A label is shown when the province is big enough on screen to hold its text (zoom decides),
//! larger provinces win overlaps, and each visible wrap copy of the province gets its own label.
//! Placement is pure ([`LabelLayer::place`] only measures text); [`LabelLayer::draw`] queues
//! glyphs into a [`DrawList`], which the caller renders in a pass after the map pass.
//!
//! A game that shows country names as well lays its labels out with
//! [`MapLabels`](crate::MapLabels) into a [`LabelFrame`] and hands that to
//! [`MapRenderer::set_labels`](crate::MapRenderer::set_labels), which draws it in the map pass.

use parva_gfx::wgpu;
use parva_gfx::{Batcher2d, Color, DrawList, Gpu, Resources};
use parva_map::{BakedMap, ProvinceId, ProvinceKind};
use parva_text::{DEFAULT_ATLAS_SIZE, GlyphAtlas, GlyphPose, GlyphRun, TextStyle, TextSystem};

use crate::MapRenderError;
use crate::camera::{Camera, Viewport};
use crate::country_labels::LabelLevel;

/// How labels look.
#[derive(Clone, Debug)]
pub struct LabelStyle {
    /// Font and size (logical pixels).
    pub text: TextStyle,
    /// Text colour.
    pub color: Color,
    /// Outline colour drawn under the text so it reads on any province colour.
    pub halo: Color,
    /// Gap kept between two labels, in logical pixels.
    pub padding: f32,
}

impl Default for LabelStyle {
    fn default() -> Self {
        Self {
            text: TextStyle::system_ui(12.0).bold(),
            color: Color::rgba(1.0, 1.0, 1.0, 1.0),
            halo: Color::rgba(0.0, 0.0, 0.0, 0.7),
            padding: 4.0,
        }
    }
}

/// A label that fits and does not collide, in physical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedLabel {
    /// The province.
    pub province: ProvinceId,
    /// Index of the province in `graph.provinces()`; selects the text.
    pub index: usize,
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Text width.
    pub width: f32,
    /// Text height.
    pub height: f32,
}

/// The label texts of a map and the placement rules.
#[derive(Clone, Debug)]
pub struct LabelLayer {
    style: LabelStyle,
    /// Text per province, indexed like `graph.provinces()`; `None` = no label.
    texts: Vec<Option<String>>,
    /// Province indices, biggest first (they win overlaps).
    order: Vec<usize>,
}

impl LabelLayer {
    /// Labels every land province with its key; water and impassable provinces get none. Use
    /// [`LabelLayer::set_text`] to give names.
    pub fn new(map: &BakedMap, style: LabelStyle) -> Self {
        let provinces = map.graph().provinces();
        let texts = provinces
            .iter()
            .map(|p| (p.kind == ProvinceKind::Land).then(|| p.key.clone()))
            .collect();
        let mut order: Vec<usize> = (0..provinces.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(provinces[i].pixel_count), provinces[i].id));
        Self {
            style,
            texts,
            order,
        }
    }

    /// The look of the labels.
    pub fn style(&self) -> &LabelStyle {
        &self.style
    }

    /// Replaces the look.
    pub fn set_style(&mut self, style: LabelStyle) {
        self.style = style;
    }

    /// Sets (or with `None` removes) a province's label text; returns whether the province exists.
    pub fn set_text(&mut self, map: &BakedMap, id: ProvinceId, text: Option<String>) -> bool {
        match map.graph().index_of(id) {
            Some(index) => {
                self.texts[index] = text;
                true
            }
            None => false,
        }
    }

    /// The text of a province's label.
    pub fn text_of(&self, index: usize) -> Option<&str> {
        self.texts.get(index)?.as_deref()
    }

    /// Decides which labels are shown for this view. `dpi` is the display scale factor.
    pub fn place(
        &self,
        map: &BakedMap,
        text: &mut TextSystem,
        camera: &Camera,
        viewport: Viewport,
        dpi: f32,
    ) -> Vec<PlacedLabel> {
        profiling::scope!("LabelLayer::place");
        let provinces = map.graph().provinces();
        let scale = camera.scale;
        let map_w = camera.map_width();
        let line = f64::from(self.style.text.size * dpi);
        let padding = self.style.padding * dpi;
        let mut placed: Vec<PlacedLabel> = Vec::new();
        for &index in &self.order {
            let Some(label) = self.texts[index].as_deref() else {
                continue;
            };
            let province = &provinces[index];
            // The province must be wide and tall enough on screen to hold a line of text.
            let aabb_w = f64::from(province.aabb[2] - province.aabb[0] + 1) * scale;
            let aabb_h = f64::from(province.aabb[3] - province.aabb[1] + 1) * scale;
            if aabb_h < line || aabb_w < line * 2.0 {
                continue;
            }
            let (cx, cy) = (
                f64::from(province.center[0]) + 0.5,
                f64::from(province.center[1]) + 0.5,
            );
            let sy = viewport.height / 2.0 + (cy - camera.center_y) * scale;
            if sy < -line || sy > viewport.height + line {
                continue;
            }
            let mut size = None;
            for k in camera.visible_copies(viewport, (cx, cx)) {
                let sx =
                    viewport.width / 2.0 + (cx + f64::from(k) * map_w - camera.center_x) * scale;
                let (width, height) =
                    *size.get_or_insert_with(|| text.measure(label, &self.style.text, None, dpi));
                if f64::from(width) > aabb_w {
                    break;
                }
                let rect = PlacedLabel {
                    province: province.id,
                    index,
                    x: sx as f32 - width / 2.0,
                    y: sy as f32 - height / 2.0,
                    width,
                    height,
                };
                let on_screen = rect.x + rect.width > 0.0
                    && rect.y + rect.height > 0.0
                    && f64::from(rect.x) < viewport.width
                    && f64::from(rect.y) < viewport.height;
                if on_screen && !placed.iter().any(|p| overlaps(p, &rect, padding)) {
                    placed.push(rect);
                }
            }
        }
        placed
    }

    /// Queues the glyphs of `placed` into `list` (halo first, then the text), rasterising glyphs
    /// the atlas does not hold yet. `dpi` must be the value given to [`LabelLayer::place`].
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        placed: &[PlacedLabel],
        gpu: &Gpu,
        resources: &mut Resources,
        atlas: &mut GlyphAtlas,
        text: &mut TextSystem,
        dpi: f32,
        list: &mut DrawList,
    ) -> Result<(), MapRenderError> {
        profiling::scope!("LabelLayer::draw");
        let halo = dpi.max(1.0);
        for label in placed {
            let Some(content) = self.text_of(label.index) else {
                continue;
            };
            let shaped = text.shape(content, &self.style.text, None, dpi);
            for (dx, dy) in [(-halo, 0.0), (halo, 0.0), (0.0, -halo), (0.0, halo)] {
                atlas.draw_text(
                    gpu,
                    resources,
                    list,
                    shaped,
                    (label.x + dx, label.y + dy),
                    self.style.halo,
                )?;
            }
            atlas.draw_text(
                gpu,
                resources,
                list,
                shaped,
                (label.x, label.y),
                self.style.color,
            )?;
        }
        Ok(())
    }
}

/// A label of a [`LabelFrame`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShownLabel {
    /// The name.
    pub text: String,
    /// Whether it names a country or a province.
    pub level: LabelLevel,
    /// Whether it follows a curve (never for a province).
    pub curved: bool,
    /// Font size in physical pixels.
    pub size: f32,
    /// What it covers on the screen: `[left, top, right, bottom]`, physical pixels.
    pub bounds: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct FrameGlyph {
    face: usize,
    id: u32,
    pose: GlyphPose,
    color: Color,
}

/// The labels of one view as glyphs on the screen. It is drawn only while the frame's camera
/// and size are the ones it was laid out for, so another view of the same renderer (a map
/// export) never shows labels that are out of place.
#[derive(Clone, Debug)]
pub struct LabelFrame {
    camera: Camera,
    viewport: Viewport,
    /// Fonts at the sizes used (their glyph lists are empty).
    faces: Vec<GlyphRun>,
    /// Outlines, all drawn before any text so that no outline covers a neighbour's letter.
    halos: Vec<FrameGlyph>,
    fills: Vec<FrameGlyph>,
    labels: Vec<ShownLabel>,
}

impl LabelFrame {
    pub(crate) fn new(camera: Camera, viewport: Viewport) -> Self {
        Self {
            camera,
            viewport,
            faces: Vec::new(),
            halos: Vec::new(),
            fills: Vec::new(),
            labels: Vec::new(),
        }
    }

    /// The camera the labels were laid out for.
    pub fn camera(&self) -> Camera {
        self.camera
    }

    /// The labels, in the order they were placed.
    pub fn labels(&self) -> &[ShownLabel] {
        &self.labels
    }

    /// The index of `run`'s font at `size`.
    pub(crate) fn face(&mut self, run: &GlyphRun, size: f32) -> usize {
        let same = |face: &GlyphRun| {
            face.font.data.id() == run.font.data.id()
                && face.font.index == run.font.index
                && face.font_size.to_bits() == size.to_bits()
                && face.coords == run.coords
        };
        if let Some(index) = self.faces.iter().position(same) {
            return index;
        }
        self.faces.push(GlyphRun {
            font: run.font.clone(),
            font_size: size,
            coords: run.coords.clone(),
            glyphs: Vec::new(),
            color: None,
            link: None,
        });
        self.faces.len() - 1
    }

    pub(crate) fn glyph(&mut self, face: usize, id: u32, pose: GlyphPose, color: Color) {
        self.fills.push(FrameGlyph {
            face,
            id,
            pose,
            color,
        });
    }

    /// The glyph once for every offset of the outline.
    pub(crate) fn halo(
        &mut self,
        face: usize,
        id: u32,
        pose: GlyphPose,
        offsets: &[(f32, f32)],
        color: Color,
    ) {
        for &(dx, dy) in offsets {
            let origin = [pose.origin[0] + dx, pose.origin[1] + dy];
            self.halos.push(FrameGlyph {
                face,
                id,
                pose: GlyphPose { origin, ..pose },
                color,
            });
        }
    }

    pub(crate) fn shown(&mut self, label: ShownLabel) {
        self.labels.push(label);
    }
}

/// The GPU side of the labels: an atlas and a batcher of their own.
struct LabelGpu {
    built_for: u64,
    resources: Resources,
    atlas: GlyphAtlas,
    batcher: Batcher2d,
}

/// The labels a renderer holds and draws.
#[derive(Default)]
pub(crate) struct LabelPass {
    frame: Option<LabelFrame>,
    /// The frame has not been uploaded yet.
    dirty: bool,
    /// The frame fits the view being drawn.
    visible: bool,
    gpu: Option<LabelGpu>,
}

impl LabelPass {
    pub(crate) fn set(&mut self, frame: Option<LabelFrame>) {
        self.frame = frame;
        self.dirty = true;
        self.visible = false;
    }

    pub(crate) fn frame(&self) -> Option<&LabelFrame> {
        self.frame.as_ref()
    }

    /// Uploads the glyphs when the frame is new (or the device is), for targets of `format`.
    pub(crate) fn prepare(
        &mut self,
        gpu: &Gpu,
        format: wgpu::TextureFormat,
        camera: &Camera,
        viewport: Viewport,
    ) -> Result<(), MapRenderError> {
        self.visible = self.frame.as_ref().is_some_and(|frame| {
            frame.camera == *camera && frame.viewport == viewport && !frame.fills.is_empty()
        });
        let Some(frame) = self.frame.as_ref().filter(|_| self.visible) else {
            return Ok(());
        };
        if self
            .gpu
            .as_ref()
            .is_none_or(|state| state.built_for != gpu.generation())
        {
            let mut resources = Resources::new();
            let atlas = GlyphAtlas::smooth(gpu, &mut resources, DEFAULT_ATLAS_SIZE)?;
            self.gpu = Some(LabelGpu {
                built_for: gpu.generation(),
                resources,
                atlas,
                batcher: Batcher2d::new(gpu, format)?,
            });
            self.dirty = true;
        }
        let Some(state) = self.gpu.as_mut().filter(|_| self.dirty) else {
            return Ok(());
        };
        state.resources.sync(gpu)?;
        // An atlas that fills up while the list is built starts over, and the glyphs queued
        // before that point at the wrong places: build the list once more.
        for _ in 0..2 {
            let resets = state.atlas.stats().resets;
            state
                .batcher
                .begin(viewport.width as u32, viewport.height as u32);
            for glyph in frame.halos.iter().chain(&frame.fills) {
                state.atlas.draw_glyph(
                    gpu,
                    &mut state.resources,
                    &mut state.batcher,
                    &frame.faces[glyph.face],
                    glyph.id,
                    &glyph.pose,
                    glyph.color,
                )?;
            }
            if state.atlas.stats().resets == resets {
                break;
            }
        }
        state.batcher.prepare(gpu, &state.resources)?;
        self.dirty = false;
        Ok(())
    }

    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(state) = self.gpu.as_ref().filter(|_| self.visible) {
            state.batcher.draw(pass);
        }
    }
}

fn overlaps(a: &PlacedLabel, b: &PlacedLabel, padding: f32) -> bool {
    a.x < b.x + b.width + padding
        && b.x < a.x + a.width + padding
        && a.y < b.y + b.height + padding
        && b.y < a.y + a.height + padding
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(x: f32, y: f32) -> PlacedLabel {
        PlacedLabel {
            province: ProvinceId(1),
            index: 0,
            x,
            y,
            width: 20.0,
            height: 10.0,
        }
    }

    #[test]
    fn overlap_includes_the_padding() {
        let a = label(0.0, 0.0);
        assert!(overlaps(&a, &label(10.0, 5.0), 0.0));
        assert!(!overlaps(&a, &label(21.0, 0.0), 0.0));
        assert!(overlaps(&a, &label(21.0, 0.0), 2.0));
        assert!(!overlaps(&a, &label(0.0, 30.0), 4.0));
    }
}
