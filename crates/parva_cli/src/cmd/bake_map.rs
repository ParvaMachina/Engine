//! `bake-map`: bake a map source directory into a map artifact.
//!
//! Reads the map source contract (`provinces.png`, `provinces.jsonc`,
//! `adjacency_overrides.jsonc`), checks it, and writes the baked artifact. A
//! source with errors produces no artifact (exit 7) and the diagnostics say
//! why. Baking is deterministic: equal sources give bit-equal artifacts.
//! An existing artifact is replaced only with `--force`; `--dry-run` says what
//! would be written and writes nothing.

use std::path::PathBuf;

use clap::Args;
use parva_content::Fingerprint;
use parva_mapbake::{BakeError, BakeReport, BakeStats, Severity};
use schemars::JsonSchema;
use serde::Serialize;

use super::outputs;
use super::{hash, path_text, write_file};
use crate::codes;
use crate::output::{CliError, Done, Render};

/// Arguments of `bake-map`.
#[derive(Args, Clone, Debug)]
pub struct BakeMapArgs {
    /// The map source directory.
    #[arg(value_name = "SOURCE_DIR")]
    pub source: PathBuf,
    /// Where to write the artifact.
    #[arg(
        long,
        short = 'o',
        value_name = "FILE",
        required_unless_present = "check"
    )]
    pub out: Option<PathBuf>,
    /// Check the source and report, but write nothing.
    #[arg(long)]
    pub check: bool,
    /// Bake and say where the artifact would be written, without writing it.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace the artifact file if it exists.
    #[arg(long)]
    pub force: bool,
}

/// One finding of the baker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BakeDiagnostic {
    /// Stable code (`MAPBAKE_*`).
    pub code: String,
    /// `error` or `warning`.
    pub severity: String,
    /// What is wrong.
    pub message: String,
}

/// Numbers describing a baked map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BakeStatsOut {
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Number of provinces.
    pub provinces: u32,
    /// Land provinces.
    pub land: u32,
    /// Water provinces.
    pub water: u32,
    /// Impassable provinces.
    pub impassable: u32,
    /// Undirected graph links.
    pub links: u32,
    /// Links that are a shared pixel border.
    pub border_links: u32,
    /// Links added or changed by overrides.
    pub override_links: u32,
    /// Border polylines.
    pub polylines: u32,
    /// Border polyline points.
    pub polyline_points: u32,
}

impl From<&BakeStats> for BakeStatsOut {
    fn from(stats: &BakeStats) -> BakeStatsOut {
        BakeStatsOut {
            width: stats.width,
            height: stats.height,
            provinces: stats.provinces,
            land: stats.land,
            water: stats.water,
            impassable: stats.impassable,
            links: stats.links,
            border_links: stats.border_links,
            override_links: stats.override_links,
            polylines: stats.polylines,
            polyline_points: stats.polyline_points,
        }
    }
}

/// Result of `bake-map`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct BakeMapResult {
    /// The source directory.
    pub source: String,
    /// Whether an artifact was produced (and, unless `--check`, written).
    pub baked: bool,
    /// Errors found.
    pub errors: u32,
    /// Warnings found.
    pub warnings: u32,
    /// Every finding.
    pub diagnostics: Vec<BakeDiagnostic>,
    /// Statistics; present only when the source was accepted.
    pub stats: Option<BakeStatsOut>,
    /// Hash of the map source (`0x` and 16 hex digits).
    pub source_hash: Option<String>,
    /// Where the artifact was written; absent with `--check` and `--dry-run`.
    pub artifact: Option<String>,
    /// Size of the artifact in bytes.
    pub artifact_bytes: Option<u64>,
    /// Fingerprint of the artifact (hex, 32 bytes).
    pub artifact_fingerprint: Option<String>,
    /// Whether this was a `--dry-run`: nothing was written.
    pub dry_run: bool,
    /// Where `--dry-run` found the artifact would be written.
    pub would_write: Option<String>,
}

impl Render for BakeMapResult {
    fn text(&self) -> String {
        let mut lines: Vec<String> = self
            .diagnostics
            .iter()
            .map(|d| format!("{}[{}]: {}", d.severity, d.code, d.message))
            .collect();
        if let Some(stats) = &self.stats {
            lines.push(format!(
                "baked {}x{} map: {} provinces ({} land, {} water, {} impassable), {} links ({} borders, {} overrides), {} border polylines",
                stats.width,
                stats.height,
                stats.provinces,
                stats.land,
                stats.water,
                stats.impassable,
                stats.links,
                stats.border_links,
                stats.override_links,
                stats.polylines
            ));
        }
        if let (Some(path), Some(bytes)) = (&self.artifact, self.artifact_bytes) {
            lines.push(format!("wrote {path} ({bytes} bytes)"));
        }
        if let Some(path) = &self.would_write {
            lines.push(format!("dry run: would write {path}"));
        }
        lines.push(format!(
            "{} error(s), {} warning(s)",
            self.errors, self.warnings
        ));
        lines.join("\n")
    }
}

fn diagnostics(report: &BakeReport) -> Vec<BakeDiagnostic> {
    report
        .diagnostics
        .iter()
        .map(|d| BakeDiagnostic {
            code: d.code.as_str().to_owned(),
            severity: match d.severity {
                Severity::Error => "error",
                Severity::Warning => "warning",
            }
            .to_owned(),
            message: d.message.clone(),
        })
        .collect()
}

fn counts(report: &BakeReport) -> (u32, u32) {
    (
        u32::try_from(report.error_count()).unwrap_or(u32::MAX),
        u32::try_from(report.warning_count()).unwrap_or(u32::MAX),
    )
}

/// Runs `bake-map`.
pub fn run(args: &BakeMapArgs) -> Done<BakeMapResult> {
    let source = path_text(&args.source);
    // `--check` writes nothing, so there is nothing to protect.
    if let (false, Some(path)) = (args.check, &args.out)
        && let Err(error) = outputs::check(&[("map", path)], args.force)
    {
        return Done::failed(error);
    }
    match parva_mapbake::bake_dir(&args.source) {
        Ok(output) => {
            let (errors, warnings) = counts(&output.report);
            let stats = output.report.stats.as_ref();
            let mut result = BakeMapResult {
                source,
                baked: true,
                errors,
                warnings,
                diagnostics: diagnostics(&output.report),
                stats: stats.map(BakeStatsOut::from),
                source_hash: stats.map(|stats| hash(stats.source_hash)),
                artifact: None,
                artifact_bytes: None,
                artifact_fingerprint: Some(Fingerprint::of_bytes(&output.artifact).to_hex()),
                dry_run: args.dry_run,
                would_write: None,
            };
            if args.dry_run {
                if !args.check {
                    result.would_write = args.out.as_deref().map(path_text);
                }
            } else if let (false, Some(path)) = (args.check, &args.out) {
                if let Err(error) = write_file(path, &output.artifact) {
                    return Done::failed_with(result, error);
                }
                result.artifact = Some(path_text(path));
                result.artifact_bytes = Some(output.artifact.len() as u64);
            }
            Done::ok(result)
        }
        Err(BakeError::Rejected(report)) => {
            let (errors, warnings) = counts(&report);
            Done::failed_with(
                BakeMapResult {
                    source,
                    baked: false,
                    errors,
                    warnings,
                    diagnostics: diagnostics(&report),
                    stats: None,
                    source_hash: None,
                    artifact: None,
                    artifact_bytes: None,
                    artifact_fingerprint: None,
                    dry_run: args.dry_run,
                    would_write: None,
                },
                CliError::new(
                    codes::BAKE_REJECTED,
                    format!("the map source has {errors} error(s); no artifact was produced"),
                ),
            )
        }
        Err(BakeError::Source(error)) => Done::failed(CliError::new(
            codes::BAKE_SOURCE,
            format!("{}: {error}", args.source.display()),
        )),
        Err(BakeError::Artifact(error)) => Done::failed(CliError::new(
            codes::INTERNAL,
            format!("the baked artifact is invalid (a baker bug): {error}"),
        )),
    }
}
