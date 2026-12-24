//! Self-describing schemas.

#![allow(dead_code)]

use parva_content::{FieldRole, KindName, KindRegistry, Ref, TextKey};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

struct CountryKind;
impl KindName for CountryKind {
    const NAME: &'static str = "country";
}

/// How a unit is built.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Branch {
    /// Fights on land.
    Land,
    /// Fights at sea.
    Sea,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Unit {
    /// The unit's name.
    name: String,
    /// Which branch of the army it belongs to.
    branch: Branch,
    // Deliberately undocumented.
    strength: u32,
}

/// A realm players can start in.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Realm {
    /// The name shown to the player.
    title: TextKey,
    /// Gold at the start.
    #[serde(default)]
    start_treasury: i64,
    /// The realm it split off from.
    parent: Option<Ref<CountryKind>>,
    /// Standing units.
    #[serde(default)]
    units: Vec<Unit>,
}

fn registry() -> KindRegistry {
    KindRegistry::new().register::<Realm>("country").unwrap()
}

#[test]
fn a_kind_describes_its_fields_from_the_doc_comments() {
    let doc = registry().describe("country").unwrap();
    assert_eq!(doc.kind, "country");
    assert_eq!(
        doc.description.as_deref(),
        Some("A realm players can start in.")
    );

    let paths: Vec<&str> = doc.fields.iter().map(|field| field.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/parent",
            "/start_treasury",
            "/title",
            "/units",
            "/units/*",
            "/units/*/branch",
            "/units/*/name",
            "/units/*/strength"
        ]
    );

    let title = doc.field("/title").unwrap();
    assert!(title.required);
    assert_eq!(title.role, FieldRole::TextKey);
    assert_eq!(
        title.description.as_deref(),
        Some("The name shown to the player.")
    );

    let treasury = doc.field("/start_treasury").unwrap();
    assert!(!treasury.required);
    assert_eq!(treasury.ty, "integer");
    assert_eq!(treasury.default, Some(json!(0)));

    let parent = doc.field("/parent").unwrap();
    assert!(!parent.required);
    assert_eq!(
        parent.role,
        FieldRole::Reference {
            kind: "country".to_string(),
            acyclic: false
        }
    );
    assert!(
        parent.ty.contains("string") && parent.ty.ends_with("null"),
        "{}",
        parent.ty
    );
    assert_eq!(
        parent.description.as_deref(),
        Some("The realm it split off from.")
    );

    let units = doc.field("/units").unwrap();
    assert_eq!(units.ty, "array<object>");
    assert_eq!(units.description.as_deref(), Some("Standing units."));
}

#[test]
fn enum_values_and_nested_fields_are_listed() {
    let doc = registry().describe("country").unwrap();
    let branch = doc.field("/units/*/branch").unwrap();
    assert!(branch.required);
    assert_eq!(branch.allowed, [json!("land"), json!("sea")]);
    assert_eq!(
        branch.description.as_deref(),
        Some("Which branch of the army it belongs to.")
    );
    assert!(doc.field("/units/*/name").unwrap().required);
}

#[test]
fn undocumented_fields_can_be_found() {
    let registry = registry();
    let missing = registry.undocumented_fields("country");
    assert_eq!(missing, ["/units/*", "/units/*/strength"]);
    assert!(registry.undocumented_fields("nothing").is_empty());
    assert!(registry.describe("nothing").is_none());
}

#[test]
fn the_description_renders_as_markdown_and_json() {
    let doc = registry().describe("country").unwrap();
    let markdown = doc.to_markdown();
    assert!(
        markdown.starts_with("## `country`\n\nA realm players can start in.\n"),
        "{markdown}"
    );
    assert!(
        markdown.contains(
            "| `/title` | string | yes | The name shown to the player. (localisation key) |"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains("One of: \"land\", \"sea\"."),
        "{markdown}"
    );
    assert!(markdown.contains("Default: 0."), "{markdown}");

    let value = doc.to_json();
    assert_eq!(value["kind"], json!("country"));
    let parent = value["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "/parent")
        .unwrap();
    assert_eq!(parent["role"], json!("reference"));
    assert_eq!(parent["references"], json!("country"));
    assert_eq!(registry().describe_all().len(), 1);
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Reward {
    /// Gold.
    Gold {
        /// How much.
        amount: u32,
    },
    /// A title.
    Title {
        /// Which one.
        name: String,
    },
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Quest {
    /// What the player gets.
    reward: Reward,
}

#[test]
fn tagged_variants_are_optional_alternatives() {
    let registry = KindRegistry::new().register::<Quest>("quest").unwrap();
    let doc = registry.describe("quest").unwrap();
    let amount = doc.field("/reward/amount").unwrap();
    assert!(!amount.required, "only one variant has it");
    assert_eq!(amount.description.as_deref(), Some("How much."));
    assert!(doc.field("/reward/name").is_some());
    let tag = doc.field("/reward/type").unwrap();
    assert_eq!(tag.allowed, [json!("gold"), json!("title")]);
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Tree {
    /// Children of this node.
    #[serde(default)]
    children: Vec<Tree>,
    /// A label.
    label: String,
}

#[test]
fn a_recursive_type_is_described_once() {
    let registry = KindRegistry::new().register::<Tree>("tree").unwrap();
    let doc = registry.describe("tree").unwrap();
    let paths: Vec<&str> = doc.fields.iter().map(|field| field.path.as_str()).collect();
    assert!(paths.contains(&"/children") && paths.contains(&"/label"));
    assert!(paths.len() < 12, "{paths:?}");
}
