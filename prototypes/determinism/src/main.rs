//! Prototype P5: does Decide (parallel) / Apply (canonical order) give the same
//! state hash for every thread count and on every OS?
//!
//! ```text
//! determinism [--ticks N] [--seed S] [--threads 1,4,7] [--checkpoint-every K] [--check]
//! ```
//!
//! Runs the same simulation once per thread count. Exits non-zero when two runs
//! disagree; with `--check` (golden seed and tick count only) it also compares
//! the hash with the golden value embedded in the source.

mod systems;

use std::process::ExitCode;

use systems::{GOLDEN_HASH, GOLDEN_SEED, GOLDEN_TICKS, simulate};

struct Args {
    ticks: u64,
    seed: u64,
    threads: Vec<usize>,
    checkpoint_every: u64,
    check: bool,
}

fn parse_args() -> Result<Args, String> {
    let hardware = std::thread::available_parallelism().map_or(2, usize::from);
    let mut args = Args {
        ticks: GOLDEN_TICKS,
        seed: GOLDEN_SEED,
        threads: vec![1, 4, hardware],
        checkpoint_every: 1_000,
        check: false,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(flag) = iter.next() {
        let mut value = |name: &str| iter.next().ok_or(format!("{name} needs a value"));
        match flag.as_str() {
            "--ticks" => args.ticks = parse_num(&value("--ticks")?)?,
            "--seed" => args.seed = parse_num(&value("--seed")?)?,
            "--checkpoint-every" => {
                args.checkpoint_every = parse_num(&value("--checkpoint-every")?)?
            }
            "--threads" => {
                args.threads = value("--threads")?
                    .split(',')
                    .map(|part| parse_num::<usize>(part).and_then(positive))
                    .collect::<Result<_, _>>()?;
            }
            "--check" => args.check = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if args.threads.is_empty() {
        return Err("--threads needs at least one count".into());
    }
    Ok(args)
}

fn parse_num<T: std::str::FromStr>(text: &str) -> Result<T, String> {
    text.trim()
        .parse()
        .map_err(|_| format!("not a number: {text}"))
}

fn positive(count: usize) -> Result<usize, String> {
    if count == 0 {
        Err("thread count must be at least 1".into())
    } else {
        Ok(count)
    }
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("determinism: {message}");
            return ExitCode::from(2);
        }
    };

    let mut runs = Vec::new();
    for &threads in &args.threads {
        let run = simulate(args.seed, args.ticks, threads, args.checkpoint_every);
        println!(
            "threads={} ticks={} hash={:#018x}",
            run.threads, args.ticks, run.final_hash
        );
        runs.push(run);
    }

    let first = &runs[0];
    let mut ok = true;
    for run in &runs[1..] {
        if run.final_hash != first.final_hash {
            eprintln!(
                "MISMATCH: {} thread(s) gave {:#018x}, {} thread(s) gave {:#018x}",
                run.threads, run.final_hash, first.threads, first.final_hash
            );
            ok = false;
        }
        if let Some(index) = (0..run.checkpoints.len().max(first.checkpoints.len()))
            .find(|&index| run.checkpoints.get(index) != first.checkpoints.get(index))
        {
            eprintln!(
                "CHECKPOINT MISMATCH at index {index}: {} thread(s) gave {:?}, {} thread(s) gave {:?}",
                run.threads,
                run.checkpoints.get(index),
                first.threads,
                first.checkpoints.get(index)
            );
            ok = false;
        }
    }

    if args.check {
        if args.seed == GOLDEN_SEED && args.ticks == GOLDEN_TICKS {
            if first.final_hash != GOLDEN_HASH {
                eprintln!(
                    "GOLDEN MISMATCH: got {:#018x}, embedded {:#018x}",
                    first.final_hash, GOLDEN_HASH
                );
                ok = false;
            }
        } else {
            eprintln!("--check needs the golden seed and tick count; golden comparison skipped");
            ok = false;
        }
    }

    if ok {
        println!("DETERMINISM_HASH {:#018x}", first.final_hash);
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
