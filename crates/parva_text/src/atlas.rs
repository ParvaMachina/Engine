//! The glyph atlas: CPU rasterisation with swash into an R8 coverage texture, drawn as glyph
//! quads through the 2D batcher.
//!
//! Glyphs are rasterised at the run's physical font size without hinting and placed on whole
//! pixels. Rasterised glyphs are packed into shelves with a one-pixel gutter. When the atlas is
//! full it is cleared and refilled from the next glyph on ([`AtlasStats::resets`]); quads queued
//! earlier in the same frame keep their old texture coordinates and may show wrong texels for
//! that one frame, so a size is chosen that one frame of UI text never fills (the default,
//! 2048 x 2048, holds tens of thousands of glyphs). After a device loss the cache is dropped
//! with the texture and refills lazily.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use parva_gfx::{Color, DrawList, Gpu, Rect, Resources, TextureDesc, TextureId, wgpu};
use swash::FontRef;
use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;

use crate::TextError;
use crate::layout::{GlyphRun, ShapedText};

/// Default atlas edge in texels.
pub const DEFAULT_ATLAS_SIZE: u32 = 2048;

/// A rasterised glyph: coverage values and where the bitmap sits relative to the glyph origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphBitmap {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Offset of the bitmap's left edge from the glyph origin (positive right).
    pub left: i32,
    /// Offset of the bitmap's top edge above the baseline (positive up).
    pub top: i32,
    /// `width * height` coverage bytes, row by row.
    pub coverage: Vec<u8>,
}

/// CPU glyph rasteriser (swash), independent of the GPU.
pub struct GlyphRasterizer {
    context: ScaleContext,
}

impl Default for GlyphRasterizer {
    fn default() -> Self {
        Self::new()
    }
}

impl GlyphRasterizer {
    /// A rasteriser with empty caches.
    pub fn new() -> Self {
        Self {
            context: ScaleContext::new(),
        }
    }

    /// Rasterises `glyph_id` of the run's font at the run's size. `None` for glyphs without
    /// outline (spaces) or fonts swash cannot read.
    pub fn rasterize(&mut self, run: &GlyphRun, glyph_id: u32) -> Option<GlyphBitmap> {
        let font = FontRef::from_index(run.font.data.as_ref(), run.font.index as usize)?;
        let mut scaler = self
            .context
            .builder(font)
            .size(run.font_size)
            .hint(false)
            .normalized_coords(&run.coords)
            .build();
        let image = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, u16::try_from(glyph_id).ok()?)?;
        let (width, height) = (image.placement.width, image.placement.height);
        if width == 0 || height == 0 {
            return None;
        }
        Some(GlyphBitmap {
            width,
            height,
            left: image.placement.left,
            top: image.placement.top,
            coverage: image.data,
        })
    }
}

/// Atlas counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasStats {
    /// Glyphs rasterised and uploaded.
    pub glyphs_rasterized: u64,
    /// Times the atlas was full and cleared.
    pub resets: u64,
    /// Glyphs (and known-empty glyphs) currently cached.
    pub cached: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct GlyphKey {
    font_id: u64,
    font_index: u32,
    glyph: u32,
    size_bits: u32,
    /// 64-bit hash of the variation coordinates (empty for static fonts).
    coords_hash: u64,
}

#[derive(Clone, Copy)]
struct Placed {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    left: i32,
    top: i32,
}

/// The glyph atlas and its texture.
pub struct GlyphAtlas {
    texture: TextureId,
    size: u32,
    glyphs: BTreeMap<GlyphKey, Option<Placed>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_height: u32,
    rasterizer: GlyphRasterizer,
    texture_version: u64,
    stats: AtlasStats,
}

impl GlyphAtlas {
    /// Creates the atlas texture (R8, `size` x `size`) in `resources`.
    pub fn new(gpu: &Gpu, resources: &mut Resources, size: u32) -> Result<Self, TextError> {
        let texture = resources.create_texture(
            gpu,
            TextureDesc::new("glyph atlas", size, size, wgpu::TextureFormat::R8Unorm),
            None,
        )?;
        let texture_version = resources
            .texture(texture)
            .map_or(0, parva_gfx::TextureEntry::version);
        Ok(Self {
            texture,
            size,
            glyphs: BTreeMap::new(),
            shelf_x: 1,
            shelf_y: 1,
            shelf_height: 0,
            rasterizer: GlyphRasterizer::new(),
            texture_version,
            stats: AtlasStats::default(),
        })
    }

    /// The atlas texture.
    pub fn texture(&self) -> TextureId {
        self.texture
    }

    /// Counters.
    pub fn stats(&self) -> AtlasStats {
        AtlasStats {
            cached: self.glyphs.len(),
            ..self.stats
        }
    }

    fn clear(&mut self) {
        self.glyphs.clear();
        self.shelf_x = 1;
        self.shelf_y = 1;
        self.shelf_height = 0;
    }

    /// Reserves a `width` x `height` slot, clearing the atlas when it is full.
    fn allocate(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        if width + 2 > self.size || height + 2 > self.size {
            return None;
        }
        if self.shelf_x + width + 1 > self.size {
            self.shelf_x = 1;
            self.shelf_y += self.shelf_height + 1;
            self.shelf_height = 0;
        }
        if self.shelf_y + height + 1 > self.size {
            self.clear();
            self.stats.resets += 1;
        }
        let position = (self.shelf_x, self.shelf_y);
        self.shelf_x += width + 1;
        self.shelf_height = self.shelf_height.max(height);
        Some(position)
    }

    fn placed(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        run: &GlyphRun,
        glyph: u32,
    ) -> Result<Option<Placed>, TextError> {
        let mut hasher = DefaultHasher::new();
        run.coords.hash(&mut hasher);
        let coords_hash = hasher.finish();
        let key = GlyphKey {
            font_id: run.font.data.id(),
            font_index: run.font.index,
            glyph,
            size_bits: run.font_size.to_bits(),
            coords_hash,
        };
        if let Some(known) = self.glyphs.get(&key) {
            return Ok(*known);
        }
        let placed = match self.rasterizer.rasterize(run, glyph) {
            None => None,
            Some(bitmap) => match self.allocate(bitmap.width, bitmap.height) {
                // Larger than the whole atlas: draw nothing rather than fail the frame.
                None => None,
                Some((x, y)) => {
                    resources.write_texture(
                        gpu,
                        self.texture,
                        (x, y),
                        (bitmap.width, bitmap.height),
                        &bitmap.coverage,
                    )?;
                    self.stats.glyphs_rasterized += 1;
                    Some(Placed {
                        x,
                        y,
                        width: bitmap.width,
                        height: bitmap.height,
                        left: bitmap.left,
                        top: bitmap.top,
                    })
                }
            },
        };
        self.glyphs.insert(key, placed);
        Ok(placed)
    }

    /// Queues `text` into `list` with its top-left corner at `origin` (physical pixels),
    /// rasterising and uploading glyphs that are not in the atlas yet. The list's clip in force
    /// applies to the glyphs.
    pub fn draw_text(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        list: &mut DrawList,
        text: &ShapedText,
        origin: (f32, f32),
        color: Color,
    ) -> Result<(), TextError> {
        // Rebuild the texture if the device changed, without taking the sync report that the
        // caller's own `Resources::sync` still has to see.
        resources.ensure_built(gpu)?;
        let version = resources
            .texture(self.texture)
            .map_or(0, parva_gfx::TextureEntry::version);
        if version != self.texture_version {
            // The texture was recreated blank: forget what it held.
            self.clear();
            self.texture_version = version;
        }
        let inverse = 1.0 / self.size as f32;
        for run in text.runs() {
            for glyph in &run.glyphs {
                let Some(placed) = self.placed(gpu, resources, run, glyph.id)? else {
                    continue;
                };
                // Whole-pixel placement keeps glyph edges sharp (no hinting, no subpixel offset).
                let x = (origin.0 + glyph.x).round() + placed.left as f32;
                let y = (origin.1 + glyph.y).round() - placed.top as f32;
                list.glyph(
                    Rect::new(x, y, placed.width as f32, placed.height as f32),
                    [
                        placed.x as f32 * inverse,
                        placed.y as f32 * inverse,
                        (placed.x + placed.width) as f32 * inverse,
                        (placed.y + placed.height) as f32 * inverse,
                    ],
                    color,
                    self.texture,
                );
            }
        }
        Ok(())
    }
}
