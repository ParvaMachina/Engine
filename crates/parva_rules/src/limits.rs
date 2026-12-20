//! Ceilings on untrusted input (ADR-016, design section D6).
//!
//! Rule sources come from mod files, so every dimension a hostile source could
//! stretch has a hard limit that is checked before the expensive work starts.

/// Longest accepted expression source, in bytes.
pub const MAX_SOURCE_LEN: usize = 1024;

/// Deepest accepted nesting of parentheses, `not` and unary `-`.
pub const MAX_NESTING: usize = 64;

/// Tallest accepted syntax tree. Long left-leaning chains such as `1 + 1 + 1 +
/// ...` do not nest syntactically but still build a deep tree; every pass that
/// recurses over the tree (type check, lowering, evaluation, drop) is bounded
/// by this height.
pub const MAX_TREE_DEPTH: usize = 256;

/// Most segments in one path (`province.owner.capital.stability` has four).
pub const MAX_PATH_SEGMENTS: usize = 8;

/// Deepest accepted nesting of effect `if` blocks.
pub const MAX_EFFECT_NESTING: usize = 8;

/// Most effects (writes and `if` blocks together) in one effect list.
pub const MAX_EFFECTS: usize = 256;
