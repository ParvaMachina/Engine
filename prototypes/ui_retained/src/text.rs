//! Text: parley shaping with a layout cache, plus the single-line editor.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use parley::{
    Affinity, Cursor, FontContext, FontWeight, GenericFamily, Layout, LayoutContext, PlainEditor,
    Selection, StyleProperty,
};

use crate::layout::TextMeasure;
use crate::tree::{Rect, TextSpec};

/// Shaping counters, reported by the benchmark.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextStats {
    pub shapes: u64,
    pub hits: u64,
}

struct Entry {
    text: String,
    size_bits: u32,
    wrap_bits: u32,
    bold: bool,
    layout: Layout<()>,
    size: (f32, f32),
    used: u64,
}

/// Font database, scratch space and the shaped-layout cache.
pub struct TextSystem {
    pub font_cx: FontContext,
    pub layout_cx: LayoutContext<()>,
    cache: HashMap<u64, Entry>,
    frame: u64,
    pub stats: TextStats,
}

const CACHE_LIMIT: usize = 8192;

fn key_of(spec: &TextSpec) -> (u64, u32, u32) {
    let size_bits = spec.size.to_bits();
    let wrap_bits = spec.wrap.map(f32::to_bits).unwrap_or(u32::MAX);
    let mut h = DefaultHasher::new();
    spec.text.hash(&mut h);
    size_bits.hash(&mut h);
    wrap_bits.hash(&mut h);
    spec.bold.hash(&mut h);
    (h.finish(), size_bits, wrap_bits)
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl TextSystem {
    pub fn new() -> Self {
        Self {
            font_cx: FontContext::new(),
            layout_cx: LayoutContext::new(),
            cache: HashMap::new(),
            frame: 0,
            stats: TextStats::default(),
        }
    }

    /// Call once per frame: ages the cache and evicts stale entries when large.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
        if self.cache.len() > CACHE_LIMIT {
            let keep_from = self.frame.saturating_sub(2);
            self.cache.retain(|_, e| e.used >= keep_from);
        }
    }

    /// Number of shaped layouts currently cached.
    pub fn cached(&self) -> usize {
        self.cache.len()
    }

    /// Returns the shaped layout for `spec` and its pixel size.
    pub fn shaped(&mut self, spec: &TextSpec) -> (&Layout<()>, (f32, f32)) {
        let (key, size_bits, wrap_bits) = key_of(spec);
        let frame = self.frame;
        let fresh = match self.cache.get_mut(&key) {
            Some(e)
                if e.size_bits == size_bits
                    && e.wrap_bits == wrap_bits
                    && e.bold == spec.bold
                    && e.text == spec.text =>
            {
                e.used = frame;
                self.stats.hits += 1;
                false
            }
            _ => true,
        };
        if fresh {
            self.stats.shapes += 1;
            let layout = shape(&mut self.font_cx, &mut self.layout_cx, spec);
            let size = (layout.width().ceil(), layout.height().ceil());
            self.cache.insert(
                key,
                Entry {
                    text: spec.text.clone(),
                    size_bits,
                    wrap_bits,
                    bold: spec.bold,
                    layout,
                    size,
                    used: frame,
                },
            );
        }
        let e = &self.cache[&key];
        (&e.layout, e.size)
    }
}

fn shape(
    font_cx: &mut FontContext,
    layout_cx: &mut LayoutContext<()>,
    spec: &TextSpec,
) -> Layout<()> {
    let mut b = layout_cx.ranged_builder(font_cx, &spec.text, 1.0, true);
    b.push_default(GenericFamily::SystemUi);
    b.push_default(StyleProperty::FontSize(spec.size));
    if spec.bold {
        b.push_default(StyleProperty::FontWeight(FontWeight::BOLD));
    }
    let mut layout = b.build(&spec.text);
    layout.break_all_lines(spec.wrap);
    layout
}

impl TextMeasure for TextSystem {
    fn measure(&mut self, spec: &TextSpec) -> (f32, f32) {
        self.shaped(spec).1
    }
}

/// Single-line text input backed by parley's `PlainEditor` (selection, caret
/// movement and IME composition are the editor's; this type only adapts it).
pub struct TextField {
    editor: PlainEditor<()>,
}

impl TextField {
    pub fn new(size: f32) -> Self {
        let mut editor = PlainEditor::new(size);
        editor
            .edit_styles()
            .insert(StyleProperty::FontFamily(GenericFamily::SystemUi.into()));
        Self { editor }
    }

    /// Committed text (excludes IME preedit).
    pub fn text(&self) -> String {
        self.editor.text().to_string()
    }

    pub fn is_composing(&self) -> bool {
        self.editor.is_composing()
    }

    /// Changes whenever the layout of the editor is invalidated.
    pub fn generation(&self) -> parley::Generation {
        self.editor.generation()
    }

    pub fn insert(&mut self, tx: &mut TextSystem, s: &str) {
        self.editor
            .driver(&mut tx.font_cx, &mut tx.layout_cx)
            .insert_or_replace_selection(s);
    }

    pub fn backspace(&mut self, tx: &mut TextSystem) {
        self.editor
            .driver(&mut tx.font_cx, &mut tx.layout_cx)
            .backdelete();
    }

    pub fn delete(&mut self, tx: &mut TextSystem) {
        self.editor
            .driver(&mut tx.font_cx, &mut tx.layout_cx)
            .delete();
    }

    pub fn left(&mut self, tx: &mut TextSystem, select: bool) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        if select {
            d.select_left();
        } else {
            d.move_left();
        }
    }

    pub fn right(&mut self, tx: &mut TextSystem, select: bool) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        if select {
            d.select_right();
        } else {
            d.move_right();
        }
    }

    pub fn home(&mut self, tx: &mut TextSystem, select: bool) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        if select {
            d.select_to_text_start();
        } else {
            d.move_to_text_start();
        }
    }

    pub fn end(&mut self, tx: &mut TextSystem, select: bool) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        if select {
            d.select_to_text_end();
        } else {
            d.move_to_text_end();
        }
    }

    pub fn select_all(&mut self, tx: &mut TextSystem) {
        self.editor
            .driver(&mut tx.font_cx, &mut tx.layout_cx)
            .select_all();
    }

    pub fn move_to_point(&mut self, tx: &mut TextSystem, x: f32, y: f32) {
        self.editor
            .driver(&mut tx.font_cx, &mut tx.layout_cx)
            .move_to_point(x, y);
    }

    /// IME preedit update. Empty text ends composition without committing.
    pub fn set_preedit(&mut self, tx: &mut TextSystem, text: &str, cursor: Option<(usize, usize)>) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        if text.is_empty() {
            d.clear_compose();
        } else {
            d.set_compose(text, cursor);
        }
    }

    /// IME commit: drops the preedit and inserts the final string.
    pub fn commit(&mut self, tx: &mut TextSystem, text: &str) {
        let mut d = self.editor.driver(&mut tx.font_cx, &mut tx.layout_cx);
        d.clear_compose();
        d.insert_or_replace_selection(text);
    }

    /// Shaped layout (re-laid out lazily by the editor).
    pub fn layout(&mut self, tx: &mut TextSystem) -> &Layout<()> {
        self.editor.layout(&mut tx.font_cx, &mut tx.layout_cx)
    }

    pub fn caret_rect(&self, width: f32) -> Option<Rect> {
        self.editor.cursor_geometry(width).map(bbox)
    }

    pub fn selection_rects(&self) -> Vec<Rect> {
        self.editor
            .selection_geometry()
            .into_iter()
            .map(|(b, _)| bbox(b))
            .collect()
    }

    /// Rectangles covering the IME preedit text (for the composition underline).
    pub fn compose_rects(&mut self, tx: &mut TextSystem) -> Vec<Rect> {
        let Some(range) = self.editor.raw_compose().clone() else {
            return Vec::new();
        };
        let layout = self.editor.layout(&mut tx.font_cx, &mut tx.layout_cx);
        let start = Cursor::from_byte_index(layout, range.start, Affinity::Downstream);
        let end = Cursor::from_byte_index(layout, range.end, Affinity::Upstream);
        Selection::new(start, end)
            .geometry(layout)
            .into_iter()
            .map(|(b, _)| bbox(b))
            .collect()
    }

    pub fn ime_area(&self) -> Rect {
        bbox(self.editor.ime_cursor_area())
    }
}

fn bbox(b: parley::BoundingBox) -> Rect {
    Rect::new(
        b.x0 as f32,
        b.y0 as f32,
        (b.x1 - b.x0) as f32,
        (b.y1 - b.y0) as f32,
    )
}

/// Turkish-aware lowercase for filtering: `I` -> `ı`, `İ` -> `i`.
pub fn tr_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'I' => out.push('ı'),
            'İ' => out.push('i'),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// Turkish collation key: compare keys lexicographically to sort with the
/// Turkish alphabet order (c < ç, g < ğ, ı < i, o < ö, s < ş, u < ü).
pub fn tr_key(s: &str) -> Vec<u32> {
    const ALPHABET: &str = "abcçdefgğhıijklmnoöprsştuüvyz";
    tr_lower(s)
        .chars()
        .map(|c| match ALPHABET.chars().position(|a| a == c) {
            Some(p) => 100 + p as u32,
            // Letters outside the Turkish alphabet (q, w, x, digits, ...) sort after it.
            None => 1_000 + c as u32,
        })
        .collect()
}
