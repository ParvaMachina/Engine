//! Ceilings on untrusted input (ADR-016, design section D6).
//!
//! Rule sources come from mod files, so every dimension a hostile source could
//! stretch has a hard limit that is checked before the expensive work starts.
//! Exceeding a ceiling at compile time is [`ErrorKind::Limit`](crate::ErrorKind::Limit)
//! (`rules.limit`); the one run-time budget, [`MAX_SCOPE_VISITS`], truncates
//! instead, because evaluation never fails.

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

/// Most arguments of one function call.
pub const MAX_CALL_ARGS: usize = 4;

/// Longest string literal (an event id), in bytes.
pub const MAX_STRING_LEN: usize = 64;

/// Deepest accepted nesting of trigger blocks (`all`, `any`, `not`, scope
/// switches and iterations together).
pub const MAX_TRIGGER_NESTING: usize = 8;

/// Most nodes (conditions and blocks together) in one trigger.
pub const MAX_TRIGGER_NODES: usize = 256;

/// Deepest accepted nesting of scope switches and scope iterations. Nested
/// iterations multiply, so this is smaller than [`MAX_TRIGGER_NESTING`].
pub const MAX_SCOPE_DEPTH: usize = 3;

/// Most rows one scope iteration fetches from a table.
pub const MAX_SCOPE_ROWS: usize = 1024;

/// Most rows all scope iterations of one trigger evaluation visit together.
/// When the budget runs out the scan stops and the outcome is marked
/// truncated; it never errors, because evaluation is total.
pub const MAX_SCOPE_VISITS: usize = 4096;

/// Most options in one weighted choice.
pub const MAX_WEIGHTED_OPTIONS: usize = 64;
