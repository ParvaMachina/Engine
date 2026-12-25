//! `gen-map`: generate a synthetic map and bake it.
//!
//! The source comes from [`parva_mapbake::synth_source`] and goes through the
//! ordinary baker, so the artifact is one a game can read like any other. Equal
//! province counts and seeds give bit-equal artifacts, so a large map is made
//! again where it is needed instead of being kept. An existing artifact is
//! replaced only with `--force`; `--dry-run` writes nothing.

use std::path::PathBuf;

use clap::Args;
use clap::builder::RangedU64ValueParser;
use parva_content::Fingerprint;
use parva_mapbake::{MAX_PROVINCES, MIN_PROVINCES};
use schemars::JsonSchema;
use serde::Serialize;

use super::bake_map::BakeStatsOut;
use super::outputs;
use super::{hash, path_text, write_file};
use crate::codes;
use crate::output::{CliError, Done, Render};

/// Arguments of `gen-map`.
#[derive(Args, Clone, Debug)]
pub struct GenMapArgs {
    /// How many provinces the map has (1 to 65535).
    #[arg(
        long,
        value_name = "N",
        value_parser = RangedU64ValueParser::<u32>::new()
            .range(u64::from(MIN_PROVINCES)..=u64::from(MAX_PROVINCES))
    )]
    pub provinces: u32,
    /// Seed of the map.
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    /// Where to write the artifact.
    #[arg(long, short = 'o', value_name = "FILE")]
    pub out: PathBuf,
    /// Generate and bake, say where the artifact would be written, write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace the artifact file if it exists.
    #[arg(long)]
    pub force: bool,
}

/// Result of `gen-map`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct GenMapResult {
    /// Provinces asked for.
    pub provinces: u32,
    /// Seed of the map.
    pub seed: u64,
    /// Numbers describing the baked map.
    pub stats: BakeStatsOut,
    /// Hash of the generated map source (`0x` and 16 hex digits).
    pub source_hash: String,
    /// Where the artifact was written; absent with `--dry-run`.
    pub artifact: Option<String>,
    /// Size of the artifact in bytes.
    pub artifact_bytes: u64,
    /// Fingerprint of the artifact (hex, 32 bytes).
    pub artifact_fingerprint: String,
    /// Whether this was a `--dry-run`: nothing was written.
    pub dry_run: bool,
    /// Where `--dry-run` found the artifact would be written.
    pub would_write: Option<String>,
}

impl Render for GenMapResult {
    fn text(&self) -> String {
        let stats = &self.stats;
        let mut lines = vec![format!(
            "generated {}x{} map from seed {}: {} provinces ({} land, {} water, {} impassable), {} links",
            stats.width,
            stats.height,
            self.seed,
            stats.provinces,
            stats.land,
            stats.water,
            stats.impassable,
            stats.links
        )];
        if let Some(path) = &self.artifact {
            lines.push(format!("wrote {path} ({} bytes)", self.artifact_bytes));
        }
        if let Some(path) = &self.would_write {
            lines.push(format!("dry run: would write {path}"));
        }
        lines.join("\n")
    }
}

/// An error of the generator or the baker on a source the generator made.
fn generator_bug(error: impl std::fmt::Display) -> Done<GenMapResult> {
    Done::failed(CliError::new(
        codes::INTERNAL,
        format!("the generated map did not bake (a generator bug): {error}"),
    ))
}

/// Runs `gen-map`.
pub fn run(args: &GenMapArgs) -> Done<GenMapResult> {
    if let Err(error) = outputs::check(&[("map", &args.out)], args.force) {
        return Done::failed(error);
    }
    let source = match parva_mapbake::synth_source(args.provinces, args.seed) {
        Ok(source) => source,
        Err(error) => return generator_bug(error),
    };
    let output = match parva_mapbake::bake(&source) {
        Ok(output) => output,
        Err(error) => return generator_bug(error),
    };
    let Some(stats) = &output.report.stats else {
        return generator_bug("the baker gave no statistics");
    };
    let mut result = GenMapResult {
        provinces: args.provinces,
        seed: args.seed,
        stats: BakeStatsOut::from(stats),
        source_hash: hash(stats.source_hash),
        artifact: None,
        artifact_bytes: output.artifact.len() as u64,
        artifact_fingerprint: Fingerprint::of_bytes(&output.artifact).to_hex(),
        dry_run: args.dry_run,
        would_write: None,
    };
    if args.dry_run {
        result.would_write = Some(path_text(&args.out));
    } else {
        if let Err(error) = write_file(&args.out, &output.artifact) {
            return Done::failed_with(result, error);
        }
        result.artifact = Some(path_text(&args.out));
    }
    Done::ok(result)
}
