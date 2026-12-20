//! Shaping and layout through parley, and a cache of shaped text.
//!
//! Units: `size` and `max_width` are logical; `scale` is the display scale factor. Everything a
//! [`ShapedText`] reports is in physical pixels (logical times `scale`), which is what the glyph
//! atlas rasterises and the batcher draws.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;

use parley::{FontWeight, PositionedLayoutItem, StyleProperty};

use crate::fonts::{FamilyChoice, FontSystem};

/// Font size used when a style carries a size that is not a positive finite number.
const DEFAULT_SIZE: f32 = 16.0;

/// How a piece of text is styled. Equality compares the size by its bits, so a NaN size equals
/// itself (a cache keyed on styles must not treat the same request as new every time).
#[derive(Clone, Debug)]
pub struct TextStyle {
    /// Font family.
    pub family: FamilyChoice,
    /// Font size in logical pixels.
    pub size: f32,
    /// Weight on the CSS scale: 400 normal, 700 bold.
    pub weight: u16,
}

impl TextStyle {
    /// The system UI font at `size` logical pixels, normal weight.
    pub fn system_ui(size: f32) -> Self {
        Self {
            family: FamilyChoice::SystemUi,
            size,
            weight: 400,
        }
    }

    /// The same style in bold.
    #[must_use]
    pub fn bold(mut self) -> Self {
        self.weight = 700;
        self
    }

    /// The same style in another family.
    #[must_use]
    pub fn with_family(mut self, family: FamilyChoice) -> Self {
        self.family = family;
        self
    }
}

impl PartialEq for TextStyle {
    fn eq(&self, other: &Self) -> bool {
        self.family == other.family
            && self.size.to_bits() == other.size.to_bits()
            && self.weight == other.weight
    }
}

impl Hash for TextStyle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.family.hash(state);
        self.size.to_bits().hash(state);
        self.weight.hash(state);
    }
}

impl Hash for FamilyChoice {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        if let FamilyChoice::Named(name) = self {
            name.hash(state);
        }
    }
}

/// One shaped line.
#[derive(Clone, Debug, PartialEq)]
pub struct LineInfo {
    /// Byte range of the line in the source text.
    pub text_range: Range<usize>,
    /// Advance width of the line's content without hanging trailing whitespace, physical pixels.
    pub width: f32,
    /// Line height, physical pixels.
    pub height: f32,
    /// Distance from the top of the text block to the line's baseline, physical pixels.
    pub baseline: f32,
}

/// A glyph with its pen position, relative to the top-left corner of the text block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionedGlyph {
    /// Glyph index in the run's font; `0` is the font's "missing glyph".
    pub id: u32,
    /// Pen x, physical pixels.
    pub x: f32,
    /// Baseline y, physical pixels.
    pub y: f32,
}

/// A run of glyphs sharing one font, size and variation.
#[derive(Clone, Debug)]
pub struct GlyphRun {
    /// The font the glyphs index into.
    pub font: parley::FontData,
    /// Font size in physical pixels.
    pub font_size: f32,
    /// Normalised variable-font coordinates (empty for static fonts).
    pub coords: Vec<i16>,
    /// The glyphs.
    pub glyphs: Vec<PositionedGlyph>,
}

/// Shaped and laid-out text.
#[derive(Clone, Debug)]
pub struct ShapedText {
    width: f32,
    height: f32,
    scale: f32,
    lines: Vec<LineInfo>,
    runs: Vec<GlyphRun>,
}

impl ShapedText {
    /// Width of the widest line, physical pixels (rounded up to a whole pixel).
    pub fn width(&self) -> f32 {
        self.width
    }

    /// Height of the block, physical pixels (rounded up to a whole pixel).
    pub fn height(&self) -> f32 {
        self.height
    }

    /// `(width, height)` in physical pixels.
    pub fn size(&self) -> (f32, f32) {
        (self.width, self.height)
    }

    /// The scale factor the text was shaped for.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Lines, top to bottom.
    pub fn lines(&self) -> &[LineInfo] {
        &self.lines
    }

    /// Number of lines.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Glyph runs in paint order.
    pub fn runs(&self) -> &[GlyphRun] {
        &self.runs
    }

    /// Number of glyphs that fell back to the font's missing-glyph box (id 0).
    pub fn missing_glyph_count(&self) -> usize {
        self.runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .filter(|glyph| glyph.id == 0)
            .count()
    }

    /// Total number of glyphs.
    pub fn glyph_count(&self) -> usize {
        self.runs.iter().map(|run| run.glyphs.len()).sum()
    }
}

impl FontSystem {
    /// Shapes `text` and breaks it into lines no wider than `max_width` (logical pixels; `None`
    /// keeps hard line breaks only). Runs of text the chosen font lacks glyphs for are shaped
    /// with fontique's fallback fonts; characters no font covers show up in
    /// [`ShapedText::missing_glyph_count`].
    pub fn shape(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> ShapedText {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let mut builder = self
            .layouts
            .ranged_builder(&mut self.fonts, text, scale, true);
        builder.push_default(StyleProperty::FontFamily(style.family.to_parley()));
        // A size that is not a positive number would poison the layout; fall back to a default.
        let size = if style.size.is_finite() && style.size > 0.0 {
            style.size
        } else {
            DEFAULT_SIZE
        };
        builder.push_default(StyleProperty::FontSize(size));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(f32::from(
            style.weight,
        ))));
        let mut layout = builder.build(text);
        layout.break_all_lines(max_width.map(|w| w * scale));

        let mut lines = Vec::new();
        let mut runs = Vec::new();
        for line in layout.lines() {
            let metrics = line.metrics();
            lines.push(LineInfo {
                text_range: line.text_range(),
                // Trailing whitespace hangs past the line's edge and is not content.
                width: metrics.advance - metrics.hanging_advance,
                height: metrics.line_height,
                baseline: metrics.baseline,
            });
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else {
                    continue;
                };
                let parley_run = run.run();
                runs.push(GlyphRun {
                    font: parley_run.font().clone(),
                    font_size: parley_run.font_size(),
                    coords: parley_run
                        .normalized_coords()
                        .iter()
                        .map(|c| c.to_bits())
                        .collect(),
                    glyphs: run
                        .positioned_glyphs()
                        .map(|g| PositionedGlyph {
                            id: g.id,
                            x: g.x,
                            y: g.y,
                        })
                        .collect(),
                });
            }
        }
        ShapedText {
            width: layout.width().ceil(),
            height: layout.height().ceil(),
            scale,
            lines,
            runs,
        }
    }
}

struct Entry {
    text: String,
    style: TextStyle,
    max_width_bits: u32,
    scale_bits: u32,
    shaped: ShapedText,
    used: u64,
}

/// Counters of the shaped-text cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Texts shaped (cache misses).
    pub shapes: u64,
    /// Lookups answered from the cache.
    pub hits: u64,
}

/// Fonts plus a cache of shaped text, the usual entry point.
pub struct TextSystem {
    /// The font database; register fonts here.
    pub fonts: FontSystem,
    cache: BTreeMap<u64, Entry>,
    frame: u64,
    stats: CacheStats,
}

/// Above this many entries, entries unused for two frames are dropped at the next frame start.
const CACHE_LIMIT: usize = 8192;

impl Default for TextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSystem {
    /// A text system with empty cache and the system fonts.
    pub fn new() -> Self {
        Self {
            fonts: FontSystem::new(),
            cache: BTreeMap::new(),
            frame: 0,
            stats: CacheStats::default(),
        }
    }

    /// Call once per frame: ages the cache and evicts stale entries when it is large.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        if self.cache.len() > CACHE_LIMIT {
            let keep_from = self.frame.saturating_sub(2);
            self.cache.retain(|_, entry| entry.used >= keep_from);
        }
    }

    /// Number of cached layouts.
    pub fn cached(&self) -> usize {
        self.cache.len()
    }

    /// Cache counters.
    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    /// Shaped text for the arguments, from the cache when it was shaped before.
    pub fn shape(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> &ShapedText {
        let max_width_bits = max_width.map_or(u32::MAX, f32::to_bits);
        let scale_bits = scale.to_bits();
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        style.hash(&mut hasher);
        max_width_bits.hash(&mut hasher);
        scale_bits.hash(&mut hasher);
        let mut key = hasher.finish();
        // Linear probing on the (astronomically unlikely) hash collision keeps the cache exact.
        let found = loop {
            match self.cache.get_mut(&key) {
                Some(entry)
                    if entry.max_width_bits == max_width_bits
                        && entry.scale_bits == scale_bits
                        && entry.style == *style
                        && entry.text == text =>
                {
                    entry.used = self.frame;
                    break true;
                }
                Some(_) => key = key.wrapping_add(1),
                None => break false,
            }
        };
        if found {
            self.stats.hits += 1;
        } else {
            self.stats.shapes += 1;
            let shaped = self.fonts.shape(text, style, max_width, scale);
            self.cache.insert(
                key,
                Entry {
                    text: text.to_owned(),
                    style: style.clone(),
                    max_width_bits,
                    scale_bits,
                    shaped,
                    used: self.frame,
                },
            );
        }
        &self.cache[&key].shaped
    }

    /// Size of the text in physical pixels.
    pub fn measure(
        &mut self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> (f32, f32) {
        self.shape(text, style, max_width, scale).size()
    }
}
