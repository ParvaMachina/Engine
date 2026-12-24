//! Painting: the retained tree becomes a [`DrawList`], drawn by `parva_gfx`'s 2D batcher.
//!
//! The batcher already provides what a UI needs (rounded rectangles with borders, per-quad
//! clipping and glyph quads), so this crate keeps no pipeline or shader of its own.
//! [`paint`] is GPU-free: glyphs go through a [`GlyphSink`], which the real renderer backs with
//! the glyph atlas and tests back with a recorder. [`UiRenderer`] ties the pieces to a device.

use parva_gfx::{Batcher2d, Color, DrawList, GfxError, Gpu, Rect, Resources, wgpu};
use parva_text::{GlyphAtlas, ShapedText, TextError, TextSystem};
use taffy::NodeId;

use crate::layout::{rich_style, text_style};
use crate::rich::RichSpec;
use crate::style::pal;
use crate::tree::{Content, Tree};
use crate::ui::Ui;

/// Everything that can go wrong while preparing a frame.
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    /// The graphics layer failed.
    #[error(transparent)]
    Gfx(#[from] GfxError),
    /// The text layer failed.
    #[error(transparent)]
    Text(#[from] TextError),
}

/// Receives shaped text to draw. The glyph atlas is the real implementation.
pub trait GlyphSink {
    /// Queues `text` into `list` with its top-left corner at `origin`.
    fn text(&mut self, list: &mut DrawList, text: &ShapedText, origin: (f32, f32), color: Color);
}

/// Draws text through a [`GlyphAtlas`] on a device.
pub struct AtlasSink<'a> {
    /// The device.
    pub gpu: &'a Gpu,
    /// The registry holding the atlas texture.
    pub resources: &'a mut Resources,
    /// The atlas.
    pub atlas: &'a mut GlyphAtlas,
    /// The first failure, kept so the frame can report it.
    pub error: Option<TextError>,
}

impl GlyphSink for AtlasSink<'_> {
    fn text(&mut self, list: &mut DrawList, text: &ShapedText, origin: (f32, f32), color: Color) {
        if let Err(error) =
            self.atlas
                .draw_text(self.gpu, self.resources, list, text, origin, color)
            && self.error.is_none()
        {
            self.error = Some(error);
        }
    }
}

/// Interaction state that changes how nodes look.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintState {
    /// The node under the pointer.
    pub hovered: Option<NodeId>,
    /// The node the primary button went down on.
    pub pressed: Option<NodeId>,
    /// The link under the pointer: the rich text node and the link number in its text.
    pub link: Option<(NodeId, u32)>,
}

/// Records the whole tree into `list`. Call after layout.
pub fn paint(
    tree: &Tree,
    state: &PaintState,
    text: &mut TextSystem,
    sink: &mut dyn GlyphSink,
    list: &mut DrawList,
) {
    profiling::scope!("parva_ui::paint");
    let mut painter = Painter {
        tree,
        state,
        text,
        sink,
    };
    painter.node(tree.root(), 0.0, 0.0, list);
}

struct Painter<'a> {
    tree: &'a Tree,
    state: &'a PaintState,
    text: &'a mut TextSystem,
    sink: &'a mut dyn GlyphSink,
}

impl Painter<'_> {
    fn node(&mut self, id: NodeId, ox: f32, oy: f32, list: &mut DrawList) {
        if !self.tree.is_visible(id) {
            return;
        }
        let Some(data) = self.tree.data(id) else {
            return;
        };
        let local = self.tree.local_rect(id);
        let rect = Rect::new(ox + local.x, oy + local.y, local.w, local.h);
        // A clipping node entirely outside the clip in force hides its whole subtree.
        if data.visual.clip && rect.intersect(&list.clip()).is_empty() {
            return;
        }

        let visual = &data.visual;
        let fill = if self.state.pressed == Some(id) {
            visual.pressed_bg.or(visual.hover_bg).or(visual.bg)
        } else if self.state.hovered == Some(id) {
            visual.hover_bg.or(visual.bg)
        } else {
            visual.bg
        };
        list.rounded_rect(rect, visual.radius, fill, visual.border);

        match &data.content {
            Content::Text(spec)
                if !spec.text.is_empty() && !rect.intersect(&list.clip()).is_empty() =>
            {
                let style = text_style(spec).with_family(self.text.ui_family().clone());
                let shaped = self.text.shape(&spec.text, &style, spec.wrap, 1.0);
                let (_, height) = shaped.size();
                let x = (rect.x + spec.inset_x).round();
                let y = rect.y + ((rect.h - height) * 0.5).floor().max(0.0);
                list.push_clip(rect);
                self.sink.text(list, shaped, (x, y), spec.color);
                list.pop_clip();
            }
            Content::Rich(spec) => self.rich(id, rect, spec, list),
            _ => {}
        }

        if visual.clip {
            list.push_clip(rect);
        }
        for index in 0..self.tree.child_count(id) {
            if let Some(child) = self.tree.child_at(id, index) {
                self.node(child, rect.x, rect.y, list);
            }
        }
        if visual.clip {
            list.pop_clip();
        }
    }
}

impl Painter<'_> {
    /// Styled text: glyphs by colour layer, underlines, inline icons and the highlight under
    /// the hovered link.
    fn rich(&mut self, id: NodeId, rect: Rect, spec: &RichSpec, list: &mut DrawList) {
        if spec.rich.text.is_empty() || rect.intersect(&list.clip()).is_empty() {
            return;
        }
        let style = rich_style(spec).with_family(self.text.ui_family().clone());
        let shaped = self.text.shape_rich(&spec.rich, &style, spec.wrap, 1.0);
        let (_, height) = shaped.size();
        let x = (rect.x + spec.inset_x).round();
        let y = rect.y + ((rect.h - height) * 0.5).floor().max(0.0);
        list.push_clip(rect);
        if let Some((node, number)) = self.state.link
            && node == id
        {
            for link in shaped.link_rects().iter().filter(|r| r.link == number) {
                list.rounded_rect(
                    Rect::new(x + link.x, y + link.y, link.width, link.height),
                    2.0,
                    Some(spec.link_color.with_alpha_scaled(LINK_HIGHLIGHT)),
                    None,
                );
            }
        }
        if shaped.runs().iter().all(|run| run.color.is_none()) {
            self.sink.text(list, shaped, (x, y), spec.color);
        } else {
            // The atlas draws one colour at a time.
            for (color, layer) in shaped.color_layers() {
                self.sink
                    .text(list, &layer, (x, y), color.unwrap_or(spec.color));
            }
        }
        for line in shaped.underlines() {
            list.rounded_rect(
                Rect::new(x + line.x, y + line.y, line.width, line.thickness),
                0.0,
                Some(line.color.unwrap_or(spec.color)),
                None,
            );
        }
        for placed in shaped.inline_boxes() {
            let icon = Rect::new(x + placed.x, y + placed.y, placed.width, placed.height);
            let colour = usize::try_from(placed.id)
                .ok()
                .and_then(|index| spec.icons.get(index))
                .and_then(|(_, colour)| *colour);
            match colour {
                Some(colour) => list.rounded_rect(icon, ICON_RADIUS, Some(colour), None),
                // An icon the theme does not know shows as an empty box: visible, not silent.
                None => list.rounded_rect(icon, ICON_RADIUS, None, Some((pal::MUTED, 1.0))),
            }
        }
        list.pop_clip();
    }
}

/// Alpha of the highlight under the hovered link.
const LINK_HIGHLIGHT: f32 = 0.22;
/// Corner radius of an inline icon, in pixels.
const ICON_RADIUS: f32 = 3.0;

/// Owns what drawing the UI on a device needs: the 2D batcher and the glyph atlas.
pub struct UiRenderer {
    batcher: Batcher2d,
    atlas: GlyphAtlas,
}

impl UiRenderer {
    /// Creates the batcher for a target of `format` and the glyph atlas (in `resources`).
    pub fn new(
        gpu: &Gpu,
        resources: &mut Resources,
        format: wgpu::TextureFormat,
    ) -> Result<Self, UiError> {
        Ok(Self {
            batcher: Batcher2d::new(gpu, format)?,
            atlas: GlyphAtlas::new(gpu, resources, parva_text::DEFAULT_ATLAS_SIZE)?,
        })
    }

    /// Paints `ui` (already laid out) and uploads the frame. Call before the render pass;
    /// `resources` must have been synced for this frame.
    pub fn prepare(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        ui: &Ui,
        text: &mut TextSystem,
    ) -> Result<(), UiError> {
        profiling::scope!("UiRenderer::prepare");
        let (width, height) = ui.size();
        // Truncation is intended: the viewport is a whole number of pixels.
        self.batcher
            .begin(width.max(1.0) as u32, height.max(1.0) as u32);
        let mut sink = AtlasSink {
            gpu,
            resources,
            atlas: &mut self.atlas,
            error: None,
        };
        paint(
            ui.tree(),
            &ui.paint_state(),
            text,
            &mut sink,
            &mut self.batcher,
        );
        if let Some(error) = sink.error {
            return Err(error.into());
        }
        self.batcher.prepare(gpu, resources)?;
        Ok(())
    }

    /// Records the prepared frame into `pass`.
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.batcher.draw(pass);
    }

    /// Replaces the WGSL of the UI's quad batcher (`name` is `parva_gfx::QUAD_SHADER`) with
    /// `source`; the next frame draws with it. When the text does not compile or cannot make the
    /// pipelines, the error comes back and the old shader keeps drawing.
    ///
    /// # Errors
    ///
    /// The batcher's refusal ([`Batcher2d::reload_shader`]).
    pub fn reload_shader(&mut self, gpu: &Gpu, name: &str, source: &str) -> Result<(), UiError> {
        self.batcher.reload_shader(gpu, name, source)?;
        Ok(())
    }

    /// The batcher (statistics, the draw list of the last frame).
    pub fn batcher(&self) -> &Batcher2d {
        &self.batcher
    }

    /// The glyph atlas (statistics).
    pub fn atlas(&self) -> &GlyphAtlas {
        &self.atlas
    }
}
