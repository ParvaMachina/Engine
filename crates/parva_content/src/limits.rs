//! Input ceilings of the content pipeline.
//!
//! Content is untrusted input (mods, downloaded packs): every dimension that
//! decides how much memory or time loading takes has a ceiling, and exceeding
//! one is a diagnostic, never a panic or an unbounded allocation. The defaults
//! are generous for hand-written content; tests and tools may tighten them with
//! [`Limits`].

/// Largest accepted content file, in bytes.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Most content files in one layer.
pub const MAX_FILES_PER_LAYER: usize = 4096;

/// Most bytes read from all layers together.
pub const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Most layers in one virtual file system.
pub const MAX_LAYERS: usize = 32;

/// Deepest directory nesting inside a layer.
pub const MAX_DIR_DEPTH: usize = 16;

/// Deepest JSON nesting inside a file.
pub const MAX_JSON_DEPTH: usize = 64;

/// Most definitions after merging.
pub const MAX_DEFINITIONS: usize = 262_144;

/// Longest definition id or kind name, in bytes.
pub const MAX_ID_LEN: usize = 64;

/// Most diagnostics collected before the rest is dropped.
pub const MAX_DIAGNOSTICS: usize = 200;

/// Most members in one JSON object.
pub const MAX_OBJECT_MEMBERS: usize = 65_536;

/// Most directory entries (files, directories, anything) listed per layer.
pub const MAX_ENTRIES_PER_LAYER: usize = 65_536;

/// Total edit-distance work (table cells) spent on "did you mean" suggestions
/// in one build. Once spent, diagnostics simply carry no suggestion.
pub const MAX_SUGGESTION_WORK: u64 = 10_000_000;

/// Longest object key, in bytes.
pub const MAX_KEY_LEN: usize = 256;

/// Longest JSON pointer to a value, in bytes (keys plus separators).
pub const MAX_JSON_PATH_LEN: usize = 1024;

/// Pointer and identifier bytes all annotated fields of a build may retain.
pub const MAX_ANNOTATION_BYTES: u64 = 64 * 1024 * 1024;

/// Member comparisons and list elements all patches of a build may visit.
pub const MAX_PATCH_WORK: u64 = 50_000_000;

/// Most templates in one `extends` chain (the template a definition extends
/// counts as the first).
pub const MAX_TEMPLATE_DEPTH: usize = 8;

/// Longest layer namespace, in bytes.
pub const MAX_NAMESPACE_LEN: usize = 24;

/// Bytes of data all definitions that extend templates may hold together,
/// counted before they are copied (nodes, keys and strings of the whole chain).
pub const MAX_DERIVED_BYTES: u64 = 64 * 1024 * 1024;

/// Largest cache entry read back, in bytes.
pub const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;

/// Longest span of days an event may be delayed, repeat or time out in (1000
/// years), for the day counts of event, recurring-action and `trigger_event`
/// content.
pub const MAX_EVENT_DAYS: u32 = 365_000;

/// Most JSON values (objects, arrays and scalars; not keys) in one trigger, checked
/// before the schema sees it. The rule engine allows 256 nodes per trigger, which
/// is under 2 000 values; the schema check of a deep, wide and wrong tree costs
/// memory in proportion to values times depth, so the ceiling comes first.
pub const MAX_TRIGGER_VALUES: usize = 4096;

/// Most JSON values in one effect list (the rule engine allows 256 effects, under
/// 2 000 values), checked before the schema sees it.
pub const MAX_EFFECT_VALUES: usize = 4096;

/// Most JSON values in all the triggers and effect lists of one definition
/// together, so that many lists within their own ceilings cannot add up.
pub const MAX_RULE_VALUES: usize = 32_768;

/// Deepest JSON nesting inside one trigger or effect list, counted from its own
/// root (eight nested blocks need about 26).
pub const MAX_RULE_DEPTH: usize = 32;

/// Longest virtual path, in bytes.
pub const MAX_PATH_LEN: usize = 256;

/// Longest single path component, in bytes.
pub const MAX_COMPONENT_LEN: usize = 128;

/// The ceilings a build runs under.
///
/// `Default` carries the module constants; a field can be lowered (or raised)
/// per build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Largest accepted content file, in bytes.
    pub max_file_bytes: u64,
    /// Most content files in one layer.
    pub max_files_per_layer: usize,
    /// Most bytes read from all layers together.
    pub max_total_bytes: u64,
    /// Most layers.
    pub max_layers: usize,
    /// Deepest directory nesting inside a layer.
    pub max_dir_depth: usize,
    /// Deepest JSON nesting inside a file.
    pub max_json_depth: usize,
    /// Most definitions after merging.
    pub max_definitions: usize,
    /// Longest definition id or kind name, in bytes.
    pub max_id_len: usize,
    /// Most diagnostics kept.
    pub max_diagnostics: usize,
    /// Most members in one JSON object.
    pub max_object_members: usize,
    /// Most directory entries listed per layer.
    pub max_entries_per_layer: usize,
    /// Total edit-distance work spent on suggestions in one build.
    pub max_suggestion_work: u64,
    /// Work all patches of a build may do together.
    pub max_patch_work: u64,
    /// Longest object key, in bytes.
    pub max_key_len: usize,
    /// Longest JSON pointer to a value, in bytes.
    pub max_json_path_len: usize,
    /// Pointer and identifier bytes annotated fields may retain in one build.
    pub max_annotation_bytes: u64,
    /// Largest cache entry read back, in bytes.
    pub max_cache_bytes: u64,
    /// Most templates in one `extends` chain.
    pub max_template_depth: usize,
    /// Bytes of data the definitions derived from templates may take together.
    pub max_derived_bytes: u64,
    /// Most JSON values in one trigger.
    pub max_trigger_values: usize,
    /// Most JSON values in one effect list.
    pub max_effect_values: usize,
    /// Most JSON values in all the triggers and effect lists of one definition.
    pub max_rule_values: usize,
    /// Deepest JSON nesting inside one trigger or effect list.
    pub max_rule_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_file_bytes: MAX_FILE_BYTES,
            max_files_per_layer: MAX_FILES_PER_LAYER,
            max_total_bytes: MAX_TOTAL_BYTES,
            max_layers: MAX_LAYERS,
            max_dir_depth: MAX_DIR_DEPTH,
            max_json_depth: MAX_JSON_DEPTH,
            max_definitions: MAX_DEFINITIONS,
            max_id_len: MAX_ID_LEN,
            max_diagnostics: MAX_DIAGNOSTICS,
            max_object_members: MAX_OBJECT_MEMBERS,
            max_entries_per_layer: MAX_ENTRIES_PER_LAYER,
            max_suggestion_work: MAX_SUGGESTION_WORK,
            max_patch_work: MAX_PATCH_WORK,
            max_key_len: MAX_KEY_LEN,
            max_json_path_len: MAX_JSON_PATH_LEN,
            max_annotation_bytes: MAX_ANNOTATION_BYTES,
            max_cache_bytes: MAX_CACHE_BYTES,
            max_template_depth: MAX_TEMPLATE_DEPTH,
            max_derived_bytes: MAX_DERIVED_BYTES,
            max_trigger_values: MAX_TRIGGER_VALUES,
            max_effect_values: MAX_EFFECT_VALUES,
            max_rule_values: MAX_RULE_VALUES,
            max_rule_depth: MAX_RULE_DEPTH,
        }
    }
}
