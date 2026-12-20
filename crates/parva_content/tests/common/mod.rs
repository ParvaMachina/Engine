//! Shared fixtures: a small game with three kinds of definitions, built with the
//! real derive macros so content is checked against genuine schemas and genuine
//! rule metadata.

#![allow(dead_code, missing_docs)]

use parva_content::{
    AcyclicRef, Build, ConditionExpr, ContentCompiler, ContentError, Diagnostic, DiskSource,
    EffectList, KindName, KindRegistry, MemorySource, NumberExpr, Ref, TextKey, Vfs,
};
use parva_rules::Schema;
use parva_sim::{Fx, Reflect, Table};
use schemars::JsonSchema;
use serde::Deserialize;

// --- simulation tables the rule language reads -------------------------------

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
pub struct CountryRow {
    pub stability: Fx,
    pub treasury: Fx,
    pub is_player: bool,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct ProvinceRow {
    #[relation]
    pub owner: CountryId,
    pub population: Fx,
    pub coastal: bool,
}

pub fn rules_schema() -> Schema {
    Schema::new(&[
        CountryRowTable::table_meta(),
        ProvinceRowTable::table_meta(),
    ])
    .unwrap()
    .with_scope("actor", "country")
    .unwrap()
    .with_scope("province", "province")
    .unwrap()
}

// --- content kinds -----------------------------------------------------------

pub struct CountryKind;
impl KindName for CountryKind {
    const NAME: &'static str = "country";
}

pub struct TechKind;
impl KindName for TechKind {
    const NAME: &'static str = "technology";
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArmyDef {
    pub name: String,
    pub strength: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CountryDef {
    pub name: String,
    pub start_treasury: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub armies: Vec<ArmyDef>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TechnologyDef {
    pub label: TextKey,
    pub cost: u32,
    #[serde(default)]
    pub requires: Vec<AcyclicRef<TechKind>>,
    #[serde(default)]
    pub effects: EffectList,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Minor,
    Major,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventOption {
    pub label: TextKey,
    #[serde(default)]
    pub effects: EffectList,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventDef {
    pub title: TextKey,
    pub trigger: ConditionExpr,
    pub weight: NumberExpr,
    pub severity: Severity,
    pub owner: Option<Ref<CountryKind>>,
    #[serde(default)]
    pub options: Vec<EventOption>,
}

pub fn kinds() -> KindRegistry {
    KindRegistry::new()
        .register::<CountryDef>("country")
        .unwrap()
        .register::<TechnologyDef>("technology")
        .unwrap()
        .register::<EventDef>("event")
        .unwrap()
}

pub fn compiler() -> ContentCompiler {
    ContentCompiler::new(kinds(), rules_schema()).unwrap()
}

// --- helpers -----------------------------------------------------------------

/// A VFS of in-memory layers: `[(layer name, [(path, text)])]`.
pub fn mem_vfs(layers: &[(&str, &[(&str, &str)])]) -> Vfs {
    let mut vfs = Vfs::new();
    for (name, files) in layers {
        let mut source = MemorySource::new();
        for (path, text) in *files {
            source.insert_file(path, text.as_bytes().to_vec()).unwrap();
        }
        vfs.add_layer(*name, source).unwrap();
    }
    vfs
}

/// A VFS over the directories `tests/fixtures/<name>` (base first).
pub fn disk_vfs(layers: &[(&str, &str)]) -> Vfs {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut vfs = Vfs::new();
    for (name, dir) in layers {
        vfs.add_layer(*name, DiskSource::new(root.join(dir)).unwrap())
            .unwrap();
    }
    vfs
}

/// Wraps definitions into a content file.
pub fn file(definitions: &[&str]) -> String {
    format!(
        "{{\n  \"definitions\": [\n{}\n  ]\n}}\n",
        definitions.join(",\n")
    )
}

pub fn build(vfs: &Vfs) -> Result<Build, ContentError> {
    compiler().build(vfs)
}

/// The errors of a failed build, panicking if it succeeded.
pub fn failure(result: Result<Build, ContentError>) -> Vec<Diagnostic> {
    match result {
        Ok(_) => panic!("expected the build to fail"),
        Err(error) => error.diagnostics().errors().cloned().collect(),
    }
}

/// `(file, line, column)` of a diagnostic.
pub fn at(diagnostic: &Diagnostic) -> (String, u32, u32) {
    let location = diagnostic
        .location
        .as_ref()
        .unwrap_or_else(|| panic!("no location on {diagnostic}"));
    (location.file.clone(), location.line, location.column)
}

/// 1-based `(line, column)` of the first occurrence of `needle` in `text`.
pub fn pos(text: &str, needle: &str) -> (u32, u32) {
    let offset = text
        .find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not found"));
    let head = &text[..offset];
    let line = head.matches('\n').count() + 1;
    let start = head.rfind('\n').map_or(0, |index| index + 1);
    (
        u32::try_from(line).unwrap(),
        u32::try_from(text[start..offset].chars().count() + 1).unwrap(),
    )
}

pub fn codes(diagnostics: &[Diagnostic]) -> Vec<&'static str> {
    diagnostics.iter().map(|d| d.code.as_str()).collect()
}
