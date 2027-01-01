//! Stress world: a synthetic game that measures the engine at scale.
//!
//! It is not a game to play. Its purpose is to load the engine with far more rows than the
//! reference game has, so that the cost of a tick can be measured. It is headless: it depends
//! on no presentation crate. The code here is simulation code and keeps the determinism rules
//! of ADR-010.
//!
//! A world is a [`Scenario`] (a profile of row counts, with loads that can be switched off,
//! and the `ai` and `knowledge` loads that can be switched on) on a baked map, usually a
//! synthetic one. [`StressGame`] implements [`parva_cli::Game`], and [`run`] is the whole
//! command line of the `stress` binary.

#![deny(clippy::float_arithmetic)]

pub mod ai;
pub mod commands;
pub mod content;
pub mod economy;
pub mod game;
pub mod map;
pub mod options;
pub mod setup;
pub mod systems;
pub mod tables;

use std::ffi::OsString;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use parva_cli::output::{CliError, Format, emit_error};
use parva_cli::{Io, codes, run_game};

pub use game::StressGame;
pub use map::StressMap;
pub use options::{Load, Options, Profile, Scenario, Shape};

/// [`tables::Province::kind`] of a land province.
pub const KIND_LAND: u8 = 0;
/// [`tables::Province::kind`] of a water province.
pub const KIND_WATER: u8 = 1;
/// [`tables::Province::kind`] of an impassable province.
pub const KIND_IMPASSABLE: u8 = 2;

/// Largest map file read.
const MAX_MAP_BYTES: u64 = 1 << 30;

/// Reads and decodes the map at `path`, and checks that it is the size `scenario` wants.
fn load_map(path: &Path, scenario: Option<&Scenario>) -> Result<Arc<StressMap>, CliError> {
    let shown = path.display();
    let read_error =
        |error: std::io::Error| CliError::new(codes::IO_READ, format!("{shown}: {error}"));
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(read_error)?
        .take(MAX_MAP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > MAX_MAP_BYTES {
        return Err(CliError::new(
            codes::IO_READ,
            format!("{shown}: a map file is at most {MAX_MAP_BYTES} bytes"),
        ));
    }
    let map = StressMap::decode(&bytes)
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("{shown}: {error}")))?;
    let provinces = map.graph().province_count();
    if let Some(scenario) = scenario
        && u32::try_from(provinces) != Ok(scenario.shape().provinces)
    {
        return Err(CliError::new(
            codes::USAGE_INVALID,
            format!(
                "{shown} has {provinces} provinces, profile {} wants {}",
                scenario.profile().name(),
                scenario.shape().provinces
            ),
        ));
    }
    Ok(map)
}

/// Whether the command line asked for JSON, for an error of the stress options.
fn wanted_format(args: &[OsString]) -> Format {
    let json = args.iter().any(|arg| arg == "--format=json")
        || args
            .windows(2)
            .any(|pair| pair[0] == "--format" && pair[1] == "json");
    if json { Format::Json } else { Format::Text }
}

/// Runs the command line of the `stress` binary; returns the process exit code.
pub fn run<I, T>(args: I, io: &mut Io<'_>) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let format = wanted_format(&args);
    let fail = |error: CliError, io: &mut Io<'_>| emit_error("parse", format, error, io);
    let (options, rest) = match options::extract(args) {
        Ok(split) => split,
        Err(message) => return fail(CliError::new(codes::USAGE_INVALID, message), io),
    };
    let map = match &options.map {
        Some(path) => match load_map(path, options.scenario.as_ref()) {
            Ok(map) => Some(map),
            Err(error) => return fail(error, io),
        },
        None => None,
    };
    if rest
        .get(1)
        .is_none_or(|first| first == "--help" || first == "-h" || first == "help")
    {
        let _ = writeln!(io.out, "{}", options::USAGE);
    }
    run_game(&StressGame::new(options.scenario, map), rest, io)
}
