//! Workspace automation, run as `cargo xtask <command>`.
//!
//! Commands:
//!
//! - `check-layers`: verifies the layer rules of ADR-006. Crates in layers 0-3
//!   must never reach `wgpu`, `winit`, `egui` or `parley`, directly or through
//!   any chain of dependencies, and must only depend on workspace crates of the
//!   same or a lower layer.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::process::{Command, ExitCode};

use serde_json::Value;

/// Presentation and tooling crates that layers 0-3 must never reach. A crate is
/// forbidden when its name equals an entry or extends it with `-` or `_`
/// (`wgpu` also covers `wgpu-hal`, `wgpu-core`; `egui` covers `egui-wgpu`). Entries beyond
/// the four named in ADR-006 are the GPU and text-layout internals that would
/// otherwise let a layered crate bypass the check by depending on them directly.
const FORBIDDEN: &[&str] = &[
    "wgpu", "winit", "egui", "eframe", "parley", "naga", "fontique", "swash",
];

fn is_forbidden(name: &str) -> bool {
    FORBIDDEN.iter().any(|forbidden| {
        name.strip_prefix(forbidden)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_']))
    })
}

/// Workspace crates that belong to layers 0-3 (ADR-006), with their layer.
const LAYERS: &[(&str, u8)] = &[
    ("parva_det", 0),
    ("parva_table_derive", 0),
    ("parva_sim", 1),
    ("parva_rules", 1),
    ("parva_map", 1),
    ("parva_content", 2),
    ("parva_save", 2),
    ("parva_host", 3),
];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("check-layers") => check_layers(),
        Some(other) => {
            eprintln!("xtask: unknown command `{other}`");
            usage()
        }
        None => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: cargo xtask check-layers");
    ExitCode::from(2)
}

fn check_layers() -> ExitCode {
    let graph = match load_graph() {
        Ok(graph) => graph,
        Err(message) => {
            eprintln!("check-layers: {message}");
            return ExitCode::from(2);
        }
    };
    let (checked, violations) = find_violations(&graph);
    if violations.is_empty() {
        println!("check-layers: ok ({checked} layered crate(s) checked)");
        ExitCode::SUCCESS
    } else {
        for violation in &violations {
            eprintln!("check-layers: {violation}");
        }
        eprintln!("check-layers: {} violation(s)", violations.len());
        ExitCode::FAILURE
    }
}

/// Resolved dependency graph of the workspace, as reported by `cargo metadata`.
#[derive(Debug, Default)]
struct Graph {
    /// Package id to package name.
    names: BTreeMap<String, String>,
    /// Package ids of the workspace members.
    members: BTreeSet<String>,
    /// Package id to the ids of its resolved dependencies (all kinds).
    edges: BTreeMap<String, Vec<String>>,
}

fn load_graph() -> Result<Graph, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--locked",
        ])
        .output()
        .map_err(|error| format!("cannot run `cargo metadata`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let json = String::from_utf8(output.stdout)
        .map_err(|error| format!("`cargo metadata` output is not UTF-8: {error}"))?;
    parse_graph(&json)
}

fn parse_graph(json: &str) -> Result<Graph, String> {
    let root: Value =
        serde_json::from_str(json).map_err(|error| format!("invalid metadata JSON: {error}"))?;
    let mut graph = Graph::default();

    for package in array(&root, "packages")? {
        graph
            .names
            .insert(string(package, "id")?, string(package, "name")?);
    }
    for member in array(&root, "workspace_members")? {
        let id = member
            .as_str()
            .ok_or("workspace member id is not a string")?;
        graph.members.insert(id.to_owned());
    }
    let resolve = root
        .get("resolve")
        .ok_or("metadata has no `resolve` graph")?;
    for node in array(resolve, "nodes")? {
        let mut dependencies = Vec::new();
        for dependency in array(node, "dependencies")? {
            let id = dependency.as_str().ok_or("dependency id is not a string")?;
            dependencies.push(id.to_owned());
        }
        graph.edges.insert(string(node, "id")?, dependencies);
    }
    Ok(graph)
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("metadata field `{key}` is missing or not an array"))
}

fn string(value: &Value, key: &str) -> Result<String, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("metadata field `{key}` is missing or not a string"))
}

fn layer_of(name: &str) -> Option<u8> {
    LAYERS
        .iter()
        .find(|(layered, _)| *layered == name)
        .map(|(_, layer)| *layer)
}

/// Returns how many layered crates were checked and the violations found.
fn find_violations(graph: &Graph) -> (usize, Vec<String>) {
    let mut checked = 0;
    let mut violations = Vec::new();

    for member in &graph.members {
        let Some(name) = graph.names.get(member) else {
            continue;
        };
        let Some(layer) = layer_of(name) else {
            continue;
        };
        checked += 1;

        // Direct workspace dependencies may only point at the same or a lower layer.
        for dependency in graph.edges.get(member).into_iter().flatten() {
            if !graph.members.contains(dependency) {
                continue;
            }
            let Some(dependency_name) = graph.names.get(dependency) else {
                continue;
            };
            match layer_of(dependency_name) {
                Some(dependency_layer) if dependency_layer <= layer => {}
                Some(dependency_layer) => violations.push(format!(
                    "{name} (layer {layer}) depends on {dependency_name} (layer {dependency_layer}); \
                     dependencies must point at the same or a lower layer"
                )),
                None => violations.push(format!(
                    "{name} (layer {layer}) depends on {dependency_name}, which is not in layers 0-3"
                )),
            }
        }

        // No path to a forbidden crate, however long.
        let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        seen.insert(member);
        queue.push_back(member);
        while let Some(current) = queue.pop_front() {
            for next in graph.edges.get(current).into_iter().flatten() {
                if !seen.insert(next) {
                    continue;
                }
                parent.insert(next, current);
                queue.push_back(next);
                let Some(next_name) = graph.names.get(next) else {
                    continue;
                };
                if is_forbidden(next_name) {
                    violations.push(format!(
                        "{name} (layer {layer}) reaches forbidden crate `{next_name}` via {}",
                        chain(graph, &parent, next)
                    ));
                }
            }
        }
    }
    (checked, violations)
}

/// Human-readable dependency chain from the root of the search to `target`.
fn chain(graph: &Graph, parent: &BTreeMap<&str, &str>, target: &str) -> String {
    let mut names = Vec::new();
    let mut current = target;
    loop {
        names.push(graph.names.get(current).map_or(current, String::as_str));
        match parent.get(current) {
            Some(previous) => current = previous,
            None => break,
        }
    }
    names.reverse();
    names.join(" -> ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds metadata JSON for `(name, is_member, dependencies)` triples; the
    /// package id is the name.
    fn metadata(packages: &[(&str, bool, &[&str])]) -> String {
        let list: Vec<String> = packages
            .iter()
            .map(|(name, _, _)| format!(r#"{{"id":"{name}","name":"{name}"}}"#))
            .collect();
        let members: Vec<String> = packages
            .iter()
            .filter(|(_, member, _)| *member)
            .map(|(name, _, _)| format!(r#""{name}""#))
            .collect();
        let nodes: Vec<String> = packages
            .iter()
            .map(|(name, _, deps)| {
                let deps: Vec<String> = deps.iter().map(|dep| format!(r#""{dep}""#)).collect();
                format!(r#"{{"id":"{name}","dependencies":[{}]}}"#, deps.join(","))
            })
            .collect();
        format!(
            r#"{{"packages":[{}],"workspace_members":[{}],"resolve":{{"nodes":[{}]}}}}"#,
            list.join(","),
            members.join(","),
            nodes.join(",")
        )
    }

    fn violations(packages: &[(&str, bool, &[&str])]) -> (usize, Vec<String>) {
        let graph = parse_graph(&metadata(packages)).expect("valid metadata");
        find_violations(&graph)
    }

    #[test]
    fn clean_workspace_passes() {
        let (checked, found) = violations(&[
            ("parva_det", true, &[]),
            ("parva_sim", true, &["parva_det", "serde"]),
            ("serde", false, &[]),
        ]);
        assert_eq!(checked, 2);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn transitive_forbidden_dependency_is_reported_with_chain() {
        let (_, found) = violations(&[
            ("parva_sim", true, &["helper"]),
            ("helper", false, &["wgpu"]),
            ("wgpu", false, &[]),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("parva_sim -> helper -> wgpu"),
            "{}",
            found[0]
        );
    }

    #[test]
    fn forbidden_sub_crates_are_reported_when_depended_on_directly() {
        for forbidden in [
            "wgpu-hal",
            "wgpu-core",
            "wgpu_types",
            "egui-winit",
            "naga",
            "swash",
        ] {
            let (_, found) =
                violations(&[("parva_sim", true, &[forbidden]), (forbidden, false, &[])]);
            assert_eq!(found.len(), 1, "{forbidden}: {found:?}");
            assert!(
                found[0].contains(&format!("parva_sim -> {forbidden}")),
                "{}",
                found[0]
            );
        }
    }

    #[test]
    fn similarly_named_crates_are_not_forbidden() {
        assert!(!is_forbidden("wgpuish"));
        assert!(!is_forbidden("swashbuckler"));
        assert!(!is_forbidden("parva_gfx"));
    }

    #[test]
    fn dependency_on_a_higher_layer_is_reported() {
        let (_, found) = violations(&[
            ("parva_det", true, &["parva_sim"]),
            ("parva_sim", true, &["parva_det"]),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("parva_det (layer 0) depends on parva_sim (layer 1)"));
    }

    #[test]
    fn layered_crate_may_not_depend_on_an_unlayered_workspace_crate() {
        let (_, found) = violations(&[
            ("parva_sim", true, &["parva_gfx"]),
            ("parva_gfx", true, &[]),
        ]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("not in layers 0-3"));
    }

    #[test]
    fn unlayered_crates_may_use_forbidden_dependencies() {
        let (checked, found) = violations(&[("parva_gfx", true, &["wgpu"]), ("wgpu", false, &[])]);
        assert_eq!(checked, 0);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn malformed_metadata_is_an_error() {
        assert!(parse_graph("not json").is_err());
        assert!(parse_graph(r#"{"packages":[]}"#).is_err());
    }
}
