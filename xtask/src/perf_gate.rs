//! `perf-gate`: how many instructions the headless simulation takes.
//!
//! Builds the release binary of the sandbox without its client, runs a fixed number of ticks
//! from a fixed seed under Cachegrind (`valgrind`, Linux) and compares the instructions of the
//! whole process with those of `xtask/perf-baseline.json`. Instruction counts hardly depend on
//! the load of the machine, so a shared CI runner can see a small regression; they do depend on
//! the target and the compiler, so a baseline of another target or compiler is not compared
//! with. Wall-clock tick times of a second run without Cachegrind are written beside them, for
//! information: nothing is decided on them.
//!
//! By default the command only reports and exits `0`, whatever the number is. With `--gate` it
//! exits `1` when the count is above the baseline by more than the band of the baseline file,
//! and `2` when there is nothing to judge by (no baseline, no band, another target or
//! compiler). Errors of the measurement itself exit `2` in both modes.
//!
//! The baseline is renewed like a golden value: by hand, on purpose, in a commit of its own
//! reason, with the number that the CI job reports.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde_json::{Value, json};

use crate::package::{cargo, target_directory, text_error, workspace_root};

/// The game that is measured.
const GAME: &str = "sandbox";

/// Where the committed baseline is, from the workspace root.
const BASELINE: &str = "xtask/perf-baseline.json";

/// Exit status: measured, and nothing to complain about (or only reporting).
const PASSED: u8 = 0;
/// Exit status: `--gate` and the count is above the band.
const REGRESSED: u8 = 1;
/// Exit status: the measurement failed, or `--gate` has nothing to judge by.
const UNUSABLE: u8 = 2;

/// What `perf-gate` was asked to do.
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    gate: bool,
    baseline: Option<PathBuf>,
    out: Option<PathBuf>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args::default();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("`{arg}` needs a value"));
        match arg.as_str() {
            "--gate" => parsed.gate = true,
            "--baseline" => parsed.baseline = Some(PathBuf::from(value()?)),
            "--out" => parsed.out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(parsed)
}

/// The baseline file: the workload, what it was measured on, and what it took.
#[derive(Debug, PartialEq, Eq)]
struct Baseline {
    seed: u64,
    ticks: u64,
    /// `<arch>-<os>` of the machine that measured `instructions`.
    target: String,
    /// Version of the compiler that built the measured binary.
    rustc: String,
    /// `None` until a first count of the target has been recorded.
    instructions: Option<u64>,
    /// The largest increase that `--gate` accepts, in hundredths of a percent. `None` until
    /// the noise of the count has been measured.
    max_increase_basis_points: Option<u64>,
}

/// Reads a baseline. Every field has to be there, so that a misspelt name is an error and not
/// a gate that silently has no band.
fn parse_baseline(text: &str) -> Result<Baseline, String> {
    let root: Value = serde_json::from_str(text).map_err(|error| format!("not JSON: {error}"))?;
    let field = |key: &str| root.get(key).ok_or_else(|| format!("`{key}` is missing"));
    let number = |key: &str| {
        field(key)?
            .as_u64()
            .ok_or_else(|| format!("`{key}` is not a whole number"))
    };
    let text = |key: &str| {
        field(key)?
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("`{key}` is not a string"))
    };
    let optional = |key: &str| {
        let value = field(key)?;
        if value.is_null() {
            Ok(None)
        } else {
            number(key).map(Some)
        }
    };
    let instructions = optional("instructions")?;
    if instructions == Some(0) {
        return Err("`instructions` is zero".to_owned());
    }
    Ok(Baseline {
        seed: number("seed")?,
        ticks: number("ticks")?,
        target: text("target")?,
        rustc: text("rustc")?,
        instructions,
        max_increase_basis_points: optional("max_increase_basis_points")?,
    })
}

/// Wall-clock time per tick, in nanoseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TickTime {
    p50: u64,
    p99: u64,
    max: u64,
    mean: u64,
}

/// What one `run --format json` of the game said.
#[derive(Debug, PartialEq, Eq)]
struct RunSummary {
    ticks_run: u64,
    final_hash: String,
    /// Present for a run with `--measure`.
    tick_time: Option<TickTime>,
}

fn parse_run(text: &str) -> Result<RunSummary, String> {
    let root: Value =
        serde_json::from_str(text).map_err(|error| format!("the run printed no JSON: {error}"))?;
    let missing = |what: &str| format!("the run reported no `{what}`");
    let result = root.get("result").ok_or_else(|| missing("result"))?;
    let tick_time = result
        .pointer("/metrics/tick_time")
        .filter(|value| !value.is_null())
        .map(|value| {
            let part = |key: &str| {
                value
                    .get(key)
                    .and_then(Value::as_u64)
                    .ok_or_else(|| missing(key))
            };
            Ok::<_, String>(TickTime {
                p50: part("p50_ns")?,
                p99: part("p99_ns")?,
                max: part("max_ns")?,
                mean: part("mean_ns")?,
            })
        })
        .transpose()?;
    Ok(RunSummary {
        ticks_run: result
            .get("ticks_run")
            .and_then(Value::as_u64)
            .ok_or_else(|| missing("ticks_run"))?,
        final_hash: result
            .get("final_hash")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| missing("final_hash"))?,
        tick_time,
    })
}

/// The instructions (`Ir`) of a Cachegrind output file: the column of the `summary:` line that
/// the `events:` line names.
fn parse_cachegrind(text: &str) -> Result<u64, String> {
    let line = |prefix: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(prefix))
            .ok_or_else(|| format!("the Cachegrind output has no `{prefix}` line"))
    };
    let column = line("events:")?
        .split_whitespace()
        .position(|event| event == "Ir")
        .ok_or("the Cachegrind output does not count `Ir`")?;
    line("summary:")?
        .split_whitespace()
        .nth(column)
        .and_then(|count| count.parse().ok())
        .ok_or_else(|| "the Cachegrind summary holds no instruction count".to_owned())
}

/// A count and where it came from.
#[derive(Debug, PartialEq, Eq)]
struct Measurement {
    instructions: u64,
    target: String,
    rustc: String,
    valgrind: String,
    final_hash: String,
    tick_time: TickTime,
}

/// How a measurement stands against a baseline.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The baseline has no count yet.
    NoBaseline,
    /// The count of the baseline is of another target or compiler.
    NotComparable,
    /// Compared, but the baseline has no band yet.
    NoBand { change: i128 },
    /// Not above the band. A count far below the baseline is here too.
    Within { change: i128 },
    /// Above the baseline by more than the band.
    Above { change: i128 },
}

impl Verdict {
    fn name(&self) -> &'static str {
        match self {
            Verdict::NoBaseline => "no_baseline",
            Verdict::NotComparable => "not_comparable",
            Verdict::NoBand { .. } => "no_band",
            Verdict::Within { .. } => "within_band",
            Verdict::Above { .. } => "above_band",
        }
    }

    /// The change from the baseline in basis points, when the two were compared.
    fn change(&self) -> Option<i128> {
        match self {
            Verdict::NoBaseline | Verdict::NotComparable => None,
            Verdict::NoBand { change } | Verdict::Within { change } | Verdict::Above { change } => {
                Some(*change)
            }
        }
    }

    fn exit_status(&self, gate: bool) -> u8 {
        match self {
            _ if !gate => PASSED,
            Verdict::Within { .. } => PASSED,
            Verdict::Above { .. } => REGRESSED,
            Verdict::NoBaseline | Verdict::NotComparable | Verdict::NoBand { .. } => UNUSABLE,
        }
    }
}

fn judge(baseline: &Baseline, measured: &Measurement) -> Verdict {
    let Some(base) = baseline.instructions else {
        return Verdict::NoBaseline;
    };
    if baseline.target != measured.target || baseline.rustc != measured.rustc {
        return Verdict::NotComparable;
    }
    let base = i128::from(base);
    let difference = i128::from(measured.instructions) - base;
    let change = difference * 10_000 / base;
    match baseline.max_increase_basis_points {
        None => Verdict::NoBand { change },
        // Compared as products, so that the division above cannot round an excess away.
        Some(band) if difference * 10_000 > i128::from(band) * base => Verdict::Above { change },
        Some(_) => Verdict::Within { change },
    }
}

/// Basis points as a signed percentage.
fn percent(basis_points: i128) -> String {
    let sign = if basis_points < 0 { '-' } else { '+' };
    let size = basis_points.unsigned_abs();
    format!("{sign}{}.{:02}%", size / 100, size % 100)
}

/// The sentence that says what the verdict means.
fn explain(verdict: &Verdict, baseline: &Baseline, gate: bool) -> String {
    let change = verdict.change().map(percent).unwrap_or_default();
    let band = baseline
        .max_increase_basis_points
        .map(|band| percent(i128::from(band)))
        .unwrap_or_default();
    let text = match verdict {
        Verdict::NoBaseline => "no count is recorded in the baseline yet".to_owned(),
        Verdict::NotComparable => format!(
            "the baseline is of {} and rustc {}, so it is not compared with",
            baseline.target, baseline.rustc
        ),
        Verdict::NoBand { .. } => {
            format!("{change} against the baseline; the baseline has no band yet")
        }
        Verdict::Within { .. } => {
            format!("{change} against the baseline, within the band of {band}")
        }
        Verdict::Above { .. } => {
            format!("{change} against the baseline, ABOVE the band of {band}")
        }
    };
    let mode = if gate {
        ""
    } else {
        " (report only, the exit code does not depend on it)"
    };
    format!("{text}{mode}")
}

/// The report file.
fn report(baseline: &Baseline, measured: &Measurement, verdict: &Verdict) -> Value {
    json!({
        "package": GAME,
        "seed": baseline.seed,
        "ticks": baseline.ticks,
        "target": measured.target,
        "rustc": measured.rustc,
        "valgrind": measured.valgrind,
        "instructions": measured.instructions,
        "final_hash": measured.final_hash,
        "tick_time_ns": {
            "p50": measured.tick_time.p50,
            "p99": measured.tick_time.p99,
            "max": measured.tick_time.max,
            "mean": measured.tick_time.mean,
        },
        "baseline_instructions": baseline.instructions,
        // A change too large for `i64` is written as `null`; the verdict does not use this field.
        "change_basis_points": verdict.change().and_then(|change| i64::try_from(change).ok()),
        "max_increase_basis_points": baseline.max_increase_basis_points,
        "verdict": verdict.name(),
    })
}

/// The standard output of a command that has to succeed.
fn output_of(command: &mut Command, what: &str) -> Result<String, String> {
    let output = command
        .output()
        .map_err(text_error(format!("cannot run {what}")))?;
    if !output.status.success() {
        return Err(format!(
            "{what} failed ({}):\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{what} printed bytes that are not UTF-8"))
}

/// The version of the compiler that cargo builds with here, e.g. `1.100.1`.
fn rustc_version() -> Result<String, String> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let text = output_of(
        Command::new(rustc)
            .arg("--version")
            .current_dir(workspace_root()),
        "`rustc --version`",
    )?;
    text.split_whitespace()
        .nth(1)
        .map(str::to_owned)
        .ok_or_else(|| format!("unexpected `rustc --version`: {}", text.trim()))
}

/// Whether an environment variable of this name changes the code of a release build: compiler
/// flags in any of the forms cargo reads them, and overrides of the release profile.
fn changes_the_build(name: &str) -> bool {
    matches!(
        name,
        "RUSTFLAGS" | "CARGO_ENCODED_RUSTFLAGS" | "CARGO_BUILD_RUSTFLAGS"
    ) || name.starts_with("CARGO_PROFILE_RELEASE_")
        || (name.starts_with("CARGO_TARGET_") && name.ends_with("_RUSTFLAGS"))
}

/// Builds the release binary without the client into `target`. The compiler flags and release
/// profile overrides of the environment are left out: they would change the count.
fn build(target: &Path) -> Result<PathBuf, String> {
    let mut command = Command::new(cargo());
    command
        .args(["build", "--release", "--locked", "-p", GAME])
        .arg("--no-default-features")
        .args(["--features", "economy"])
        .current_dir(workspace_root())
        .env("CARGO_TARGET_DIR", target);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(changes_the_build) {
            command.env_remove(&name);
        }
    }
    let status = command
        .status()
        .map_err(text_error("cannot run `cargo build`"))?;
    if !status.success() {
        return Err("the release build failed".to_owned());
    }
    Ok(target.join("release").join(GAME))
}

/// `run` of the workload, with an environment of its own so that the variables of the caller
/// are not part of the count. `program` is the binary, or Valgrind with the binary as argument.
fn run_command(mut program: Command, baseline: &Baseline, data: &Path) -> Command {
    program.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        program.env("PATH", path);
    }
    program
        // The simulation has one thread; this keeps it so if a library ever takes a pool.
        .env("RAYON_NUM_THREADS", "1")
        .args(["run", "--headless", "--format", "json"])
        .args(["--seed", &baseline.seed.to_string()])
        .args(["--ticks", &baseline.ticks.to_string()])
        .args(["--set", "log.file=false"])
        .arg("--data-dir")
        .arg(data);
    program
}

/// Builds the game, times it once and counts the instructions of a second run.
fn measure(baseline: &Baseline) -> Result<Measurement, String> {
    let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    let rustc = rustc_version()?;
    let valgrind = output_of(
        Command::new("valgrind").arg("--version"),
        "`valgrind --version` (perf-gate needs Valgrind, which runs on Linux)",
    )?
    .trim()
    .to_owned();

    // A target directory of its own: a build with the client must not replace the binary.
    let scratch = target_directory()?.join("perf");
    let binary = build(&scratch)?;
    let data = scratch.join("data");
    let counts = scratch.join("cachegrind.out");

    // The timed run comes first, so that the counted run always finds what a first run leaves
    // behind.
    let timed = parse_run(&output_of(
        run_command(Command::new(&binary), baseline, &data).arg("--measure"),
        "the timed run",
    )?)?;

    let mut out_file = std::ffi::OsString::from("--cachegrind-out-file=");
    out_file.push(&counts);
    let mut cachegrind = Command::new("valgrind");
    cachegrind
        .args(["--tool=cachegrind", "--cache-sim=no"])
        .arg(out_file)
        .arg(&binary);
    // A count of an earlier run must not be read for this one.
    if counts.exists() {
        fs::remove_file(&counts).map_err(text_error(counts.display()))?;
    }
    let counted = parse_run(&output_of(
        &mut run_command(cachegrind, baseline, &data),
        "the run under Cachegrind",
    )?)?;

    if counted.ticks_run != baseline.ticks {
        return Err(format!(
            "the run computed {} tick(s) instead of {}",
            counted.ticks_run, baseline.ticks
        ));
    }
    if counted.final_hash != timed.final_hash {
        return Err(format!(
            "the two runs ended in different worlds ({} and {})",
            timed.final_hash, counted.final_hash
        ));
    }
    let instructions =
        parse_cachegrind(&fs::read_to_string(&counts).map_err(text_error(counts.display()))?)?;
    Ok(Measurement {
        instructions,
        target,
        rustc,
        valgrind,
        final_hash: counted.final_hash,
        tick_time: timed
            .tick_time
            .ok_or("the timed run reported no `tick_time`")?,
    })
}

fn gate(args: &Args) -> Result<u8, String> {
    let path = args
        .baseline
        .clone()
        .unwrap_or_else(|| workspace_root().join(BASELINE));
    let baseline = fs::read_to_string(&path)
        .map_err(text_error(path.display()))
        .and_then(|text| {
            parse_baseline(&text).map_err(|error| format!("{}: {error}", path.display()))
        })?;
    let measured = measure(&baseline)?;
    let verdict = judge(&baseline, &measured);

    println!(
        "perf-gate: {} instructions ({GAME}, seed {}, {} ticks, {}, rustc {}, {})",
        measured.instructions,
        baseline.seed,
        baseline.ticks,
        measured.target,
        measured.rustc,
        measured.valgrind
    );
    let time = measured.tick_time;
    println!(
        "perf-gate: tick time p50 {} ns, p99 {} ns, max {} ns, mean {} ns",
        time.p50, time.p99, time.max, time.mean
    );
    println!("perf-gate: {}", explain(&verdict, &baseline, args.gate));

    if let Some(out) = &args.out {
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(text_error(parent.display()))?;
        }
        let document = format!("{:#}\n", report(&baseline, &measured, &verdict));
        fs::write(out, document).map_err(text_error(out.display()))?;
    }
    Ok(verdict.exit_status(args.gate))
}

pub fn perf_gate(args: impl Iterator<Item = String>) -> ExitCode {
    match parse_args(args).and_then(|args| gate(&args)) {
        Ok(status) => ExitCode::from(status),
        Err(message) => {
            eprintln!("perf-gate: {message}");
            ExitCode::from(UNUSABLE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn baseline(instructions: Option<u64>, band: Option<u64>) -> Baseline {
        Baseline {
            seed: 1,
            ticks: 100,
            target: "x86_64-linux".to_owned(),
            rustc: "1.100.1".to_owned(),
            instructions,
            max_increase_basis_points: band,
        }
    }

    fn measured(instructions: u64) -> Measurement {
        Measurement {
            instructions,
            target: "x86_64-linux".to_owned(),
            rustc: "1.100.1".to_owned(),
            valgrind: "valgrind-3.22.0".to_owned(),
            final_hash: "0x1".to_owned(),
            tick_time: TickTime {
                p50: 1,
                p99: 2,
                max: 3,
                mean: 1,
            },
        }
    }

    #[test]
    fn five_percent_more_fails_the_gate_and_only_the_gate() {
        let base = baseline(Some(1_000_000_000), Some(100));
        let verdict = judge(&base, &measured(1_050_000_000));
        assert_eq!(verdict, Verdict::Above { change: 500 });
        assert_eq!(verdict.exit_status(true), 1);
        assert_eq!(verdict.exit_status(false), 0);
    }

    #[test]
    fn the_band_itself_passes_and_one_instruction_more_does_not() {
        let base = baseline(Some(1_000_000), Some(100));
        assert_eq!(
            judge(&base, &measured(1_010_000)),
            Verdict::Within { change: 100 }
        );
        // Still 100 basis points after the division, but above the band.
        assert_eq!(
            judge(&base, &measured(1_010_001)),
            Verdict::Above { change: 100 }
        );
        let faster = judge(&base, &measured(500_000));
        assert_eq!(faster, Verdict::Within { change: -5000 });
        assert_eq!(faster.exit_status(true), 0);
    }

    #[test]
    fn a_gate_with_nothing_to_judge_by_is_unusable() {
        let mut other_target = baseline(Some(100), Some(100));
        other_target.target = "aarch64-linux".to_owned();
        let mut other_compiler = baseline(Some(100), Some(100));
        other_compiler.rustc = "1.99.0".to_owned();
        for (base, expected) in [
            (baseline(None, None), "no_baseline"),
            (baseline(None, Some(100)), "no_baseline"),
            (baseline(Some(100), None), "no_band"),
            (other_target, "not_comparable"),
            (other_compiler, "not_comparable"),
        ] {
            let verdict = judge(&base, &measured(105));
            assert_eq!(verdict.name(), expected);
            assert_eq!(verdict.exit_status(true), 2, "{expected}");
            assert_eq!(verdict.exit_status(false), 0, "{expected}");
        }
    }

    #[test]
    fn percentages_keep_their_sign_and_hundredths() {
        assert_eq!(percent(500), "+5.00%");
        assert_eq!(percent(7), "+0.07%");
        assert_eq!(percent(-12), "-0.12%");
        assert_eq!(percent(0), "+0.00%");
    }

    #[test]
    fn the_report_carries_the_count_and_the_verdict() {
        let base = baseline(Some(1000), Some(100));
        let measured = measured(1050);
        let value = report(&base, &measured, &judge(&base, &measured));
        assert_eq!(value["instructions"], 1050);
        assert_eq!(value["baseline_instructions"], 1000);
        assert_eq!(value["change_basis_points"], 500);
        assert_eq!(value["verdict"], "above_band");
        assert_eq!(value["tick_time_ns"]["p99"], 2);
    }

    #[test]
    fn the_committed_baseline_reads() {
        let committed = parse_baseline(include_str!("../perf-baseline.json")).expect("valid");
        assert!(committed.ticks > 0);
        assert_eq!(committed.target, "x86_64-linux");
    }

    #[test]
    fn a_baseline_with_a_missing_or_wrong_field_is_an_error() {
        let full = r#"{"seed":1,"ticks":2,"target":"t","rustc":"r",
            "instructions":3,"max_increase_basis_points":null}"#;
        assert!(parse_baseline(full).is_ok());
        for (from, to) in [
            (r#""max_increase_basis_points""#, r#""max_increase""#),
            (r#""instructions":3"#, r#""instructions":0"#),
            (r#""instructions":3"#, r#""instructions":"3""#),
            (r#""ticks":2"#, r#""ticks":null"#),
        ] {
            assert!(parse_baseline(&full.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn the_instruction_count_is_read_from_the_summary_line() {
        let output = "desc: I1 cache\ncmd: sandbox\nevents: Ir\nfl=a\n1 2\nsummary: 247635609\n";
        assert_eq!(parse_cachegrind(output), Ok(247_635_609));
        assert_eq!(parse_cachegrind("events: Dr Ir\nsummary: 4 9\n"), Ok(9));
        assert!(parse_cachegrind("events: Ir\n").is_err());
        assert!(parse_cachegrind("events: Dr\nsummary: 4\n").is_err());
    }

    #[test]
    fn a_run_is_read_with_and_without_tick_times() {
        let measured = r#"{"result":{"ticks_run":3,"final_hash":"0xa","metrics":
            {"tick_time":{"p50_ns":1,"p99_ns":2,"max_ns":3,"mean_ns":4}}}}"#;
        let run = parse_run(measured).expect("valid");
        assert_eq!(run.ticks_run, 3);
        assert_eq!(run.final_hash, "0xa");
        assert_eq!(run.tick_time.map(|time| time.mean), Some(4));
        let plain = r#"{"result":{"ticks_run":3,"final_hash":"0xa","metrics":{"tick_time":null}}}"#;
        assert_eq!(parse_run(plain).expect("valid").tick_time, None);
        assert!(parse_run(r#"{"result":null}"#).is_err());
        assert!(parse_run("not json").is_err());
    }

    #[test]
    fn the_variables_that_change_a_release_build_are_recognised() {
        for name in [
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
            "CARGO_PROFILE_RELEASE_OPT_LEVEL",
            "CARGO_PROFILE_RELEASE_LTO",
        ] {
            assert!(changes_the_build(name), "{name}");
        }
        for name in [
            "CARGO_TARGET_DIR",
            "CARGO_HOME",
            "CARGO_PROFILE_DEV_DEBUG",
            "PATH",
        ] {
            assert!(!changes_the_build(name), "{name}");
        }
    }

    fn strings(args: &[&str]) -> std::vec::IntoIter<String> {
        args.iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn arguments_are_read_and_unknown_ones_refused() {
        assert_eq!(parse_args(strings(&[])), Ok(Args::default()));
        assert_eq!(
            parse_args(strings(&[
                "--gate",
                "--baseline",
                "b.json",
                "--out",
                "r.json"
            ])),
            Ok(Args {
                gate: true,
                baseline: Some(PathBuf::from("b.json")),
                out: Some(PathBuf::from("r.json")),
            })
        );
        assert!(parse_args(strings(&["--out"])).is_err());
        assert!(parse_args(strings(&["--bogus"])).is_err());
    }
}
