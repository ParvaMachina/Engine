//! Harness of the content pipeline (`parva_content`): JSONC parsing, layer merging, templates,
//! namespaces, schema validation, linking and rule compilation, and the content bundle a replay
//! embeds.
//!
//! An input is one mode byte followed by a body. With mode `B` the body is an encoded
//! `ContentBundle`; with mode `R` it is one whose source fingerprint is recomputed first, so that
//! a mutated file gets past `decode` and is built. Otherwise it is the files of a three layer file system (`base`, `mod_a`,
//! `mod_b`), separated by NUL bytes; the first byte of each says where it goes:
//!
//! | selector | file |
//! |---|---|
//! | `1`, `2` | a content file of `mod_a`, `mod_b` |
//! | `3` | a content file in the `events/` directory of `base` |
//! | `a`, `b` | the `layer.jsonc` manifest of `mod_a`, `mod_b` |
//! | anything else | a content file of `base` |
//!
//! Content that builds must build the same way again, both from the layers and from their
//! bundle. Content that does not must give diagnostics that render.

use std::sync::LazyLock;

use parva_content::{
    BundleError, ConditionExpr, ContentBundle, ContentCompiler, ContentDb, EffectList,
    EventContent, EventKinds, KindName, KindRegistry, Limits, MemorySource, NumberExpr,
    RecurringContent, Ref, TextKey, Vfs,
};
use parva_det::{CanonWriter, StableHasher};
use parva_rules::Schema;
use parva_sim::{Fx, Reflect, Table};
use schemars::JsonSchema;
use serde::Deserialize;

const MODE_BUNDLE: u8 = b'B';
const MODE_BUNDLE_RESEAL: u8 = b'R';
const MODE_TEXT: u8 = b'T';

/// Most files one input becomes.
const MAX_FILES: usize = 16;

/// Magic, format number and source fingerprint in front of the layers of an encoded bundle.
const BUNDLE_HEADER_LEN: usize = 40;
/// Seeds of the four hashers behind a `parva_content` fingerprint.
const LANE_SEEDS: [u64; 4] = [
    0x5041_5256_4101_0001,
    0x4d41_4348_494e_0002,
    0x434f_4e54_454e_0003,
    0x4649_4e47_4552_0004,
];

// The row and definition types below are never built: the pipeline reads their metadata and schema.
#[allow(dead_code)]
#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    stability: Fx,
    treasury: Fx,
    is_player: bool,
}

#[allow(dead_code)]
#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    #[relation]
    owner: CountryId,
    population: Fx,
    coastal: bool,
}

struct CountryKind;
impl KindName for CountryKind {
    const NAME: &'static str = "country";
}

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ArmyDef {
    name: String,
    strength: u32,
}

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CountryDef {
    name: String,
    start_treasury: i64,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    armies: Vec<ArmyDef>,
}

#[allow(dead_code)]
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PolicyDef {
    label: TextKey,
    allowed: ConditionExpr,
    weight: NumberExpr,
    owner: Option<Ref<CountryKind>>,
    #[serde(default)]
    effects: EffectList,
}

fn rules() -> Schema {
    Schema::new(&[CountryTable::table_meta(), ProvinceTable::table_meta()])
        .unwrap()
        .with_scope("actor", "country")
        .unwrap()
        .with_scope("province", "province")
        .unwrap()
}

static COMPILER: LazyLock<ContentCompiler> = LazyLock::new(|| {
    let kinds = KindRegistry::new()
        .register::<CountryDef>("country")
        .unwrap()
        .register::<PolicyDef>("policy")
        .unwrap()
        .register::<EventContent>("event")
        .unwrap()
        .register::<RecurringContent>("recurring_action")
        .unwrap();
    ContentCompiler::new(kinds, rules())
        .unwrap()
        .with_events(EventKinds::default())
        .unwrap()
        .with_text_key_check(|key| !key.ends_with(".missing"))
});

fn layered(body: &[u8]) -> Vfs {
    let mut layers = [
        MemorySource::new(),
        MemorySource::new(),
        MemorySource::new(),
    ];
    for (index, segment) in body.split(|&byte| byte == 0).take(MAX_FILES).enumerate() {
        let Some((&selector, text)) = segment.split_first() else {
            continue;
        };
        let (layer, path) = match selector {
            b'1' => (1, format!("f{index:02}.jsonc")),
            b'2' => (2, format!("f{index:02}.jsonc")),
            b'3' => (0, format!("events/f{index:02}.jsonc")),
            b'a' => (1, "layer.jsonc".to_owned()),
            b'b' => (2, "layer.jsonc".to_owned()),
            _ => (0, format!("f{index:02}.jsonc")),
        };
        layers[layer].insert_file(&path, text.to_vec()).unwrap();
    }
    let mut vfs = Vfs::new();
    for (name, source) in ["base", "mod_a", "mod_b"].into_iter().zip(layers) {
        vfs.add_layer(name, source).unwrap();
    }
    vfs
}

/// Reads everything a host reads from a database.
fn walk(db: &ContentDb) {
    for index in 0..db.kind_count() {
        let Some(table) = db.kind_at(index) else {
            panic!("kind {index} is missing");
        };
        for definition in table.iter() {
            assert!(
                table.by_id(definition.id()).is_some(),
                "an id does not resolve"
            );
            for (_, target) in definition.references() {
                assert!(db.definition(target).is_some(), "a reference dangles");
            }
            for pointer in definition.compiled_pointers() {
                assert!(
                    definition.expr(pointer).is_some() || definition.effects(pointer).is_some(),
                    "a compiled pointer names nothing"
                );
            }
        }
    }
    let _ = db.conflict_report();
    let _ = db.events();
}

/// Builds the content of `vfs`; says whether it built.
fn build(vfs: &Vfs) -> bool {
    let build = match COMPILER.build(vfs) {
        Ok(build) => build,
        Err(error) => {
            let _ = error.to_string();
            return false;
        }
    };
    let _ = build.warnings.to_string();
    walk(&build.db);
    let again = COMPILER
        .build(vfs)
        .expect("content that built builds again");
    assert_eq!(
        again.db.fingerprint(),
        build.db.fingerprint(),
        "two builds of the same content differ"
    );
    let bundle = ContentBundle::from_vfs(vfs).expect("content that built can be bundled");
    let decoded = ContentBundle::decode(&bundle.encode(), &Limits::default())
        .expect("an encoded bundle decodes");
    assert!(decoded == bundle, "a bundle round trip changed it");
    let unbundled = COMPILER
        .build_bundle(&decoded, &Limits::default())
        .expect("the bundle of content that built builds");
    assert_eq!(
        unbundled.db.fingerprint(),
        build.db.fingerprint(),
        "the bundle builds other content"
    );
    true
}

fn number(input: &mut &[u8]) -> Option<usize> {
    let (head, rest) = input.split_first_chunk::<8>()?;
    *input = rest;
    usize::try_from(u64::from_le_bytes(*head)).ok()
}

/// A length prefixed field of an encoded bundle.
fn field<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = number(input)?;
    let (field, rest) = input.split_at_checked(len)?;
    *input = rest;
    Some(field)
}

/// The source fingerprint of the files an encoded bundle lists. `parva_content` does not expose
/// the computation; `fuzz_corpus` holds this copy of it to the real one.
fn source_fingerprint(body: &[u8]) -> Option<[u8; 32]> {
    let mut input = body.get(BUNDLE_HEADER_LEN..)?;
    let mut names = Vec::new();
    let mut files = Vec::new();
    for layer in 0..number(&mut input)? {
        names.push(field(&mut input)?);
        for _ in 0..number(&mut input)? {
            files.push((layer, field(&mut input)?, field(&mut input)?));
        }
    }
    let mut writer = CanonWriter::new_vec();
    writer.write_str("parva.content.source.v1");
    writer.write_len(names.len());
    for name in names {
        writer.write_bytes_prefixed(name);
    }
    writer.write_len(files.len());
    for (layer, path, bytes) in files {
        writer
            .write_len(layer)
            .write_bytes_prefixed(path)
            .write_bytes_prefixed(bytes);
    }
    let canonical = writer.into_inner();
    let mut fingerprint = [0u8; 32];
    for (seed, lane) in LANE_SEEDS
        .into_iter()
        .zip(fingerprint.as_chunks_mut::<8>().0)
    {
        let mut hasher = StableHasher::with_seed(seed);
        hasher.write(&canonical);
        *lane = hasher.finish().to_le_bytes();
    }
    Some(fingerprint)
}

/// The bundle `data` holds, or `None` for an input that is not one. In mode `R` the fingerprint the
/// body carries is first made to match its files, if the body can be walked: `decode` compares the
/// two last, so without this a mutated file is never built.
pub fn open_bundle(data: &[u8]) -> Option<Result<ContentBundle, BundleError>> {
    let (&mode, body) = data.split_first()?;
    let mut body = body.to_vec();
    match mode {
        MODE_BUNDLE => {}
        MODE_BUNDLE_RESEAL => {
            if let Some(fingerprint) = source_fingerprint(&body) {
                body[BUNDLE_HEADER_LEN - fingerprint.len()..BUNDLE_HEADER_LEN]
                    .copy_from_slice(&fingerprint);
            }
        }
        _ => return None,
    }
    Some(ContentBundle::decode(&body, &Limits::default()))
}

/// Builds the content `data` describes. Says whether it built.
pub fn run(data: &[u8]) -> bool {
    let Some(opened) = open_bundle(data) else {
        return data
            .split_first()
            .is_some_and(|(_, body)| build(&layered(body)));
    };
    let Ok(bundle) = opened else {
        return false;
    };
    let limits = Limits::default();
    let again = ContentBundle::decode(&bundle.encode(), &limits).expect("what was written decodes");
    assert!(again == bundle, "a bundle round trip changed it");
    match COMPILER.build_bundle(&bundle, &limits) {
        Ok(built) => {
            walk(&built.db);
            true
        }
        Err(error) => {
            let _ = error.to_string();
            false
        }
    }
}

// --- seeds -----------------------------------------------------------------------------------

const BASE: &str = r#"// Base definitions.
{
  "definitions": [
    { "op": "template", "kind": "country", "id": "realm",
      "data": { "name": "Realm", "start_treasury": 10, "tags": ["a"] } },
    { "kind": "country", "id": "freedonia", "extends": "realm",
      "data": { "armies": [{ "name": "first", "strength": 1 }, { "name": "second", "strength": 2 }] } },
    { "kind": "policy", "id": "levy",
      "data": { "label": "policy.levy", "owner": "freedonia",
        "allowed": "actor.treasury > 0 and not actor.is_player",
        "weight": "clamp(actor.stability / 100, 0, 1) * 2",
        "effects": [{ "op": "add", "target": "actor.treasury", "value": "5" }] } },
  ],
}
"#;

const EVENTS: &str = r#"{
  "definitions": [
    { "kind": "event", "id": "drought",
      "data": { "title": "event.drought.title", "scope": "actor",
        "trigger": "actor.treasury < 0", "mtth": "360",
        "options": [
          { "id": "ration", "effects": [{ "op": "add", "target": "actor.stability", "value": "-2" }] },
          { "id": "buy", "ai_weight": "actor.treasury" },
        ],
        "default_option": "ration",
        "immediate": [
          { "op": "if", "condition": "actor.stability < 65",
            "then": [{ "op": "trigger_event", "id": "famine", "delay_days": 10 }] },
        ] } },
    { "kind": "event", "id": "famine",
      "data": { "scope": "actor", "triggered_only": true,
        "trigger": { "any": ["actor.stability < 10", { "not": "had_event(\"drought\", 30)" }] } } },
    { "kind": "recurring_action", "id": "upkeep",
      "data": { "scope": "actor", "every_days": 30, "offset_days": 3,
        "effects": [{ "op": "add", "target": "actor.treasury", "value": "-1" }] } },
  ],
}
"#;

const PATCH: &str = r#"{
  "definitions": [
    { "op": "patch", "kind": "country", "id": "freedonia",
      "patch": { "start_treasury": 250, "tags": { "$append": ["b"] },
        "armies": { "$remove_where": { "name": "second" } } } },
    { "kind": "country", "id": "sylvania", "data": { "name": "Sylvania", "start_treasury": 1 } },
  ],
}
"#;

const REPLACE: &str = r#"{
  "definitions": [
    { "op": "replace", "kind": "policy", "id": "levy",
      "data": { "label": "policy.levy.missing", "allowed": "true", "weight": "1" } },
    { "op": "remove", "kind": "recurring_action", "id": "upkeep" },
  ],
}
"#;

fn text(mode: u8, files: &[(u8, &str)]) -> Vec<u8> {
    let mut out = vec![mode];
    for (index, (selector, contents)) in files.iter().enumerate() {
        if index > 0 {
            out.push(0);
        }
        out.push(*selector);
        out.extend_from_slice(contents.as_bytes());
    }
    out
}

/// Valid inputs: one layer, three layers with a manifest, and a bundle.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    let one = text(MODE_TEXT, &[(b'0', BASE), (b'3', EVENTS)]);
    let layered_files = [
        (b'0', BASE),
        (b'3', EVENTS),
        (b'a', "{ \"namespace\": \"mod_a\" }"),
        (b'1', PATCH),
        (b'2', REPLACE),
    ];
    let merged = text(MODE_TEXT, &layered_files);
    let bundle = ContentBundle::from_vfs(&layered(&merged[1..])).unwrap();
    let bundled = [vec![MODE_BUNDLE], bundle.encode()].concat();
    let resealed = [vec![MODE_BUNDLE_RESEAL], bundle.encode()].concat();
    vec![
        ("seed-base", one),
        ("seed-layers", merged),
        ("seed-bundle", bundled),
        ("seed-bundle-reseal", resealed),
    ]
}
