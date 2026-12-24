//! Sandbox Realm map curation tool (ADR-020, ADR-022).
//!
//! ```text
//! sandbox_mapsrc generate --raw <raw dir> --map <map dir>   raw Natural Earth data -> <map>/source
//! sandbox_mapsrc bake     --map <map dir>                   <map>/source -> <map>/baked/sandbox.pmap
//! sandbox_mapsrc check    --raw <raw dir> --map <map dir>   regenerate both and compare byte for byte
//! ```
//!
//! The tool is a curation tool, not simulation code: it uses floats freely, which the engine's
//! `clippy.toml` (picked up from the repository root) otherwise bans.
#![allow(clippy::disallowed_types)]

mod curate;
mod emit;
mod raster;
mod shapefile;
mod verify;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use parva_mapbake::{BakeError, BakeReport, Severity};

/// File name of the baked artifact inside `<map>/baked`.
const ARTIFACT_FILE: &str = "sandbox.pmap";
/// The hand-written geography file inside `<map>/source`.
const GEOGRAPHY_FILE: &str = "geography.jsonc";
/// Province count the sandbox map must stay inside (ADR-022).
const PROVINCES: std::ops::RangeInclusive<u32> = 300..=1000;
/// Budget for `provinces.png` plus the baked artifact, bytes.
const SIZE_BUDGET: u64 = 8_000_000;

const USAGE: &str = "usage:
  sandbox_mapsrc generate --raw <raw dir> --map <map dir>
  sandbox_mapsrc bake --map <map dir>
  sandbox_mapsrc check --raw <raw dir> --map <map dir>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(Failure::Usage(message)) => {
            eprintln!("{message}\n\n{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Run(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

enum Failure {
    Usage(String),
    Run(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Run(message)
    }
}

struct Options {
    raw: Option<PathBuf>,
    map: Option<PathBuf>,
}

fn parse_options(args: &[String]) -> Result<Options, Failure> {
    let mut options = Options {
        raw: None,
        map: None,
    };
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let slot = match flag.as_str() {
            "--raw" => &mut options.raw,
            "--map" => &mut options.map,
            other => return Err(Failure::Usage(format!("unknown argument `{other}`"))),
        };
        let value = iter
            .next()
            .ok_or_else(|| Failure::Usage(format!("`{flag}` needs a value")))?;
        *slot = Some(PathBuf::from(value));
    }
    Ok(options)
}

fn need(value: Option<PathBuf>, flag: &str) -> Result<PathBuf, Failure> {
    value.ok_or_else(|| Failure::Usage(format!("missing {flag}")))
}

/// Runs a command; `Ok(false)` means the command ran but the check it performs failed.
fn run(args: &[String]) -> Result<bool, Failure> {
    let Some((command, rest)) = args.split_first() else {
        return Err(Failure::Usage("missing command".to_owned()));
    };
    let options = parse_options(rest)?;
    match command.as_str() {
        "generate" => {
            let raw = need(options.raw, "--raw")?;
            let map = need(options.map, "--map")?;
            let (curated, files) = curate_raw(&raw)?;
            write_source(&map.join("source"), &files)?;
            println!(
                "generated {} provinces on a {}x{} raster into {}",
                curated.provinces.len(),
                curated.width,
                curated.height,
                map.join("source").display()
            );
            Ok(true)
        }
        "bake" => {
            let map = need(options.map, "--map")?;
            let output = bake(&map.join("source"))?;
            let target = map.join("baked");
            std::fs::create_dir_all(&target)
                .map_err(|error| format!("cannot create {}: {error}", target.display()))?;
            let file = target.join(ARTIFACT_FILE);
            std::fs::write(&file, &output.artifact)
                .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
            print_report(&output.report);
            println!("baked {} ({} bytes)", file.display(), output.artifact.len());
            Ok(true)
        }
        "check" => {
            let raw = need(options.raw, "--raw")?;
            let map = need(options.map, "--map")?;
            Ok(check(&raw, &map)?)
        }
        other => Err(Failure::Usage(format!("unknown command `{other}`"))),
    }
}

fn curate_raw(raw: &Path) -> Result<(curate::Curated, emit::SourceFiles), String> {
    let data = verify::load_verified(raw)?;
    println!(
        "raw data verified (extracted .shp/.dbf{})",
        if data.archive_verified {
            " and the archive"
        } else {
            "; the archive is not present"
        }
    );
    let shapes = shapefile::read_shp(&data.shp)?;
    let table = shapefile::read_dbf(
        &data.dbf,
        &[
            "adm1_code",
            "adm0_a3",
            "admin",
            "iso_3166_2",
            "name",
            "name_en",
        ],
    )?;
    let features = shapefile::join(shapes, table)?;
    let curated = curate::curate(&features)?;
    for note in &curated.notes {
        println!("note: {note}");
    }
    let files = emit::encode(&curated)?;
    Ok((curated, files))
}

fn write_source(dir: &Path, files: &emit::SourceFiles) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    for (name, bytes) in [
        (emit::RASTER_FILE, &files.raster),
        (emit::DEFINITIONS_FILE, &files.definitions),
        (emit::OVERRIDES_FILE, &files.overrides),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, bytes)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    Ok(())
}

/// `geography.jsonc` is written by hand, not generated: a regeneration bakes the one on disk.
fn copy_geography(from: &Path, to: &Path) -> Result<(), String> {
    let source = from.join(GEOGRAPHY_FILE);
    if !source.exists() {
        return Ok(());
    }
    std::fs::copy(&source, to.join(GEOGRAPHY_FILE))
        .map(|_| ())
        .map_err(|error| format!("cannot copy {}: {error}", source.display()))
}

fn bake(source: &Path) -> Result<parva_mapbake::BakeOutput, String> {
    match parva_mapbake::bake_dir(source) {
        Ok(output) => Ok(output),
        Err(BakeError::Rejected(report)) => {
            print_report(&report);
            Err("the map source was rejected by the baker".to_owned())
        }
        Err(error) => Err(error.to_string()),
    }
}

fn print_report(report: &BakeReport) {
    if let Some(stats) = &report.stats {
        println!(
            "map {}x{}: {} provinces ({} land, {} water, {} impassable), {} links ({} borders, {} overrides)",
            stats.width,
            stats.height,
            stats.provinces,
            stats.land,
            stats.water,
            stats.impassable,
            stats.links,
            stats.border_links,
            stats.override_links
        );
        println!(
            "borders: {} polylines, {} points; artifact {} bytes; source hash {:016x}",
            stats.polylines, stats.polyline_points, stats.artifact_bytes, stats.source_hash
        );
    }
    println!(
        "diagnostics: {} error(s), {} warning(s)",
        report.error_count(),
        report.warning_count()
    );
    for diagnostic in report.diagnostics.iter().take(30) {
        let level = match diagnostic.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        println!(
            "  {level} {}: {}",
            diagnostic.code.as_str(),
            diagnostic.message
        );
    }
}

/// Scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, String> {
        let dir = std::env::temp_dir().join(format!("sandbox_mapsrc_check_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Regenerates the source and the artifact in a scratch directory and compares every file with
/// the one on disk. Needs neither `git` nor the network.
fn check(raw: &Path, map: &Path) -> Result<bool, String> {
    let scratch = Scratch::new()?;
    let (curated, files) = curate_raw(raw)?;
    let fresh_source = scratch.0.join("source");
    write_source(&fresh_source, &files)?;
    copy_geography(&map.join("source"), &fresh_source)?;
    let output = bake(&fresh_source)?;
    print_report(&output.report);

    let mut ok = true;
    let mut compare = |label: &str, fresh: &[u8], disk: PathBuf| match std::fs::read(&disk) {
        Ok(on_disk) if on_disk == fresh => {
            println!("ok       {label} ({} bytes)", fresh.len());
        }
        Ok(on_disk) => {
            ok = false;
            println!(
                "MISMATCH {label}: regenerated {} bytes, on disk {} bytes ({})",
                fresh.len(),
                on_disk.len(),
                disk.display()
            );
        }
        Err(error) => {
            ok = false;
            println!("MISSING  {label}: {} ({error})", disk.display());
        }
    };
    let source = map.join("source");
    compare(
        &format!("source/{}", emit::RASTER_FILE),
        &files.raster,
        source.join(emit::RASTER_FILE),
    );
    compare(
        &format!("source/{}", emit::DEFINITIONS_FILE),
        &files.definitions,
        source.join(emit::DEFINITIONS_FILE),
    );
    compare(
        &format!("source/{}", emit::OVERRIDES_FILE),
        &files.overrides,
        source.join(emit::OVERRIDES_FILE),
    );
    compare(
        &format!("baked/{ARTIFACT_FILE}"),
        &output.artifact,
        map.join("baked").join(ARTIFACT_FILE),
    );

    let provinces = u32::try_from(curated.provinces.len()).unwrap_or(u32::MAX);
    if PROVINCES.contains(&provinces) {
        println!(
            "ok       {provinces} provinces (allowed {}..={})",
            PROVINCES.start(),
            PROVINCES.end()
        );
    } else {
        ok = false;
        println!(
            "FAIL     {provinces} provinces; allowed {}..={}",
            PROVINCES.start(),
            PROVINCES.end()
        );
    }
    let total = files.raster.len() as u64 + output.artifact.len() as u64;
    if total < SIZE_BUDGET {
        println!("ok       provinces.png + sandbox.pmap = {total} bytes (budget {SIZE_BUDGET})");
    } else {
        ok = false;
        println!("FAIL     provinces.png + sandbox.pmap = {total} bytes (budget {SIZE_BUDGET})");
    }
    println!("{}", if ok { "check passed" } else { "check FAILED" });
    Ok(ok)
}
