//! Font loading, shaping and layout (parley), and the glyph atlas (presentation layer).
//!
//! * [`FontSystem`] discovers system fonts and registers the game's own.
//! * [`TextSystem`] shapes text ([`TextStyle`] in, [`ShapedText`] out) through a cache of
//!   shaped layouts; sizes are physical pixels.
//! * [`RichText`] is text with several styles (colour, weight, italic, underline, links) and
//!   inline boxes (icons). Shaping it ([`TextSystem::shape_rich`]) breaks lines across the
//!   style changes and reports where each link, underline and box ended up. The crate does not
//!   read markup; the UI turns tags into spans.
//! * [`GlyphAtlas`] rasterises glyphs with swash into an R8 texture of a
//!   [`parva_gfx::Resources`] registry and queues them as glyph quads in a
//!   [`parva_gfx::DrawList`].
//!
//! Not here yet: MSDF atlas for map labels (M3) and an explicit font-fallback chain (M6);
//! fallback is fontique's default. [`parley`] is re-exported for features this crate does not
//! wrap (text editing).

mod atlas;
mod fonts;
mod layout;
mod rich;

pub use atlas::{AtlasStats, DEFAULT_ATLAS_SIZE, GlyphAtlas, GlyphBitmap, GlyphRasterizer};
pub use fonts::{FamilyChoice, FontSystem};
pub use layout::{
    CacheStats, GlyphRun, LineInfo, LinkRect, PlacedBox, PositionedGlyph, ShapedText, TextStyle,
    TextSystem, Underline,
};
pub use parley;
pub use rich::{INLINE_BOX_CHAR, InlineBox, RichText, SpanStyle};

/// What can go wrong in the text layer.
#[derive(Debug, thiserror::Error)]
pub enum TextError {
    /// Font data could not be used.
    #[error("font error: {0}")]
    Font(String),
    /// The graphics layer failed (atlas texture creation or upload).
    #[error(transparent)]
    Gfx(#[from] parva_gfx::GfxError),
}
