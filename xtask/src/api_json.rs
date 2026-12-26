//! `cargo xtask api-json [--out <file>]`: the public Rust API of the library crates of layers 0
//! to 4 as data, one rustdoc JSON document per crate, in a single `.tar.gz` with a
//! `manifest.json` that says which format version and which toolchain they are of.
//!
//! The JSON output of rustdoc is unstable, so this needs a nightly toolchain, and only this
//! does: `cargo +nightly-YYYY-MM-DD xtask api-json`, with the date that
//! `.github/workflows/api-json.yml` pins. The format changes with the nightly; `format_version`
//! is what a reader checks. Nothing of the engine reads these documents.

use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};

use crate::package::{cargo, target_directory, text_error, workspace_root};

/// The crates of layer 4 that are libraries of the engine (ADR-006). Those of layers 0 to 3
/// are the `LAYERS` table.
const TOP_LAYER: &[&str] = &["parva_app", "parva_devtools", "parva_cli", "parva_mcp"];

/// The name of the archive when `--out` does not give one, below the target directory.
const DEFAULT_ARCHIVE: &str = "api-json.tar.gz";

/// The file of the archive that describes the others.
const MANIFEST: &str = "manifest.json";

fn documented_crates() -> Vec<&'static str> {
    crate::LAYERS
        .iter()
        .map(|(name, _)| *name)
        .chain(TOP_LAYER.iter().copied())
        .collect()
}

/// The `--out` of the command line, if it gives one.
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<PathBuf>, String> {
    let mut out = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out = Some(PathBuf::from(
                    args.next().ok_or("`--out` needs a file name")?,
                ));
            }
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(out)
}

pub fn api_json(args: impl Iterator<Item = String>) -> ExitCode {
    let out = match parse_args(args) {
        Ok(out) => out,
        Err(message) => {
            eprintln!("api-json: {message}");
            return ExitCode::from(2);
        }
    };
    match build(out) {
        Ok((archive, count, version)) => {
            println!(
                "api-json: {count} crate(s), rustdoc format {version}, in {}",
                archive.display()
            );
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("api-json: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Writes the archive; returns its path, the number of crates and the format version.
fn build(out: Option<PathBuf>) -> Result<(PathBuf, usize, u64), String> {
    let targets = target_directory()?;
    // Relative to where the command was called from, not to the workspace.
    let out = out.unwrap_or_else(|| targets.join(DEFAULT_ARCHIVE));
    let out = std::path::absolute(&out).map_err(text_error(out.display()))?;
    // Emptied first: documents of another toolchain have the same names, and cargo may take
    // them for its own.
    let work = targets.join("api-json");
    remove_if_there(&work)?;
    let bundle = work.join("bundle");
    fs::create_dir_all(&bundle).map_err(text_error(bundle.display()))?;

    let crates = documented_crates();
    let mut versions = Vec::new();
    let mut files = vec![MANIFEST.to_owned()];
    for name in &crates {
        document(name, &work)?;
        let file = format!("{name}.json");
        let written = work.join("doc").join(&file);
        versions.push((*name, format_version(&written)?));
        fs::copy(&written, bundle.join(&file)).map_err(text_error(written.display()))?;
        files.push(file);
    }
    let version = common_version(&versions)?;
    let manifest = manifest(version, &toolchain()?, &crates);
    let path = bundle.join(MANIFEST);
    fs::write(&path, manifest).map_err(text_error(path.display()))?;

    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(text_error(parent.display()))?;
    }
    let status = Command::new("tar")
        .arg("-czf")
        .arg(&out)
        .arg("-C")
        .arg(&bundle)
        .args(&files)
        .status()
        .map_err(text_error("cannot run `tar`"))?;
    if !status.success() {
        return Err("`tar` failed".to_owned());
    }
    Ok((out, crates.len(), version))
}

fn remove_if_there(directory: &Path) -> Result<(), String> {
    match fs::remove_dir_all(directory) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {error}", directory.display()))
        }
        _ => Ok(()),
    }
}

/// Runs rustdoc for the library of crate `name`, into `target`.
fn document(name: &str, target: &Path) -> Result<(), String> {
    let status = Command::new(cargo())
        .args(["rustdoc", "--locked", "--lib", "-p", name, "--target-dir"])
        .arg(target)
        .args(["--", "-Z", "unstable-options", "--output-format", "json"])
        // The warnings of the documentation are not what this is for, so a lint that rustdoc
        // denies in the documented crate must not stop it. This reaches that rustdoc run only:
        // a rustc lint denied while cargo checks a dependency still fails.
        .args(["--cap-lints", "warn"])
        .current_dir(workspace_root())
        .status()
        .map_err(text_error("cannot run `cargo rustdoc`"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`cargo rustdoc` failed for `{name}`. It needs a nightly toolchain: \
             `cargo +<nightly> xtask api-json`, see .github/workflows/api-json.yml"
        ))
    }
}

/// The `format_version` of a rustdoc JSON document.
fn format_version(path: &Path) -> Result<u64, String> {
    let file = File::open(path).map_err(text_error(path.display()))?;
    let document: Value = serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    document
        .get("format_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("{}: no `format_version`", path.display()))
}

/// The one format version of all documents.
fn common_version(versions: &[(&str, u64)]) -> Result<u64, String> {
    let (first, version) = versions.first().ok_or("no crate to document")?;
    match versions.iter().find(|(_, other)| other != version) {
        Some((name, other)) => Err(format!(
            "`{first}` has rustdoc format {version} and `{name}` has {other}"
        )),
        None => Ok(*version),
    }
}

/// What `cargo --version` says of the toolchain that wrote the documents.
fn toolchain() -> Result<String, String> {
    let output = Command::new(cargo())
        .arg("--version")
        .output()
        .map_err(text_error("cannot run `cargo --version`"))?;
    if !output.status.success() {
        return Err("`cargo --version` failed".to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn manifest(format_version: u64, toolchain: &str, crates: &[&str]) -> String {
    let crates: Vec<Value> = crates
        .iter()
        .map(|name| json!({ "name": name, "file": format!("{name}.json") }))
        .collect();
    let manifest = json!({
        "format_version": format_version,
        "toolchain": toolchain,
        "crates": crates,
    });
    format!("{manifest:#}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> impl Iterator<Item = String> {
        args.iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn the_crates_are_libraries_of_this_workspace() {
        let crates = documented_crates();
        for name in ["parva_det", "parva_host", "parva_cli", "parva_mcp"] {
            assert!(crates.contains(&name), "{name}");
        }
        for name in crates {
            let library = workspace_root()
                .join("crates")
                .join(name)
                .join("src/lib.rs");
            assert!(library.is_file(), "{}", library.display());
        }
    }

    #[test]
    fn arguments_are_an_optional_output_file() {
        assert_eq!(parse_args(strings(&[])), Ok(None));
        assert_eq!(
            parse_args(strings(&["--out", "a.tar.gz"])),
            Ok(Some(PathBuf::from("a.tar.gz")))
        );
        assert!(parse_args(strings(&["--out"])).is_err());
        assert!(parse_args(strings(&["--bogus"])).is_err());
    }

    #[test]
    fn documents_of_two_formats_are_refused() {
        assert_eq!(common_version(&[("a", 40), ("b", 40)]), Ok(40));
        let error = common_version(&[("a", 40), ("b", 41)]).expect_err("two formats");
        assert!(error.contains("`b` has 41"), "{error}");
        assert!(common_version(&[]).is_err());
    }

    #[test]
    fn the_manifest_names_the_format_and_every_document() {
        let manifest: Value =
            serde_json::from_str(&manifest(40, "cargo 1.0.0-nightly", &["parva_det"]))
                .expect("JSON");
        assert_eq!(manifest["format_version"], 40);
        assert_eq!(manifest["toolchain"], "cargo 1.0.0-nightly");
        assert_eq!(manifest["crates"][0]["file"], "parva_det.json");
    }
}
