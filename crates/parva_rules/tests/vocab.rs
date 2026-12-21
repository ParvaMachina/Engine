//! The rule vocabulary generated from the schema.

mod common;

use common::{CountryTable, ProvinceTable, schema};
use parva_rules::{ModifierKeyDecl, Stacking, Ty, compile, vocab::FUNCTIONS, vocabulary};
use parva_sim::Fx;

fn declared() -> parva_rules::Schema {
    schema()
        .writable::<CountryTable>(&["treasury", "stability"])
        .unwrap()
        .writable::<ProvinceTable>(&["level"])
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "tax",
            target: "province",
            stacking: Stacking::capped(Fx::ZERO, Fx::from_int(100)),
        })
        .unwrap()
        .modifier_key(ModifierKeyDecl {
            name: "stability_bonus",
            target: "country",
            stacking: Stacking::unbounded(),
        })
        .unwrap()
}

#[test]
fn the_vocabulary_lists_scopes_tables_and_keys() {
    let vocab = vocabulary(&declared());
    let scopes: Vec<(&str, &str)> = vocab
        .scopes
        .iter()
        .map(|s| (s.name.as_str(), s.table.as_str()))
        .collect();
    assert_eq!(
        scopes,
        [
            ("actor", "country"),
            ("province", "province"),
            ("target", "country")
        ]
    );
    // Tables are sorted by name; columns keep declaration order.
    let tables: Vec<&str> = vocab.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(tables, ["country", "province"]);
    let province = &vocab.tables[1];
    let columns: Vec<&str> = province.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        columns,
        [
            "owner",
            "population",
            "level",
            "coastal",
            "supply",
            "scratch"
        ]
    );
    let find = |name: &str| province.columns.iter().find(|c| c.name == name).unwrap();
    assert_eq!(find("owner").relation.as_deref(), Some("country"));
    assert_eq!(find("owner").ty, "row of `country`");
    assert!(find("level").writable);
    assert!(!find("population").writable);
    assert!(find("supply").derived);
    assert!(!find("supply").writable);
    assert_eq!(find("coastal").ty, "Bool");
    assert!(vocab.writes_declared);

    let keys: Vec<(&str, &str, Option<&str>, Option<&str>)> = vocab
        .modifier_keys
        .iter()
        .map(|k| {
            (
                k.name.as_str(),
                k.target.as_str(),
                k.min.as_deref(),
                k.max.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("tax", "province", Some("0"), Some("100")),
            ("stability_bonus", "country", None, None)
        ]
    );
}

#[test]
fn writability_follows_the_declaration_or_the_permissive_rule() {
    let open = vocabulary(&schema());
    assert!(!open.writes_declared);
    let country = &open.tables[0];
    assert!(
        country
            .columns
            .iter()
            .find(|c| c.name == "rank")
            .unwrap()
            .writable
    );
    let closed = vocabulary(&declared());
    let country = &closed.tables[0];
    assert!(
        !country
            .columns
            .iter()
            .find(|c| c.name == "rank")
            .unwrap()
            .writable
    );
    assert!(
        country
            .columns
            .iter()
            .find(|c| c.name == "treasury")
            .unwrap()
            .writable
    );
}

#[test]
fn the_document_is_deterministic_and_complete() {
    let text = vocabulary(&declared()).to_markdown();
    assert_eq!(text, vocabulary(&declared()).to_markdown());
    for needle in [
        "# Rule vocabulary",
        "| `actor` | `country` |",
        "### `province`",
        "| `owner` | row of `country` | yes | - | - | `country` |",
        "| `level` | Fx | yes | yes | - | - |",
        "| `supply` | Fx | yes | - | yes | - |",
        "| `tax` | `province` | 0 | 100 |",
        "| `stability_bonus` | `country` | - | - |",
        "| `clamp(x, low, high)` | Fx |",
        "| `had_event(\"id\", days)` | Bool |",
        "| `MAX_SOURCE_LEN` | 1024 |",
        "Effects may write only the columns marked writable",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    let permissive = vocabulary(&schema()).to_markdown();
    assert!(permissive.contains("may write any canonical, non-derived column"));
    assert!(permissive.contains("## Modifier keys"));
}

#[test]
fn every_catalogued_function_exists_and_has_the_documented_type() {
    let schema = schema();
    let names: Vec<&str> = FUNCTIONS.iter().map(|f| f.name).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the catalogue is sorted by name");
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "no duplicates");
    for function in FUNCTIONS {
        let program = compile(function.example, &schema)
            .unwrap_or_else(|error| panic!("example of `{}` fails: {error}", function.name));
        let ty = program.ty();
        let documented = function.returns;
        let matches = match ty {
            Ty::Fx => documented.starts_with("Fx"),
            Ty::Bool => documented == "Bool" || documented.starts_with("Fx, Bool"),
            Ty::Row(_) => documented.contains("row"),
        };
        assert!(
            matches,
            "`{}`: example is {ty:?}, documented {documented}",
            function.name
        );
        assert!(
            function.example.contains(function.name),
            "the example of `{}` uses it",
            function.name
        );
    }
}

#[test]
fn the_catalogue_is_the_compilers_list_of_functions() {
    // The type checker names every function it knows when it rejects an unknown one, so
    // the two lists can be compared exactly.
    let error = compile("nonexistent(1)", &schema()).unwrap_err();
    let (_, listed) = error.message.split_once("available: ").unwrap();
    let known: Vec<&str> = listed.split(", ").collect();
    let catalogue: Vec<&str> = FUNCTIONS.iter().map(|f| f.name).collect();
    assert_eq!(known, catalogue);
}
