//! Workspace automation, run as `cargo xtask <command>`.
//!
//! Commands:
//!
//! - `check-layers`: verifies the layer rules of ADR-006. Crates in layers 0-3
//!   must never reach `wgpu`, `winit`, `egui` or `parley`, directly or through
//!   any chain of dependencies, and must only depend on workspace crates of the
//!   same or a lower layer.
//! - `check-headless -p <package>`: verifies that the package, built with
//!   `--no-default-features`, does not reach any forbidden presentation crate
//!   through its normal or build dependencies (ADR-022, criterion 5).
//! - `package -p sandbox --out <dir>` and `package-smoke <dir> [--require-gpu]`: the release
//!   package of the reference game and the test that it runs from its own files (ADR-022). See
//!   the [`package`] module.
//! - `perf-gate [--gate] [--baseline <file>] [--out <file>]`: the instructions that the headless
//!   sandbox takes under Cachegrind, against a committed baseline. Reports only, unless `--gate`
//!   is given. See the [`perf_gate`] module.
//! - `api-json [--out <file>]`: the rustdoc JSON of the library crates of layers 0-4 in one
//!   archive. Needs a nightly toolchain. See the [`api_json`] module.

mod api_json;
mod package;
mod perf_gate;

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
    ("parva_ai", 2),
    ("parva_econ", 2),
    ("parva_host", 3),
];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("check-layers") => check_layers(),
        Some("check-headless") => check_headless(args),
        Some("package") => package::package(args),
        Some("package-smoke") => package::package_smoke(args),
        Some("perf-gate") => perf_gate::perf_gate(args),
        Some("api-json") => api_json::api_json(args),
        Some(other) => {
            eprintln!("xtask: unknown command `{other}`");
            usage()
        }
        None => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: cargo xtask check-layers");
    eprintln!("       cargo xtask check-headless -p <package>");
    eprintln!("       cargo xtask package -p sandbox --out <directory>");
    eprintln!("       cargo xtask package-smoke <directory> [--require-gpu]");
    eprintln!("       cargo xtask perf-gate [--gate] [--baseline <file>] [--out <file>]");
    eprintln!("       cargo +<nightly> xtask api-json [--out <file>]");
    ExitCode::from(2)
}

fn check_layers() -> ExitCode {
    let graph = match load_graph(&["--all-features"]) {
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
    /// Like `edges`, without dependencies that are only used as dev-dependencies.
    /// These are the crates that end up in a build of the package.
    shipped_edges: BTreeMap<String, Vec<String>>,
}

fn load_graph(feature_flags: &[&str]) -> Result<Graph, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(feature_flags)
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
        let id = string(node, "id")?;
        // `deps` carries the dependency kinds; metadata without it (older cargo, hand
        // written fixtures) is treated as having no dev-only edges.
        let shipped = match node.get("deps").and_then(Value::as_array) {
            Some(deps) => shipped_dependencies(deps)?,
            None => dependencies.clone(),
        };
        graph.shipped_edges.insert(id.clone(), shipped);
        graph.edges.insert(id, dependencies);
    }
    Ok(graph)
}

/// Ids of the dependencies in a node's `deps` array that are used by a normal or build
/// edge. An edge with no `dep_kinds` is kept: dropping it would hide a dependency.
fn shipped_dependencies(deps: &[Value]) -> Result<Vec<String>, String> {
    let mut shipped = Vec::new();
    for dependency in deps {
        let id = string(dependency, "pkg")?;
        let kinds = dependency.get("dep_kinds").and_then(Value::as_array);
        let dev_only = kinds.is_some_and(|kinds| {
            !kinds.is_empty()
                && kinds
                    .iter()
                    .all(|kind| kind.get("kind").and_then(Value::as_str) == Some("dev"))
        });
        if !dev_only {
            shipped.push(id);
        }
    }
    Ok(shipped)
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

/// Collects every `-p <package>` / `--package <package>` / `--package=<package>` argument.
/// Repeating the flag checks each package; nothing is silently dropped.
fn parse_headless_args(mut args: impl Iterator<Item = String>) -> Result<Vec<String>, String> {
    let mut packages = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-p" | "--package" => match args.next() {
                Some(value) => packages.push(value),
                None => return Err(format!("`{arg}` needs a package name")),
            },
            other => match other.strip_prefix("--package=") {
                Some(value) => packages.push(value.to_owned()),
                None => return Err(format!("unexpected argument `{other}`")),
            },
        }
    }
    if packages.is_empty() {
        return Err("missing `-p <package>`".to_owned());
    }
    Ok(packages)
}

fn check_headless(args: impl Iterator<Item = String>) -> ExitCode {
    let packages = match parse_headless_args(args) {
        Ok(packages) => packages,
        Err(message) => {
            eprintln!("check-headless: {message}");
            return usage();
        }
    };
    let graph = match load_graph(&["--no-default-features"]) {
        Ok(graph) => graph,
        Err(message) => {
            eprintln!("check-headless: {message}");
            return ExitCode::from(2);
        }
    };
    let mut failed = false;
    for package in &packages {
        match find_headless_violations(&graph, package) {
            Ok((count, violations)) if violations.is_empty() => println!(
                "check-headless: ok (`{package}` without default features reaches {count} crate(s), none forbidden)"
            ),
            Ok((_, violations)) => {
                for violation in &violations {
                    eprintln!("check-headless: {violation}");
                }
                eprintln!("check-headless: {} violation(s)", violations.len());
                failed = true;
            }
            Err(message) => {
                eprintln!("check-headless: {message}");
                return ExitCode::from(2);
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// Searches everything a build of workspace member `package` reaches and reports every
/// forbidden crate with its dependency chain. Returns the number of crates reached too.
fn find_headless_violations(graph: &Graph, package: &str) -> Result<(usize, Vec<String>), String> {
    let root = graph
        .members
        .iter()
        .find(|id| graph.names.get(*id).is_some_and(|name| name == package))
        .ok_or_else(|| format!("`{package}` is not a workspace member"))?;

    let mut violations = Vec::new();
    let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    seen.insert(root);
    queue.push_back(root);
    while let Some(current) = queue.pop_front() {
        for next in graph.shipped_edges.get(current).into_iter().flatten() {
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
                    "`{package}` reaches forbidden crate `{next_name}` via {}",
                    chain(graph, &parent, next)
                ));
            }
        }
    }
    Ok((seen.len() - 1, violations))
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
        // A dependency written `dev:name` is a dev-dependency; anything else is normal.
        let nodes: Vec<String> = packages
            .iter()
            .map(|(name, _, deps)| {
                let plain: Vec<String> = deps
                    .iter()
                    .map(|dep| dep.strip_prefix("dev:").unwrap_or(dep))
                    .map(|dep| format!(r#""{dep}""#))
                    .collect();
                let kinded: Vec<String> = deps
                    .iter()
                    .map(|dep| match dep.strip_prefix("dev:") {
                        Some(dep) => format!(r#"{{"pkg":"{dep}","dep_kinds":[{{"kind":"dev"}}]}}"#),
                        None => format!(r#"{{"pkg":"{dep}","dep_kinds":[{{"kind":null}}]}}"#),
                    })
                    .collect();
                format!(
                    r#"{{"id":"{name}","dependencies":[{}],"deps":[{}]}}"#,
                    plain.join(","),
                    kinded.join(",")
                )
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
    fn simulation_layers_may_not_depend_on_the_localization_and_watch_crates() {
        for closed in ["parva_l10n", "parva_watch"] {
            for layered in ["parva_det", "parva_sim", "parva_content", "parva_host"] {
                let (_, found) = violations(&[(layered, true, &[closed]), (closed, true, &[])]);
                assert_eq!(found.len(), 1, "{layered} -> {closed}: {found:?}");
                assert!(found[0].contains("not in layers 0-3"), "{}", found[0]);
            }
        }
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

    fn headless(packages: &[(&str, bool, &[&str])], package: &str) -> Vec<String> {
        let graph = parse_graph(&metadata(packages)).expect("valid metadata");
        find_headless_violations(&graph, package)
            .expect("package is a member")
            .1
    }

    #[test]
    fn headless_rejects_a_tree_that_contains_wgpu() {
        let found = headless(
            &[
                ("sandbox", true, &["parva_host", "gfx_helper"]),
                ("parva_host", true, &[]),
                ("gfx_helper", false, &["wgpu"]),
                ("wgpu", false, &[]),
            ],
            "sandbox",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("sandbox -> gfx_helper -> wgpu"),
            "{}",
            found[0]
        );
    }

    #[test]
    fn headless_rejects_every_forbidden_crate_it_reaches() {
        let found = headless(
            &[
                ("sandbox", true, &["winit", "egui-wgpu"]),
                ("winit", false, &[]),
                ("egui-wgpu", false, &["wgpu-hal"]),
                ("wgpu-hal", false, &[]),
            ],
            "sandbox",
        );
        assert_eq!(found.len(), 3, "{found:?}");
    }

    #[test]
    fn headless_accepts_a_tree_without_forbidden_crates() {
        let graph = parse_graph(&metadata(&[
            ("sandbox", true, &["parva_host", "serde"]),
            ("parva_host", true, &["serde"]),
            ("serde", false, &[]),
        ]))
        .expect("valid metadata");
        let (reached, found) = find_headless_violations(&graph, "sandbox").expect("member");
        assert_eq!(reached, 2);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn headless_ignores_dev_dependencies() {
        let found = headless(
            &[("sandbox", true, &["dev:wgpu"]), ("wgpu", false, &[])],
            "sandbox",
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn headless_reports_an_unknown_package() {
        let graph = parse_graph(&metadata(&[("sandbox", true, &[])])).expect("valid metadata");
        assert!(find_headless_violations(&graph, "missing").is_err());
    }

    #[test]
    fn headless_does_not_search_from_non_members() {
        let graph = parse_graph(&metadata(&[("serde", false, &[])])).expect("valid metadata");
        assert!(find_headless_violations(&graph, "serde").is_err());
    }

    fn strings(args: &[&str]) -> impl Iterator<Item = String> {
        args.iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn headless_args_keep_every_repeated_package() {
        let packages = parse_headless_args(strings(&[
            "-p",
            "sandbox",
            "--package=parva_host",
            "--package",
            "x",
        ]))
        .expect("valid arguments");
        assert_eq!(packages, ["sandbox", "parva_host", "x"]);
    }

    #[test]
    fn headless_args_reject_missing_value_and_unknown_flags() {
        assert!(parse_headless_args(strings(&[])).is_err());
        assert!(parse_headless_args(strings(&["-p"])).is_err());
        assert!(parse_headless_args(strings(&["--bogus"])).is_err());
    }
}
