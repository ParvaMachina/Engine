//! Province labels: straight text at the province's label anchor, placed in screen space.
//!
//! A label is shown when the province is big enough on screen to hold its text (zoom decides),
//! larger provinces win overlaps, and each visible wrap copy of the province gets its own label.
//! Placement is pure ([`LabelLayer::place`] only measures text); drawing queues glyphs into a
//! [`DrawList`], which the caller renders in a pass after the map pass. Curved labels are M3.

use parva_gfx::{Color, DrawList, Gpu, Resources};
use parva_map::{BakedMap, ProvinceId, ProvinceKind};
use parva_text::{GlyphAtlas, TextStyle, TextSystem};

use crate::MapRenderError;
use crate::camera::{Camera, Viewport};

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
