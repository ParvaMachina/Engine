//! CLI of prototype P4: `--bench`, `--check "<expr>"`, `--explain "<expr>"`.

// The benchmark measures wall-clock time on purpose; this binary is not
// simulation code, so the ADR-010 ban on `Instant` does not apply to it.
#![allow(clippy::disallowed_types)]

use std::hint::black_box;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use parva_det::{Fx, hash_bytes, rng_u64};
use rule_compiler::{Ctx, Program, Record, Schema, Scope, compile};

const CONDITIONS: usize = 1_000;
const ACTORS: usize = 200;
const PASSES: usize = 21;
const SEED: u64 = 0x5eed_0004;

const USAGE: &str = "usage: rule_compiler --bench | --check \"<expr>\" | --explain \"<expr>\"";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--bench" => bench(),
        [flag, expr] if flag == "--check" => check(expr),
        [flag, expr] if flag == "--explain" => explain(expr),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn compile_or_report(source: &str, schema: &Schema) -> Result<Program, ExitCode> {
    compile(source, schema).map_err(|error| {
        eprintln!("{}", error.render(source));
        ExitCode::from(1)
    })
}

fn check(source: &str) -> ExitCode {
    let schema = Schema::sample();
    let program = match compile_or_report(source, &schema) {
        Ok(program) => program,
        Err(code) => return code,
    };
    println!(
        "ok: type {}; reads: [{}]; {} IR nodes",
        program.ty(),
        program.read_names(&schema).join(", "),
        program.node_count()
    );
    ExitCode::SUCCESS
}

fn sample_records(schema: &Schema) -> Result<(Record, Record), String> {
    let mut actor = Record::zeroed(schema, Scope::Actor);
    let mut target = Record::zeroed(schema, Scope::Target);
    {
        actor.set_fx(schema, Scope::Actor, "stability", Fx::from_int(60))?;
        actor.set_fx(schema, Scope::Actor, "wealth", Fx::from_ratio(241, 2))?;
        actor.set_fx(schema, Scope::Actor, "age", Fx::from_int(42))?;
        actor.set_bool(schema, Scope::Actor, "is_ruler", true)?;
        target.set_fx(schema, Scope::Target, "stability", Fx::from_int(35))?;
        target.set_fx(schema, Scope::Target, "wealth", Fx::from_int(80))?;
        target.set_bool(schema, Scope::Target, "hostile", false)?;
    }
    Ok((actor, target))
}

fn explain(source: &str) -> ExitCode {
    let schema = Schema::sample();
    let program = match compile_or_report(source, &schema) {
        Ok(program) => program,
        Err(code) => return code,
    };
    let (actor, target) = match sample_records(&schema) {
        Ok(records) => records,
        Err(message) => {
            eprintln!("internal error: {message}");
            return ExitCode::from(1);
        }
    };
    println!("sample actor:  stability=60 wealth=120.5 age=42 is_ruler=true");
    println!("sample target: stability=35 wealth=80 hostile=false");
    let ctx = Ctx {
        actor: &actor,
        target: &target,
    };
    print!("{}", program.explain(&ctx).render());
    ExitCode::SUCCESS
}

fn rnd(stream: u64, counter: u64) -> u64 {
    rng_u64(SEED, stream, counter)
}

/// A decimal literal with two fraction digits, below `max`.
fn literal(stream: u64, counter: u64, max: u64) -> String {
    let r = rnd(stream, counter);
    format!("{}.{:02}", r % max, (r >> 32) % 100)
}

/// Deterministic condition number `i`; ten shapes, random constants.
fn condition(i: usize) -> String {
    let s = i as u64;
    let k = |n: u64, max: u64| literal(s, n, max);
    match i % 10 {
        0 => format!("actor.stability > {}", k(0, 100)),
        1 => format!(
            "actor.stability > {} and target.hostile == false",
            k(0, 100)
        ),
        2 => format!("actor.wealth - target.wealth > {}", k(0, 50)),
        3 => format!(
            "(actor.stability + target.stability) / 2 >= {} and not actor.is_ruler",
            k(0, 100)
        ),
        4 => format!(
            "actor.wealth * 0.1 + actor.age < {} or target.hostile",
            k(0, 120)
        ),
        5 => "actor.is_ruler and actor.stability / (target.stability + 1) > 0.5".to_string(),
        6 => format!(
            "not (actor.age < {} or actor.age > {}) and target.wealth <= {}",
            k(0, 40),
            k(1, 40),
            k(2, 100)
        ),
        7 => format!(
            "actor.stability * 2 - target.stability * 3 + actor.wealth / 10 > {}",
            k(0, 100)
        ),
        8 => format!(
            "(actor.stability > {} and actor.wealth > {}) or (target.hostile and not actor.is_ruler)",
            k(0, 100),
            k(1, 100)
        ),
        _ => format!("-actor.age + 100 > {} and 3 * 4 > 10", k(0, 80)),
    }
}

fn random_actor(schema: &Schema, index: u64) -> Result<Record, String> {
    let index = index + 10_000;
    let mut record = Record::zeroed(schema, Scope::Actor);
    let fx = |n: u64| Fx::from_raw((rnd(index, n) % 1_000_000) as i64);
    {
        record.set_fx(schema, Scope::Actor, "stability", fx(1))?;
        record.set_fx(schema, Scope::Actor, "wealth", fx(2))?;
        record.set_fx(
            schema,
            Scope::Actor,
            "age",
            Fx::from_int(18 + (rnd(index, 3) % 70) as i64),
        )?;
        record.set_bool(schema, Scope::Actor, "is_ruler", rnd(index, 4) & 1 == 1)?;
    }
    Ok(record)
}

fn random_target(schema: &Schema, index: u64) -> Result<Record, String> {
    let index = index + 20_000;
    let mut record = Record::zeroed(schema, Scope::Target);
    {
        record.set_fx(
            schema,
            Scope::Target,
            "stability",
            Fx::from_raw((rnd(index, 11) % 1_000_000) as i64),
        )?;
        record.set_fx(
            schema,
            Scope::Target,
            "wealth",
            Fx::from_raw((rnd(index, 12) % 1_000_000) as i64),
        )?;
        record.set_bool(
            schema,
            Scope::Target,
            "hostile",
            rnd(index, 13).is_multiple_of(3),
        )?;
    }
    Ok(record)
}

fn ms(duration: Duration) -> String {
    let micros = duration.as_micros();
    format!("{}.{:03} ms", micros / 1000, micros % 1000)
}

fn per_eval(duration: Duration, count: usize) -> String {
    let picos = duration.as_nanos() * 1000 / count as u128;
    format!("{}.{:03} ns", picos / 1000, picos % 1000)
}

fn bench() -> ExitCode {
    let schema = Schema::sample();

    let sources: Vec<String> = (0..CONDITIONS).map(condition).collect();
    let started = Instant::now();
    let mut programs = Vec::with_capacity(CONDITIONS);
    for source in &sources {
        match compile(source, &schema) {
            Ok(program) => programs.push(program),
            Err(error) => {
                eprintln!("{}", error.render(source));
                return ExitCode::from(1);
            }
        }
    }
    let compile_time = started.elapsed();
    let nodes: usize = programs.iter().map(Program::node_count).sum();
    let mut union = std::collections::BTreeSet::new();
    for program in &programs {
        union.extend(program.read_set().iter().copied());
    }

    let populations: Result<(Vec<Record>, Vec<Record>), String> = (|| {
        let actors = (0..ACTORS as u64)
            .map(|i| random_actor(&schema, i))
            .collect::<Result<Vec<_>, _>>()?;
        let targets = (0..ACTORS as u64)
            .map(|i| random_target(&schema, i))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((actors, targets))
    })();
    let (actors, targets) = match populations {
        Ok(populations) => populations,
        Err(message) => {
            eprintln!("internal error: {message}");
            return ExitCode::from(1);
        }
    };
    let pairs: Vec<(usize, usize)> = (0..ACTORS).map(|a| (a, (a * 7 + 1) % ACTORS)).collect();
    let evaluations = CONDITIONS * ACTORS;

    // One "day": every condition against every actor.
    let day = |programs: &[Program]| -> usize {
        let mut trues = 0;
        for program in programs {
            for &(a, t) in &pairs {
                let ctx = Ctx {
                    actor: &actors[a],
                    target: &targets[t],
                };
                if black_box(program).eval_bool(black_box(&ctx)) {
                    trues += 1;
                }
            }
        }
        trues
    };

    let mut times = Vec::with_capacity(PASSES);
    let mut trues = 0;
    for pass in 0..PASSES {
        let started = Instant::now();
        let count = day(&programs);
        times.push(started.elapsed());
        if pass == 0 {
            trues = count;
        } else if count != trues {
            eprintln!("non-deterministic result: {count} != {trues}");
            return ExitCode::from(1);
        }
    }
    let first = times[0];
    times.sort();
    let median = times[PASSES / 2];
    let fastest = times[0];

    let mut results = Vec::with_capacity(evaluations);
    for program in &programs {
        for &(a, t) in &pairs {
            let ctx = Ctx {
                actor: &actors[a],
                target: &targets[t],
            };
            results.push(u8::from(program.eval_bool(&ctx)));
        }
    }

    let started = Instant::now();
    for program in &programs {
        for &(a, t) in &pairs {
            let ctx = Ctx {
                actor: &actors[a],
                target: &targets[t],
            };
            black_box(black_box(program).explain(&ctx));
        }
    }
    let explain_time = started.elapsed();

    println!("P4 rule compiler benchmark (release, single thread)");
    println!(
        "compile : {CONDITIONS} conditions in {} ({} per condition), {} IR nodes total, union read set {} fields",
        ms(compile_time),
        per_eval(compile_time, CONDITIONS),
        nodes,
        union.len()
    );
    println!(
        "evaluate: {evaluations} evaluations ({CONDITIONS} conditions x {ACTORS} actors, one day), {PASSES} passes"
    );
    println!(
        "  median pass : total {}, per evaluation {}",
        ms(median),
        per_eval(median, evaluations)
    );
    println!(
        "  fastest pass: total {}, per evaluation {}",
        ms(fastest),
        per_eval(fastest, evaluations)
    );
    println!(
        "  first pass  : total {}, per evaluation {}",
        ms(first),
        per_eval(first, evaluations)
    );
    println!(
        "explain : {evaluations} explained evaluations in {}, per evaluation {}",
        ms(explain_time),
        per_eval(explain_time, evaluations)
    );
    println!(
        "result  : {trues} of {evaluations} true, result hash {:016x}",
        hash_bytes(&results)
    );
    ExitCode::SUCCESS
}
