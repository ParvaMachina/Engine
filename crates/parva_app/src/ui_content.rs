//! The UI content pipeline: UI definitions written as content, layered like the rest of the
//! game's content, built into the retained UI of `parva_ui` (layer 4 glue, ADR-014, ADR-017).
//!
//! `parva_ui` knows how to build a tree from a definition text and to keep it fresh from a
//! resolver; it reads no files and knows no layers. `parva_content` knows layers, namespaces,
//! patches, templates, schemas and diagnostics; it knows no widgets. This module joins them:
//!
//! ```text
//!  <layer>/ui/*.jsonc ──► parva_content (layers, namespaces, patch, schema, refs, rule
//!                         expressions)  ──► ContentDb
//!                                              │
//!        ┌─────────────────────────────────────┤
//!        ▼                                     ▼
//!  BindingSet (compiled expressions,     definition text (one JSON document)
//!   read sets from the compiler)               │
//!        │                                     ▼
//!        └──────► ExprResolver ──────► Ui::reload_definition  (old tree stays on error)
//! ```
//!
//! # Content kinds
//!
//! The UI has its own content root, separate from the simulation's (`<layer>/ui/`), and its own
//! database: its fingerprint never reaches the world. Four kinds, registered with schemas
//! taken from `parva_ui`'s own types (so the content schema and the runtime definition cannot
//! drift apart), with the fields that name other definitions marked as references:
//!
//! | Kind | Id is | Data is |
//! |---|---|---|
//! | [`KIND_SCREEN`] `ui_screen` | the screen name | a `NodeDef` (`visible`, `enabled`, `repeat.count` and text arguments are `ui_binding` references; `class` is a `ui_style` reference) |
//! | [`KIND_STYLE`] `ui_style` | the style class name | a `StyleDef` |
//! | [`KIND_THEME`] `ui_theme` | any | a `ThemeDef`; all of them merge, later definitions win |
//! | [`KIND_BINDING`] `ui_binding` | the binding name | `{ "expr": "<rule expression>" }` |
//!
//! A mod layer therefore patches a panel the way it patches anything else
//! (`{"op":"patch","kind":"ui_screen","id":"main","patch":{"children":{"$append":[...]}}}`),
//! adds screens and styles under its namespace (`m:panel`), extends templates, and a typo in a
//! binding or class name is a `file:line:column` diagnostic with a "did you mean". Names that
//! cross a namespace are resolved by the pipeline and written into the runtime definition in
//! their qualified form.
//!
//! A layer's manifest (`layer.jsonc`, `{"namespace": "m"}`) sits at the root of the layer's UI
//! directory.
//!
//! # Failure
//!
//! A build never gives half a UI: the content must compile, then `parva_ui` must accept the
//! definition (widget kinds, actions and bindings exist, limits hold). Any failure comes back
//! as positioned [`UiDiagnostic`]s and **the old tree and the old resolver stay**
//! ([`UiPipeline::reload_ui`]). Problems `parva_ui` finds late carry a definition path; they
//! are shown at the place the definition was written (`file:line:column` of its first line),
//! with the path in the message.
//!
//! # Untrusted input
//!
//! A mod's UI is untrusted. The read goes through the content pipeline's file abstraction
//! (paths cannot leave the layer, links are refused), under ceilings tightened to the UI's own
//! ([`ui_limits`]: `parva_ui::MAX_DEF_FILE_BYTES` per file, bounded file counts and totals);
//! the definition that results goes through `parva_ui`'s ceilings again (`MAX_DEF_NODES`,
//! `MAX_DEF_DEPTH`, `MAX_DEF_OBJECTS`, `MAX_DEF_ERRORS`, ...). Expressions are pure and total
//! (ADR-016); a definition can only name widget kinds and actions the game registered.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use parva_content::jsonc;
use parva_content::vfs::VfsError;
use parva_content::{
    ConflictReport, ContentCompiler, ContentDb, Definition, DiskSource, FileSource, KindRegistry,
    Limits, Location, Severity, Vfs,
};
use parva_host::{EngineConfig, Mode};
use parva_l10n::Localization;
use parva_rules::Schema;
use parva_ui::{
    DefError, DefEvent, DefSource, MAX_DEF_FILE_BYTES, ReloadReport, Scope, Ui, UiContext,
    UpdateStats,
};

use crate::dev_reload::{DevWatch, DevWatchError, changed_under, log_watch_problems};
use crate::l10n::{FtlIssue, FtlLayers, FtlLoad, SharedSource};
use crate::ui_bind::{BindError, BindingSet, ColumnMap, ExprResolver, SourceProvider, UiSnapshot};

/// The kind of screen definitions (the id is the screen name).
pub const KIND_SCREEN: &str = "ui_screen";
/// The kind of style class definitions (the id is the class name).
pub const KIND_STYLE: &str = "ui_style";
/// The kind of theme definitions (colour tokens and icon colours; all of them merge).
pub const KIND_THEME: &str = "ui_theme";
/// The kind of binding definitions (the id is the binding name).
pub const KIND_BINDING: &str = "ui_binding";

/// The name the assembled definition has in `parva_ui`'s own messages.
pub const UI_FILE: &str = "ui";

/// Most definition files in one UI layer.
pub const MAX_UI_FILES_PER_LAYER: usize = 256;

/// Most bytes read from all UI layers together, comments and whitespace included. The one
/// definition they are assembled into has a ceiling of its own, [`MAX_DEF_FILE_BYTES`].
pub const MAX_UI_TOTAL_BYTES: u64 = 8 * MAX_DEF_FILE_BYTES as u64;

/// Most definitions after merging.
pub const MAX_UI_DEFINITIONS: usize = 8192;

/// Deepest directory nesting inside a UI layer.
pub const MAX_UI_DIR_DEPTH: usize = 8;

/// The ceilings the UI content is read under: tighter than the simulation content's, sized to
/// what `parva_ui` accepts (a file larger than [`MAX_DEF_FILE_BYTES`] could never load).
///
/// These bound what is read. `parva_ui` takes the merged result as one definition of at most
/// [`MAX_DEF_FILE_BYTES`], which [`UiContentCompiler::build`] checks after assembling it.
pub fn ui_limits() -> Limits {
    Limits {
        max_file_bytes: MAX_DEF_FILE_BYTES as u64,
        max_files_per_layer: MAX_UI_FILES_PER_LAYER,
        max_total_bytes: MAX_UI_TOTAL_BYTES,
        max_definitions: MAX_UI_DEFINITIONS,
        max_dir_depth: MAX_UI_DIR_DEPTH,
        max_derived_bytes: MAX_UI_TOTAL_BYTES,
        ..Limits::default()
    }
}

/// A problem, positioned where the author wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiDiagnostic {
    /// Error or warning.
    pub severity: Severity,
    /// A stable code: `content.*` and `rules.*` from the content pipeline, `ui.*` from here.
    pub code: &'static str,
    /// `<layer>/<path>` of the file; empty when the problem has no place.
    pub file: String,
    /// 1-based line, `0` without a place.
    pub line: u32,
    /// 1-based column, `0` without a place.
    pub column: u32,
    /// What is wrong.
    pub message: String,
    /// A suggested fix.
    pub help: Option<String>,
}

impl std::fmt::Display for UiDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.line > 0 {
            write!(f, "{}:{}:{}: ", self.file, self.line, self.column)?;
        }
        write!(
            f,
            "{}[{}]: {}",
            self.severity.as_str(),
            self.code,
            self.message
        )?;
        if let Some(help) = &self.help {
            write!(f, " (help: {help})")?;
        }
        Ok(())
    }
}

impl UiDiagnostic {
    fn from_content(diagnostic: &parva_content::Diagnostic) -> UiDiagnostic {
        let (file, line, column) = diagnostic
            .location
            .as_ref()
            .map_or((String::new(), 0, 0), |at| {
                (at.file.clone(), at.line, at.column)
            });
        UiDiagnostic {
            severity: diagnostic.severity,
            code: diagnostic.code.as_str(),
            file,
            line,
            column,
            message: diagnostic.message.clone(),
            help: diagnostic.help.clone(),
        }
    }

    fn at(
        severity: Severity,
        code: &'static str,
        location: Option<&Location>,
        message: String,
    ) -> UiDiagnostic {
        let (file, line, column) = location.map_or((String::new(), 0, 0), |at| {
            (at.file.clone(), at.line, at.column)
        });
        UiDiagnostic {
            severity,
            code,
            file,
            line,
            column,
            message,
            help: None,
        }
    }
}

/// Why the UI content could not be set up or built.
#[derive(Clone, Debug, thiserror::Error)]
pub enum UiContentError {
    /// The kinds, the layers or the schema could not be set up: a programming or
    /// configuration mistake, with nothing to point at in a file.
    #[error("{0}")]
    Setup(String),
    /// The content or the definition has errors.
    #[error("{}", render(.0))]
    Diagnostics(Vec<UiDiagnostic>),
}

fn render(diagnostics: &[UiDiagnostic]) -> String {
    let errors = diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .count();
    let mut out = format!("the UI content has {errors} error(s)");
    for diagnostic in diagnostics {
        out.push('\n');
        out.push_str(&diagnostic.to_string());
    }
    out
}

impl UiContentError {
    /// The diagnostics, empty for a setup failure.
    pub fn diagnostics(&self) -> &[UiDiagnostic] {
        match self {
            UiContentError::Setup(_) => &[],
            UiContentError::Diagnostics(list) => list,
        }
    }
}

/// One content layer's UI: a directory (or any [`FileSource`]) holding `*.jsonc` definitions
/// and optionally a `layer.jsonc` manifest.
#[derive(Clone, Debug)]
pub struct UiLayer {
    name: String,
    source: SharedSource,
    dir: Option<PathBuf>,
}

impl UiLayer {
    /// A layer called `name` over `source`.
    pub fn new(name: impl Into<String>, source: impl FileSource + 'static) -> UiLayer {
        UiLayer {
            name: name.into(),
            source: SharedSource::new(source),
            dir: None,
        }
    }

    /// A layer over the directory `dir`.
    ///
    /// # Errors
    ///
    /// Fails when `dir` is not an existing directory.
    pub fn from_dir(
        name: impl Into<String>,
        dir: impl AsRef<Path>,
    ) -> Result<UiLayer, UiContentError> {
        let source = DiskSource::new(dir.as_ref())
            .map_err(|error| UiContentError::Setup(error.to_string()))?;
        let mut layer = UiLayer::new(name, source);
        layer.dir = Some(dir.as_ref().to_path_buf());
        Ok(layer)
    }

    /// The layer's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The directory on disk, when the layer has one (what a development watcher watches).
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }
}

/// The schema of a `ui_binding` definition, written as the JSON Schema it is.
const BINDING_SCHEMA: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "UiBinding",
  "description": "A named value of the UI: one expression of the rule language.",
  "type": "object",
  "additionalProperties": false,
  "required": ["expr"],
  "properties": {
    "expr": {
      "description": "The expression. Its type decides how the UI reads it: a condition for `visible` and `enabled`, a number for `repeat.count` and text arguments.",
      "type": "string",
      "x-parva-expr": "any"
    },
    "doc": { "description": "What the binding means, for the next author.", "type": "string", "maxLength": 512 }
  }
}"#;

fn kinds() -> Result<KindRegistry, UiContentError> {
    let setup = |what: &str, detail: String| UiContentError::Setup(format!("{what}: {detail}"));

    let binding = jsonc::parse(BINDING_SCHEMA, 0, &Limits::default())
        .map_err(|issues| setup("the binding schema", format!("{} issue(s)", issues.len())))?
        .to_json();

    // The runtime definition's own schema, with the fields that name other definitions marked
    // as references (so the content pipeline resolves them, namespaces included).
    let mut doc = parva_ui::ui_def_schema();
    macro_rules! mark {
        ($pointer:expr, $target:expr) => {{
            let Some(object) = doc
                .pointer_mut($pointer)
                .and_then(|slot| slot.as_object_mut())
            else {
                return Err(setup(
                    "the UI schema",
                    format!("`{}` is missing: parva_ui's definition changed", $pointer),
                ));
            };
            object.insert("x-parva-ref".to_owned(), $target.into());
        }};
    }
    mark!("/$defs/NodeDef/properties/visible", KIND_BINDING);
    mark!("/$defs/NodeDef/properties/enabled", KIND_BINDING);
    mark!("/$defs/NodeDef/properties/class", KIND_STYLE);
    mark!("/$defs/RepeatDef/properties/count", KIND_BINDING);
    mark!(
        "/$defs/MessageDef/properties/args/additionalProperties",
        KIND_BINDING
    );
    macro_rules! root_of {
        ($name:literal) => {{
            let pointer = concat!("/$defs/", $name);
            let Some(definition) = doc.pointer(pointer).filter(|d| d.as_object().is_some()) else {
                return Err(setup(
                    "the UI schema",
                    format!("`{pointer}` is missing: parva_ui's definition changed"),
                ));
            };
            let mut root = definition.clone();
            root["$schema"] = doc["$schema"].clone();
            root["$defs"] = doc["$defs"].clone();
            root
        }};
    }
    let screen = root_of!("NodeDef");
    let style = root_of!("StyleDef");
    let theme = root_of!("ThemeDef");

    KindRegistry::new()
        .register_schema(KIND_SCREEN, screen)
        .and_then(|kinds| kinds.register_schema(KIND_STYLE, style))
        .and_then(|kinds| kinds.register_schema(KIND_THEME, theme))
        .and_then(|kinds| kinds.register_schema(KIND_BINDING, binding))
        .map_err(|error| setup("the UI kinds", error.to_string()))
}

/// Compiles UI content against a rule schema.
pub struct UiContentCompiler {
    compiler: ContentCompiler,
    columns: ColumnMap,
    limits: Limits,
}

impl std::fmt::Debug for UiContentCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiContentCompiler")
            .field("columns", &self.columns.len())
            .finish_non_exhaustive()
    }
}

impl UiContentCompiler {
    /// A compiler whose binding expressions are checked against `rules`: the simulation's
    /// tables and scopes, plus the client's `ui` table if the game has one
    /// ([`crate::ui_bind::UI_TABLE`]).
    ///
    /// # Errors
    ///
    /// [`UiContentError::Setup`] when the kinds cannot be registered.
    pub fn new(rules: Schema) -> Result<UiContentCompiler, UiContentError> {
        let columns = ColumnMap::from_schema(&rules);
        let compiler = ContentCompiler::new(kinds()?, rules)
            .map_err(|error| UiContentError::Setup(error.to_string()))?;
        Ok(UiContentCompiler {
            compiler,
            columns,
            limits: ui_limits(),
        })
    }

    /// The same compiler under other ceilings (tests and tools tighten them).
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> UiContentCompiler {
        self.limits = limits;
        self
    }

    /// The column numbering bindings are read with; the application's snapshot answers for
    /// these numbers.
    pub fn columns(&self) -> &ColumnMap {
        &self.columns
    }

    /// The rule schema bindings are checked against.
    pub fn rules(&self) -> &Schema {
        self.compiler.rules()
    }

    /// The JSON Schema of a UI content file, for editors, as JSON text.
    pub fn schema_json(&self) -> String {
        self.compiler.kinds().export().to_string()
    }

    /// Builds the UI content of `layers`, base first.
    ///
    /// # Errors
    ///
    /// [`UiContentError::Diagnostics`] with every problem found (nothing is half built), or
    /// [`UiContentError::Setup`] for a layer that cannot be added.
    pub fn build(&self, layers: &[UiLayer]) -> Result<UiContent, UiContentError> {
        profiling::scope!("UiContentCompiler::build");
        let mut vfs = Vfs::with_limits(self.limits.clone());
        for layer in layers {
            vfs.add_layer(layer.name.clone(), layer.source.clone())
                .map_err(|error: VfsError| UiContentError::Setup(error.to_string()))?;
        }
        let build = self.compiler.build(&vfs).map_err(|error| {
            let diagnostics = error.diagnostics();
            let mut list: Vec<UiDiagnostic> = diagnostics
                .items()
                .iter()
                .map(UiDiagnostic::from_content)
                .collect();
            if diagnostics.dropped() > 0 {
                list.push(UiDiagnostic::at(
                    Severity::Warning,
                    "ui.more",
                    None,
                    format!("and {} more problems", diagnostics.dropped()),
                ));
            }
            UiContentError::Diagnostics(list)
        })?;
        let mut warnings: Vec<UiDiagnostic> = build
            .warnings
            .items()
            .iter()
            .map(UiDiagnostic::from_content)
            .collect();
        let db = build.db;

        let mut bindings = BindingSet::new(self.compiler.rules(), self.columns.clone());
        let mut problems: Vec<UiDiagnostic> = Vec::new();
        if let Some(table) = db.kind(KIND_BINDING) {
            for definition in table.iter() {
                let Some(program) = definition.expr("/expr") else {
                    problems.push(UiDiagnostic::at(
                        Severity::Error,
                        "ui.binding",
                        definition.origin(),
                        format!("binding `{}` has no compiled expression", definition.id()),
                    ));
                    continue;
                };
                if let Err(error) = bindings.add(definition.id(), program.clone()) {
                    problems.push(UiDiagnostic::at(
                        Severity::Error,
                        "ui.binding",
                        definition.origin(),
                        match error {
                            BindError::UnmappedColumn { .. } | BindError::Duplicate(_) => {
                                error.to_string()
                            }
                        },
                    ));
                }
            }
        }
        if !problems.is_empty() {
            return Err(UiContentError::Diagnostics(problems));
        }

        let assembled = assemble(&db);
        if assembled.text.len() > MAX_DEF_FILE_BYTES {
            return Err(UiContentError::Diagnostics(vec![too_large(
                &db,
                assembled.text.len(),
            )]));
        }
        warnings.extend(assembled.warnings);
        Ok(UiContent {
            db,
            text: assembled.text,
            bindings: Arc::new(bindings),
            keys: assembled.keys,
            warnings,
        })
    }
}

/// The definition text and the text keys it uses, as `assemble` found them.
struct Assembled {
    text: String,
    keys: Vec<(String, String)>,
    warnings: Vec<UiDiagnostic>,
}

/// Writes `text` as a JSON string.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_map(entries: &BTreeMap<String, String>) -> String {
    let body: Vec<String> = entries
        .iter()
        .map(|(key, value)| format!("{}:{}", json_string(key), json_string(value)))
        .collect();
    format!("{{{}}}", body.join(","))
}

/// The data of a definition with every reference field rewritten to the id it resolved to
/// (qualified when it crossed a namespace), plus the text keys the data names.
fn runtime_node(db: &ContentDb, definition: &Definition) -> (String, Vec<String>) {
    let mut data = definition.data().clone();
    for (pointer, target) in definition.references() {
        let Some(id) = db.definition(target).map(Definition::id) else {
            continue;
        };
        if let Some(slot) = data.pointer_mut(pointer) {
            *slot = id.into();
        }
    }
    // Message keys: the `key` of an object that sits where a text goes. Iterative, so a deep
    // definition costs no stack.
    let mut keys = Vec::new();
    let mut stack = vec![(&data, false)];
    while let Some((value, text_position)) = stack.pop() {
        if let Some(object) = value.as_object() {
            if text_position && let Some(key) = object.get("key").and_then(|key| key.as_str()) {
                keys.push(key.to_owned());
            }
            for (name, child) in object {
                stack.push((child, matches!(name.as_str(), "text" | "title" | "body")));
            }
        } else if let Some(items) = value.as_array() {
            for child in items {
                stack.push((child, false));
            }
        }
    }
    (data.to_string(), keys)
}

/// Puts the definitions of every kind together into the document `Ui::reload_definition`
/// reads: screens and styles by id, one merged theme.
fn assemble(db: &ContentDb) -> Assembled {
    let mut colors: BTreeMap<String, String> = BTreeMap::new();
    let mut icons: BTreeMap<String, String> = BTreeMap::new();
    if let Some(table) = db.kind(KIND_THEME) {
        for definition in table.iter() {
            for (target, field) in [(&mut colors, "colors"), (&mut icons, "icons")] {
                if let Some(object) = definition.data().get(field).and_then(|v| v.as_object()) {
                    for (name, value) in object {
                        if let Some(value) = value.as_str() {
                            target.insert(name.clone(), value.to_owned());
                        }
                    }
                }
            }
        }
    }

    let mut styles: Vec<String> = Vec::new();
    if let Some(table) = db.kind(KIND_STYLE) {
        for definition in table.iter() {
            styles.push(format!(
                "{}:{}",
                json_string(definition.id()),
                definition.data()
            ));
        }
    }

    let mut screens: Vec<String> = Vec::new();
    let mut keys: Vec<(String, String)> = Vec::new();
    if let Some(table) = db.kind(KIND_SCREEN) {
        for definition in table.iter() {
            let (node, used) = runtime_node(db, definition);
            screens.push(format!("{}:{node}", json_string(definition.id())));
            keys.extend(
                used.into_iter()
                    .map(|key| (key, definition.id().to_owned())),
            );
        }
    }
    keys.sort();
    keys.dedup();

    let text = format!(
        "{{\"theme\":{{\"colors\":{},\"icons\":{}}},\"styles\":{{{}}},\"screens\":{{{}}}}}",
        json_map(&colors),
        json_map(&icons),
        styles.join(","),
        screens.join(",")
    );
    Assembled {
        text,
        keys,
        warnings: Vec::new(),
    }
}

/// The diagnostic of an assembled definition of `bytes` bytes, more than `parva_ui` reads.
/// Its own message would name no file of the author, so this one points at the definition that
/// takes the most room.
fn too_large(db: &ContentDb, bytes: usize) -> UiDiagnostic {
    let largest = [KIND_SCREEN, KIND_STYLE, KIND_THEME]
        .into_iter()
        .filter_map(|kind| db.kind(kind).map(|table| (kind, table)))
        .flat_map(|(kind, table)| table.iter().map(move |definition| (kind, definition)))
        .map(|(kind, definition)| (definition.data().to_string().len(), kind, definition))
        .max_by_key(|(size, ..)| *size);
    let mut message = format!(
        "the assembled UI definition is {bytes} bytes; all screens, styles and themes together \
         may be at most {MAX_DEF_FILE_BYTES}"
    );
    if let Some((size, kind, definition)) = &largest {
        message.push_str(&format!(
            " (the largest is {kind} `{}`, {size} bytes)",
            definition.id()
        ));
    }
    UiDiagnostic::at(
        Severity::Error,
        "ui.definition",
        largest.and_then(|(.., definition)| definition.origin()),
        message,
    )
}

/// The built UI content: the definition `parva_ui` loads, the compiled bindings and what the
/// pipeline learned about the layers.
#[derive(Debug)]
pub struct UiContent {
    db: ContentDb,
    text: String,
    bindings: Arc<BindingSet>,
    /// `(message key, screen id)` of every text the definitions show.
    keys: Vec<(String, String)>,
    warnings: Vec<UiDiagnostic>,
}

impl UiContent {
    /// The definition, one JSON document, as `parva_ui` reads it.
    pub fn definition_text(&self) -> &str {
        &self.text
    }

    /// The definition as the source `Ui::reload_definition` takes.
    pub fn source(&self) -> DefSource<'_> {
        DefSource {
            file: UI_FILE,
            text: &self.text,
        }
    }

    /// The compiled bindings.
    pub fn bindings(&self) -> &Arc<BindingSet> {
        &self.bindings
    }

    /// A resolver over the compiled bindings.
    pub fn resolver<S: ?Sized>(&self) -> ExprResolver<S> {
        ExprResolver::new(Arc::clone(&self.bindings))
    }

    /// The content database (layers, definitions, fingerprints). It is the UI's own: nothing
    /// of it is in the world.
    pub fn db(&self) -> &ContentDb {
        &self.db
    }

    /// Non-blocking findings of the build (layer conflicts).
    pub fn warnings(&self) -> &[UiDiagnostic] {
        &self.warnings
    }

    /// Where layers overrode each other.
    pub fn conflicts(&self) -> ConflictReport {
        self.db.conflict_report()
    }

    /// The message keys the definitions show, with the screen that shows each.
    pub fn text_keys(&self) -> impl Iterator<Item = (&str, &str)> {
        self.keys
            .iter()
            .map(|(key, screen)| (key.as_str(), screen.as_str()))
    }

    /// A warning for every text key `l10n` has no message for, at the screen that shows it.
    pub fn missing_text_keys(&self, l10n: &Localization) -> Vec<UiDiagnostic> {
        self.keys
            .iter()
            .filter(|(key, _)| !l10n.has_message(key))
            .map(|(key, screen)| {
                let origin = self
                    .db
                    .kind(KIND_SCREEN)
                    .and_then(|table| table.by_id(screen))
                    .and_then(Definition::origin);
                UiDiagnostic::at(
                    Severity::Warning,
                    "ui.missing_text_key",
                    origin,
                    format!(
                        "screen `{screen}` shows the message `{key}`, which no translation defines"
                    ),
                )
            })
            .collect()
    }

    /// Where the definition a `reload_definition` path (`screens.main.children[1]`) points
    /// into was written.
    fn origin_of(&self, path: &str) -> Option<&Location> {
        let mut parts = path.split('.');
        match parts.next()? {
            "screens" => self.db.kind(KIND_SCREEN)?.by_id(parts.next()?)?.origin(),
            "styles" => self.db.kind(KIND_STYLE)?.by_id(parts.next()?)?.origin(),
            "theme" => self.db.kind(KIND_THEME)?.iter().next()?.origin(),
            _ => None,
        }
    }

    /// Turns the errors `parva_ui` found in the assembled definition into diagnostics at the
    /// place each definition was written. The path inside the definition stays in the
    /// message; an error without a path (a limit of the whole definition) keeps `parva_ui`'s
    /// own position.
    pub fn locate(&self, errors: Vec<DefError>) -> Vec<UiDiagnostic> {
        errors
            .into_iter()
            .map(|error| {
                let origin = self.origin_of(&error.path);
                let message = if error.path.is_empty() {
                    error.message.clone()
                } else {
                    format!("{} (in `{}`)", error.message, error.path)
                };
                match origin {
                    Some(at) => {
                        UiDiagnostic::at(Severity::Error, "ui.definition", Some(at), message)
                    }
                    None => UiDiagnostic {
                        severity: Severity::Error,
                        code: "ui.definition",
                        file: error.file,
                        line: error.line,
                        column: error.column,
                        message,
                        help: None,
                    },
                }
            })
            .collect()
    }
}

/// What one frame of the UI definition did.
#[derive(Debug, Default)]
pub struct FrameOutcome {
    /// How many bindings were evaluated, how many exist.
    pub stats: UpdateStats,
    /// The events definition-built widgets raised (clicks of buttons that name an action, event
    /// choices, notification clicks, links). Drained every frame.
    pub events: Vec<DefEvent>,
}

/// What a development reload round did.
#[derive(Debug, Default)]
pub struct DevReload {
    /// The UI definition was rebuilt: the report, or why not (the old tree stays).
    pub ui: Option<Result<ReloadReport, UiContentError>>,
    /// The translations were reloaded: the result, or why not (the old messages stay).
    pub l10n: Option<Result<FtlLoad, Vec<FtlIssue>>>,
}

/// Counters of the pipeline, for the developer tools and `--bench`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineStats {
    /// UI definitions loaded (the first load and reloads).
    pub ui_loads: u64,
    /// UI loads that failed and left the old tree.
    pub ui_failures: u64,
    /// Translation loads.
    pub l10n_loads: u64,
    /// Translation loads that failed and left the old messages.
    pub l10n_failures: u64,
}

/// The UI content pipeline of one game: layers in, a working UI out, and the development
/// reload around it.
pub struct UiPipeline<S: ?Sized> {
    compiler: UiContentCompiler,
    layers: Vec<UiLayer>,
    ftl: Option<FtlLayers>,
    sources: Option<Arc<dyn SourceProvider<S>>>,
    content: Option<UiContent>,
    resolver: Option<ExprResolver<S>>,
    watch: Option<DevWatch>,
    stats: PipelineStats,
}

impl<S: ?Sized> std::fmt::Debug for UiPipeline<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiPipeline")
            .field("layers", &self.layers.len())
            .field("loaded", &self.content.is_some())
            .field("watching", &self.watch.is_some())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl<S: UiSnapshot + ?Sized> UiPipeline<S> {
    /// A pipeline over `layers` (base first), compiling with `compiler`. Nothing is read
    /// until [`UiPipeline::reload_ui`].
    pub fn new(compiler: UiContentCompiler, layers: Vec<UiLayer>) -> UiPipeline<S> {
        UiPipeline {
            compiler,
            layers,
            ftl: None,
            sources: None,
            content: None,
            resolver: None,
            watch: None,
            stats: PipelineStats::default(),
        }
    }

    /// The same pipeline with translations: [`UiPipeline::reload_l10n`] loads them and a
    /// development watcher reloads them.
    #[must_use]
    pub fn with_translations(mut self, ftl: FtlLayers) -> UiPipeline<S> {
        self.ftl = Some(ftl);
        self
    }

    /// The same pipeline with the data sources (tables, events, notifications) the game's own
    /// widgets and the engine's data widgets read.
    #[must_use]
    pub fn with_sources(mut self, sources: Arc<dyn SourceProvider<S>>) -> UiPipeline<S> {
        self.sources = Some(sources);
        self
    }

    /// The compiler (column numbering, rule schema).
    pub fn compiler(&self) -> &UiContentCompiler {
        &self.compiler
    }

    /// The content of the definition that is loaded.
    pub fn content(&self) -> Option<&UiContent> {
        self.content.as_ref()
    }

    /// The resolver of the definition that is loaded.
    pub fn resolver(&self) -> Option<&ExprResolver<S>> {
        self.resolver.as_ref()
    }

    /// What the pipeline did so far.
    pub fn stats(&self) -> PipelineStats {
        self.stats
    }

    /// Builds the layers and loads the result into `ui`; the first call is the load, later
    /// calls are reloads. Register the game's widget kinds and actions on `ui` first.
    ///
    /// # Errors
    ///
    /// Every problem found, positioned; `ui` keeps its tree and the pipeline its resolver.
    pub fn reload_ui(&mut self, ui: &mut Ui) -> Result<ReloadReport, UiContentError> {
        let result = self.try_reload_ui(ui);
        match &result {
            Ok(report) => {
                self.stats.ui_loads += 1;
                tracing::info!(
                    target: "parva_ui::reload",
                    screens = report.screens,
                    nodes = report.nodes,
                    carried = report.carried,
                    "UI definition loaded"
                );
            }
            Err(error) => {
                self.stats.ui_failures += 1;
                tracing::warn!(
                    target: "parva_ui::reload",
                    %error,
                    "UI definition rejected; the old tree stays"
                );
            }
        }
        result
    }

    fn try_reload_ui(&mut self, ui: &mut Ui) -> Result<ReloadReport, UiContentError> {
        let content = self.compiler.build(&self.layers)?;
        let mut resolver: ExprResolver<S> = content.resolver();
        if let Some(sources) = &self.sources {
            resolver = resolver.with_sources(Arc::clone(sources));
        }
        match ui.reload_definition(&[content.source()], &resolver) {
            Ok(report) => {
                self.content = Some(content);
                self.resolver = Some(resolver);
                Ok(report)
            }
            Err(errors) => Err(UiContentError::Diagnostics(content.locate(errors))),
        }
    }

    /// Reloads the translations into `l10n` (see [`FtlLayers::load_into`]).
    ///
    /// # Errors
    ///
    /// The issues that blocked it; `l10n` keeps its messages.
    pub fn reload_l10n(&mut self, l10n: &mut Localization) -> Result<FtlLoad, Vec<FtlIssue>> {
        let Some(ftl) = &self.ftl else {
            return Ok(FtlLoad::default());
        };
        let result = ftl.load_into(l10n);
        match &result {
            Ok(load) => {
                self.stats.l10n_loads += 1;
                tracing::info!(
                    target: "parva_l10n",
                    files = load.files,
                    diagnostics = load.diagnostics.len(),
                    "translations loaded"
                );
                for diagnostic in &load.diagnostics {
                    tracing::warn!(target: "parva_l10n", %diagnostic, "translation problem");
                }
            }
            Err(issues) => {
                self.stats.l10n_failures += 1;
                for issue in issues {
                    tracing::warn!(target: "parva_l10n", %issue, "translations rejected; the old messages stay");
                }
            }
        }
        result
    }

    /// A warning for every message key the loaded UI shows that `l10n` lacks.
    pub fn missing_text_keys(&self, l10n: &Localization) -> Vec<UiDiagnostic> {
        self.content
            .as_ref()
            .map_or_else(Vec::new, |content| content.missing_text_keys(l10n))
    }

    /// Starts watching the layers' directories, in development mode with `enabled` set (the
    /// engine's `dev.hot_reload`). Returns whether a watcher runs. In release mode asking is
    /// refused and **no thread is started**.
    ///
    /// # Errors
    ///
    /// [`DevWatchError`] in release mode, or when the thread cannot start.
    pub fn start_watching(
        &mut self,
        mode: Mode,
        enabled: bool,
        interval: Duration,
    ) -> Result<bool, DevWatchError> {
        let roots = self.watch_roots();
        self.watch = DevWatch::start(mode, enabled, roots, interval)?;
        Ok(self.watch.is_some())
    }

    /// [`UiPipeline::start_watching`] with the mode and the switch of the engine configuration.
    ///
    /// # Errors
    ///
    /// As [`UiPipeline::start_watching`].
    pub fn start_watching_with(
        &mut self,
        config: &EngineConfig,
        interval: Duration,
    ) -> Result<bool, DevWatchError> {
        self.start_watching(config.mode, config.dev.hot_reload, interval)
    }

    /// Watches with a poller the caller drives (no thread; for tests and single-threaded
    /// tools). The first [`UiPipeline::poll_dev`] records the starting state.
    ///
    /// # Errors
    ///
    /// [`DevWatchError::Mode`] in release mode when `enabled` is set.
    pub fn watch_manually(&mut self, mode: Mode, enabled: bool) -> Result<bool, DevWatchError> {
        let roots = self.watch_roots();
        self.watch = DevWatch::manual(mode, enabled, roots)?;
        Ok(self.watch.is_some())
    }

    /// Whether a development watcher is running.
    pub fn is_watching(&self) -> bool {
        self.watch.is_some()
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = self
            .layers
            .iter()
            .filter_map(|layer| layer.dir().map(Path::to_path_buf))
            .collect();
        if let Some(ftl) = &self.ftl {
            roots.extend(
                ftl.layers()
                    .iter()
                    .filter_map(|layer| layer.dir().map(Path::to_path_buf)),
            );
        }
        roots
    }

    /// Reloads what changed on disk since the last call: the translations first, then the UI
    /// definition. Call once per frame in development mode; without a watcher it does
    /// nothing. A failure leaves the old tree and messages and comes back in the result.
    pub fn poll_dev(&mut self, ui: &mut Ui, l10n: &mut Localization) -> DevReload {
        let Some(watch) = self.watch.as_mut() else {
            return DevReload::default();
        };
        let changes = watch.poll();
        if changes.is_empty() {
            return DevReload::default();
        }
        log_watch_problems(&changes);
        let ui_changed = self
            .layers
            .iter()
            .filter_map(UiLayer::dir)
            .any(|dir| changed_under(&changes, dir));
        let ftl_changed = self.ftl.as_ref().is_some_and(|ftl| {
            ftl.layers()
                .iter()
                .filter_map(|layer| layer.dir())
                .any(|dir| changed_under(&changes, dir))
        });
        let mut round = DevReload::default();
        if ftl_changed {
            round.l10n = Some(self.reload_l10n(l10n));
        }
        if ui_changed {
            round.ui = Some(self.reload_ui(ui));
        }
        round
    }

    /// Brings the UI in line with the snapshot: evaluates the bindings whose columns changed,
    /// and drains the definition's events (leave them and they pile up). Call once per frame
    /// before `Ui::layout`. Nothing happens before the first successful load.
    pub fn frame(
        &mut self,
        ui: &mut Ui,
        snapshot: &S,
        l10n: &Localization,
        scope: &Scope,
    ) -> FrameOutcome {
        let Some(resolver) = self.resolver.as_ref() else {
            return FrameOutcome::default();
        };
        let cx = UiContext {
            snapshot,
            resolver,
            l10n,
            scope,
        };
        let stats = ui.update_definition(&cx);
        let events = ui.drain_def_events();
        FrameOutcome { stats, events }
    }
}
