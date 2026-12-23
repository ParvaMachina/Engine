//! Shaping and layout through parley, and a cache of shaped text.
//!
//! Units: `size` and `max_width` are logical; `scale` is the display scale factor. Everything a
//! [`ShapedText`] reports is in physical pixels (logical times `scale`), which is what the glyph
//! atlas rasterises and the batcher draws.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;

use parley::{FontStyle, FontWeight, PositionedLayoutItem, StyleProperty, VerticalAlign};
use parva_gfx::Color;

use crate::fonts::{FamilyChoice, FontSystem};
use crate::rich::{INLINE_BOX_CHAR, InlineBox, RichText, SpanStyle};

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
    /// The colour a span gave these glyphs; `None` means the colour the text is drawn with.
    pub color: Option<Color>,
    /// The link the glyphs belong to, if any.
    pub link: Option<u32>,
}

/// What a glyph run carries through parley: the colour and link of the span it came from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SpanBrush {
    color: Option<Color>,
    link: Option<u32>,
}

/// A rectangle a link occupies on one line, relative to the top-left corner of the text block,
/// physical pixels. A link that wraps has one per line. The whitespace a line break leaves
/// hanging past the end of its line is not part of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkRect {
    /// The link number from [`SpanStyle::link`].
    pub link: u32,
    /// Left edge.
    pub x: f32,
    /// Top edge (the top of the line).
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height (the line's height).
    pub height: f32,
}

impl LinkRect {
    /// Whether the point is inside the rectangle (left and top edges inclusive).
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }
}

/// A line to draw under underlined text, physical pixels relative to the text block. Like a
/// [`LinkRect`], it stops before the whitespace hanging past the end of its line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Underline {
    /// Left edge.
    pub x: f32,
    /// Top edge of the line.
    pub y: f32,
    /// Length.
    pub width: f32,
    /// Thickness.
    pub thickness: f32,
    /// The colour of the text it underlines (`None`: the colour the text is drawn with).
    pub color: Option<Color>,
}

/// Where an [`InlineBox`] ended up, physical pixels relative to the text block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedBox {
    /// The [`InlineBox::id`].
    pub id: u32,
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// Shaped and laid-out text.
#[derive(Clone, Debug)]
pub struct ShapedText {
    width: f32,
    height: f32,
    scale: f32,
    lines: Vec<LineInfo>,
    runs: Vec<GlyphRun>,
    links: Vec<LinkRect>,
    underlines: Vec<Underline>,
    boxes: Vec<PlacedBox>,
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

    /// Where each link ended up after line breaking: one rectangle per link per line, top to
    /// bottom. Empty for text without links.
    pub fn link_rects(&self) -> &[LinkRect] {
        &self.links
    }

    /// The link under a point (physical pixels relative to the text block), if any.
    pub fn link_at(&self, x: f32, y: f32) -> Option<u32> {
        self.links
            .iter()
            .find(|rect| rect.contains(x, y))
            .map(|rect| rect.link)
    }

    /// Lines to draw under underlined spans.
    pub fn underlines(&self) -> &[Underline] {
        &self.underlines
    }

    /// Inline boxes (icons) with their places, in text order.
    pub fn inline_boxes(&self) -> &[PlacedBox] {
        &self.boxes
    }

    /// The text split by colour: one shaped text per distinct run colour, holding only the runs
    /// of that colour, with the size and lines of the whole. The glyph atlas draws one colour
    /// at a time, so drawing every layer with its colour (or the default colour for `None`)
    /// draws the whole text. Underlines, links and boxes are not copied; the caller draws those
    /// from the full text. Cache the result; it clones the runs.
    pub fn color_layers(&self) -> Vec<(Option<Color>, ShapedText)> {
        let mut layers: Vec<(Option<Color>, ShapedText)> = Vec::new();
        for run in &self.runs {
            if let Some((_, layer)) = layers.iter_mut().find(|(color, _)| *color == run.color) {
                layer.runs.push(run.clone());
                continue;
            }
            let mut layer = ShapedText {
                width: self.width,
                height: self.height,
                scale: self.scale,
                lines: self.lines.clone(),
                runs: Vec::new(),
                links: Vec::new(),
                underlines: Vec::new(),
                boxes: Vec::new(),
            };
            layer.runs.push(run.clone());
            layers.push((run.color, layer));
        }
        layers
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
        self.shape_impl(text, &[], &[], style, max_width, scale)
    }

    /// Shapes text that carries several styles and inline boxes, see [`RichText`]. `style` is
    /// the base style the spans modify. Line breaking works across style changes: a line holds
    /// as many whole words as fit, whatever their styles. Links, underlines and boxes are
    /// reported in the result after the breaking.
    pub fn shape_rich(
        &mut self,
        rich: &RichText,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> ShapedText {
        let len = rich.text.len();
        let usable = |range: &Range<u32>| {
            let (Ok(start), Ok(end)) = (usize::try_from(range.start), usize::try_from(range.end))
            else {
                return None;
            };
            (start < end
                && end <= len
                && rich.text.is_char_boundary(start)
                && rich.text.is_char_boundary(end))
            .then_some(start..end)
        };
        let spans: Vec<(Range<usize>, SpanStyle)> = rich
            .spans
            .iter()
            .filter_map(|(range, span)| usable(range).map(|range| (range, *span)))
            .collect();
        let boxes: Vec<(usize, InlineBox)> = rich
            .inline
            .iter()
            .filter_map(|(index, inline_box)| {
                let index = usize::try_from(*index).ok()?;
                rich.text
                    .get(index..)
                    .is_some_and(|rest| rest.starts_with(INLINE_BOX_CHAR))
                    .then_some((index, *inline_box))
            })
            .collect();
        self.shape_impl(&rich.text, &spans, &boxes, style, max_width, scale)
    }

    fn shape_impl(
        &mut self,
        text: &str,
        spans: &[(Range<usize>, SpanStyle)],
        boxes: &[(usize, InlineBox)],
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
        builder.push_default(StyleProperty::Brush(SpanBrush::default()));

        for (range, span) in spans {
            if let Some(weight) = span.weight {
                builder.push(
                    StyleProperty::FontWeight(FontWeight::new(f32::from(weight))),
                    range.clone(),
                );
            }
            if span.italic {
                builder.push(StyleProperty::FontStyle(FontStyle::Italic), range.clone());
            }
            if span.underline {
                builder.push(StyleProperty::Underline(true), range.clone());
            }
        }
        // Colour and link travel in the brush. Overlapping spans are merged per piece between
        // two span edges, a later span winning, so a coloured word inside a link keeps both.
        let cuts: BTreeSet<usize> = spans
            .iter()
            .filter(|(_, span)| span.color.is_some() || span.link.is_some())
            .flat_map(|(range, _)| [range.start, range.end])
            .collect();
        let cuts: Vec<usize> = cuts.into_iter().collect();
        for pair in cuts.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let mut brush = SpanBrush::default();
            for (range, span) in spans {
                if range.start <= from && to <= range.end {
                    brush.color = span.color.or(brush.color);
                    brush.link = span.link.or(brush.link);
                }
            }
            if brush != SpanBrush::default() {
                builder.push(StyleProperty::Brush(brush), from..to);
            }
        }

        let mut box_links: BTreeMap<u32, u32> = BTreeMap::new();
        for (index, inline_box) in boxes {
            builder.push_inline_box(parley::InlineBox {
                id: u64::from(inline_box.id),
                index: *index,
                width: finite_or_zero(inline_box.width) * scale,
                height: finite_or_zero(inline_box.height) * scale,
                baseline: None,
                vertical_align: VerticalAlign::default(),
            });
            let link = spans
                .iter()
                .filter(|(range, _)| range.contains(index))
                .filter_map(|(_, span)| span.link)
                .next_back();
            if let Some(link) = link {
                box_links.insert(inline_box.id, link);
            }
        }

        let mut layout = builder.build(text);
        layout.break_all_lines(max_width.map(|w| w * scale));

        let mut lines = Vec::new();
        let mut runs = Vec::new();
        let mut links = Vec::new();
        let mut underlines = Vec::new();
        let mut placed_boxes = Vec::new();
        for line in layout.lines() {
            let metrics = line.metrics();
            lines.push(LineInfo {
                text_range: line.text_range(),
                // Trailing whitespace hangs past the line's edge and is not content.
                width: metrics.advance - metrics.hanging_advance,
                height: metrics.line_height,
                baseline: metrics.baseline,
            });
            // Links and underlines cover the content only, not the hanging whitespace.
            let content = ContentSpan::new(metrics, layout.is_rtl());
            // The stretches of this line that belong to a link, in line order.
            let mut stretches = LinkStretches::default();
            for item in line.items() {
                match item {
                    PositionedLayoutItem::GlyphRun(run) => {
                        let parley_run = run.run();
                        let brush = run.style().brush;
                        stretches.visit(brush.link, run.offset(), run.offset() + run.advance());
                        if let Some(decoration) = &run.style().underline
                            && let Some((from, to)) =
                                content.clip(run.offset(), run.offset() + run.advance())
                        {
                            let font = parley_run.font_metrics();
                            let offset = decoration.offset.unwrap_or(font.underline_offset);
                            underlines.push(Underline {
                                x: from,
                                y: run.baseline() - offset,
                                width: to - from,
                                thickness: decoration.size.unwrap_or(font.underline_size),
                                color: decoration.brush.color.or(brush.color),
                            });
                        }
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
                            color: brush.color,
                            link: brush.link,
                        });
                    }
                    PositionedLayoutItem::InlineBox(positioned) => {
                        let Ok(id) = u32::try_from(positioned.id) else {
                            continue;
                        };
                        stretches.visit(
                            box_links.get(&id).copied(),
                            positioned.x,
                            positioned.x + positioned.width,
                        );
                        placed_boxes.push(PlacedBox {
                            id,
                            x: positioned.x,
                            y: positioned.y,
                            width: positioned.width,
                            height: positioned.height,
                        });
                    }
                }
            }
            for (link, from, to) in stretches.finish() {
                let Some((from, to)) = content.clip(from, to) else {
                    continue;
                };
                links.push(LinkRect {
                    link,
                    x: from,
                    y: metrics.block_min_coord,
                    width: to - from,
                    height: metrics.block_max_coord - metrics.block_min_coord,
                });
            }
        }
        ShapedText {
            width: layout.width().ceil(),
            height: layout.height().ceil(),
            scale,
            lines,
            runs,
            links,
            underlines,
            boxes: placed_boxes,
        }
    }
}

/// Shorter than this many physical pixels is rounding noise, not something to click or draw.
const MIN_SPAN: f32 = 0.01;

/// The horizontal extent of a line's content: the line without its hanging whitespace.
#[derive(Clone, Copy)]
struct ContentSpan {
    left: f32,
    right: f32,
}

impl ContentSpan {
    /// Whitespace hangs past the end edge of a line: the right edge in a left-to-right
    /// paragraph, the left edge in a right-to-left one.
    fn new(metrics: &parley::LineMetrics, is_rtl: bool) -> Self {
        let left = metrics.inline_min_coord + metrics.offset;
        let right = left + metrics.advance;
        if is_rtl {
            Self {
                left: left + metrics.hanging_advance,
                right,
            }
        } else {
            Self {
                left,
                right: right - metrics.hanging_advance,
            }
        }
    }

    /// The part of `from..to` inside the content, if any is left.
    fn clip(self, from: f32, to: f32) -> Option<(f32, f32)> {
        let (from, to) = (from.max(self.left), to.min(self.right));
        (to - from > MIN_SPAN).then_some((from, to))
    }
}

/// Collects the stretches of one line that belong to a link. Neighbouring pieces of the same
/// link join; anything else in between (plain text, another link) ends the stretch, so a link
/// that appears twice on a line gets two rectangles.
#[derive(Default)]
struct LinkStretches {
    open: Option<(u32, f32, f32)>,
    done: Vec<(u32, f32, f32)>,
}

impl LinkStretches {
    /// The next item of the line, `link` being the link it belongs to, if any.
    fn visit(&mut self, link: Option<u32>, from: f32, to: f32) {
        match (&mut self.open, link) {
            (Some((open, start, end)), Some(link)) if *open == link => {
                *start = start.min(from);
                *end = end.max(to);
            }
            (open, link) => {
                if let Some(finished) = open.take() {
                    self.done.push(finished);
                }
                *open = link.map(|link| (link, from, to));
            }
        }
    }

    fn finish(mut self) -> Vec<(u32, f32, f32)> {
        self.done.extend(self.open.take());
        self.done
    }
}

fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

struct Entry {
    text: String,
    rich: Option<RichText>,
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
    /// The family of the interface text.
    ui_family: FamilyChoice,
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
        Self::with_fonts(FontSystem::new())
    }

    /// A text system that sees only the fonts registered with `fonts.register_font`: nothing is
    /// looked up on the system, so text shapes the same on every machine. See
    /// [`FontSystem::without_system_fonts`].
    pub fn without_system_fonts() -> Self {
        Self::with_fonts(FontSystem::without_system_fonts())
    }

    fn with_fonts(fonts: FontSystem) -> Self {
        Self {
            fonts,
            ui_family: FamilyChoice::SystemUi,
            cache: BTreeMap::new(),
            frame: 0,
            stats: CacheStats::default(),
        }
    }

    /// The family the interface text is set in: the system UI font, unless
    /// [`TextSystem::set_ui_family`] chose another. Styles built with an explicit family are not
    /// affected; the UI asks for this one.
    pub fn ui_family(&self) -> &FamilyChoice {
        &self.ui_family
    }

    /// Sets the interface text in the family called `name`, from the system or registered with
    /// [`FontSystem::register_font`] (register it first). Call it before the interface is laid
    /// out: text measured earlier keeps its size until it changes.
    ///
    /// Returns `false`, logs a warning and uses the system UI font when no family of that name
    /// exists.
    pub fn set_ui_family(&mut self, name: &str) -> bool {
        let found = self.fonts.has_family(name);
        self.ui_family = if found {
            FamilyChoice::Named(name.to_owned())
        } else {
            tracing::warn!(
                family = name,
                "no font family of this name; the interface uses the system font"
            );
            FamilyChoice::SystemUi
        };
        found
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
        self.shape_cached(text, None, style, max_width, scale)
    }

    /// Shaped rich text for the arguments, from the cache when it was shaped before. The key is
    /// the text, every span and box, the base style, the width and the scale.
    pub fn shape_rich(
        &mut self,
        rich: &RichText,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> &ShapedText {
        self.shape_cached("", Some(rich), style, max_width, scale)
    }

    /// Size of rich text in physical pixels.
    pub fn measure_rich(
        &mut self,
        rich: &RichText,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> (f32, f32) {
        self.shape_rich(rich, style, max_width, scale).size()
    }

    fn shape_cached(
        &mut self,
        text: &str,
        rich: Option<&RichText>,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> &ShapedText {
        let max_width_bits = max_width.map_or(u32::MAX, f32::to_bits);
        let scale_bits = scale.to_bits();
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        rich.hash(&mut hasher);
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
                        && entry.rich.as_ref() == rich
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
            let shaped = match rich {
                Some(rich) => self.fonts.shape_rich(rich, style, max_width, scale),
                None => self.fonts.shape(text, style, max_width, scale),
            };
            self.cache.insert(
                key,
                Entry {
                    text: text.to_owned(),
                    rich: rich.cloned(),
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
