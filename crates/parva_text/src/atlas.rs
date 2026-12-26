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
//!
//! A [smooth](GlyphAtlas::smooth) atlas is sampled with linear filtering and keeps a clear ring
//! around every glyph, so that a glyph can be drawn scaled and turned
//! ([`GlyphAtlas::draw_glyph`], the labels of a map). At scale one, unturned and on whole pixels
//! it gives the same picture as the sharp atlas.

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

/// Where one glyph goes when text is set glyph by glyph (scaled, along a curve).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphPose {
    /// The point of the screen (physical pixels) the glyph's anchor lands on.
    pub origin: [f32; 2],
    /// The anchor: this far right of the glyph's pen position on its baseline, in pixels of the
    /// size the glyph is rasterised at. The glyph turns about it.
    pub anchor: f32,
    /// Screen pixels per rasterised pixel.
    pub scale: f32,
    /// Rotation, radians, clockwise on screen.
    pub angle: f32,
}

impl GlyphPose {
    /// Where the centre of a bitmap lands, given its centre relative to the pen position
    /// (positive right and down, rasterised pixels).
    fn place(&self, x: f32, y: f32) -> [f32; 2] {
        let (x, y) = ((x - self.anchor) * self.scale, y * self.scale);
        let (sin, cos) = self.angle.sin_cos();
        [
            self.origin[0] + x * cos - y * sin,
            self.origin[1] + x * sin + y * cos,
        ]
    }
}

/// The bitmap with one clear texel on every side.
fn padded(bitmap: &GlyphBitmap) -> GlyphBitmap {
    let (width, height) = (bitmap.width + 2, bitmap.height + 2);
    let mut coverage = vec![0; width as usize * height as usize];
    let row = bitmap.width as usize;
    for (y, source) in bitmap.coverage.chunks_exact(row).enumerate() {
        let start = (y + 1) * width as usize + 1;
        coverage[start..start + row].copy_from_slice(source);
    }
    GlyphBitmap {
        width,
        height,
        left: bitmap.left - 1,
        top: bitmap.top + 1,
        coverage,
    }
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
    /// Linear filtering and a clear ring around every glyph.
    smooth: bool,
}

impl GlyphAtlas {
    /// Creates the atlas texture (R8, `size` x `size`) in `resources`.
    pub fn new(gpu: &Gpu, resources: &mut Resources, size: u32) -> Result<Self, TextError> {
        Self::build(gpu, resources, size, false)
    }

    /// As [`GlyphAtlas::new`], for glyphs that are scaled and turned: see the module
    /// documentation.
    pub fn smooth(gpu: &Gpu, resources: &mut Resources, size: u32) -> Result<Self, TextError> {
        Self::build(gpu, resources, size, true)
    }

    fn build(
        gpu: &Gpu,
        resources: &mut Resources,
        size: u32,
        smooth: bool,
    ) -> Result<Self, TextError> {
        let desc = TextureDesc::new("glyph atlas", size, size, wgpu::TextureFormat::R8Unorm);
        let desc = if smooth { desc.linear() } else { desc };
        let texture = resources.create_texture(gpu, desc, None)?;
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
            smooth,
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
        let mut bitmap = self.rasterizer.rasterize(run, glyph);
        if self.smooth {
            bitmap = bitmap.as_ref().map(padded);
        }
        let placed = match bitmap {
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
        self.refresh(gpu, resources)?;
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

    /// Queues one glyph of `face` (its font, size and variation; its glyphs and colour are not
    /// read) as `pose` says. Meant for a [smooth](GlyphAtlas::smooth) atlas.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_glyph(
        &mut self,
        gpu: &Gpu,
        resources: &mut Resources,
        list: &mut DrawList,
        face: &GlyphRun,
        glyph: u32,
        pose: &GlyphPose,
        color: Color,
    ) -> Result<(), TextError> {
        self.refresh(gpu, resources)?;
        let Some(placed) = self.placed(gpu, resources, face, glyph)? else {
            return Ok(());
        };
        let inverse = 1.0 / self.size as f32;
        // A smooth atlas draws half a texel inside its clear ring, so that filtering at the
        // edges of the quad never reads a neighbour.
        let inset = if self.smooth { 0.5 } else { 0.0 };
        let (width, height) = (
            placed.width as f32 - 2.0 * inset,
            placed.height as f32 - 2.0 * inset,
        );
        let centre = pose.place(
            placed.left as f32 + inset + width / 2.0,
            inset - placed.top as f32 + height / 2.0,
        );
        let (w, h) = (width * pose.scale, height * pose.scale);
        list.glyph_turned(
            Rect::new(centre[0] - w / 2.0, centre[1] - h / 2.0, w, h),
            [
                (placed.x as f32 + inset) * inverse,
                (placed.y as f32 + inset) * inverse,
                (placed.x as f32 + inset + width) * inverse,
                (placed.y as f32 + inset + height) * inverse,
            ],
            color,
            self.texture,
            pose.angle,
        );
        Ok(())
    }

    /// Rebuilds the texture if the device changed, without taking the sync report that the
    /// caller's own `Resources::sync` still has to see; a texture that came back blank is
    /// forgotten.
    fn refresh(&mut self, gpu: &Gpu, resources: &mut Resources) -> Result<(), TextError> {
        resources.ensure_built(gpu)?;
        let version = resources
            .texture(self.texture)
            .map_or(0, parva_gfx::TextureEntry::version);
        if version != self.texture_version {
            self.clear();
            self.texture_version = version;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_adds_a_clear_ring_and_keeps_the_place() {
        let bitmap = GlyphBitmap {
            width: 2,
            height: 1,
            left: 3,
            top: 5,
            coverage: vec![7, 9],
        };
        let ring = padded(&bitmap);
        assert_eq!((ring.width, ring.height), (4, 3));
        assert_eq!((ring.left, ring.top), (2, 6));
        assert_eq!(ring.coverage, [0, 0, 0, 0, 0, 7, 9, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_pose_scales_and_turns_about_the_anchor() {
        let pose = GlyphPose {
            origin: [100.0, 50.0],
            anchor: 4.0,
            scale: 2.0,
            angle: std::f32::consts::FRAC_PI_2,
        };
        // Ten right of the anchor becomes twenty down (clockwise, y grows downwards).
        let [x, y] = pose.place(14.0, 0.0);
        assert!(
            (x - 100.0).abs() < 1e-4 && (y - 70.0).abs() < 1e-4,
            "{x} {y}"
        );
        // Above the baseline becomes right of it.
        let [x, y] = pose.place(4.0, -3.0);
        assert!(
            (x - 106.0).abs() < 1e-4 && (y - 50.0).abs() < 1e-4,
            "{x} {y}"
        );
    }
}
