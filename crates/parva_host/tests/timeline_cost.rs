//! What keyframes cost, measured: the numbers behind the default interval and
//! budget of the timeline. Not part of the gate; run it on purpose:
//!
//! ```text
//! cargo test --release -p parva_host --test timeline_cost -- --ignored --nocapture
//! ```
//!
//! Times are whole microseconds and sizes are fixed-point text: this repository has no
//! floating point, even in a measurement.
//!
//! The world is a province-like table of a given size. Each tick one decide
//! system touches about one row in a hundred, scattered (the worst case for
//! chunk sharing: nearly every chunk is rewritten each tick), and every 30th tick
//! an exclusive system rewrites one column of every row (a monthly sweep).

#![allow(missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use parva_host::{Host, HostConfig, Stopwatch, TimelineConfig};
use parva_sim::{
    Access, ApplyCtx, ChunkIdentities, DayCalendar, DecideCtx, Effect, EffectSink, Fx, Schedule,
    Sim, SimBuilder, SystemError, SystemSpec, Table, World,
};

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    pub owner: u32,
    pub kind: u8,
    pub development: Fx,
    pub population: Fx,
    pub besieger: u32,
    pub siege_days: u32,
}

struct Touch {
    slot: u32,
}

impl Effect for Touch {
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let provinces = ctx.table_mut::<ProvinceTable>()?;
        let id = ProvinceId::new(self.slot, 0);
        if let Some(days) = provinces.get_siege_days(id) {
            provinces.set_siege_days(id, days.wrapping_add(1));
        }
        Ok(())
    }
}

fn scatter(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let rows = ctx.table::<ProvinceTable>()?.ids().count() as u64;
    let tick = ctx.tick();
    for step in 0..(rows / 100).max(1) {
        let slot = (step.wrapping_mul(2_654_435_761) ^ tick.wrapping_mul(40_503)) % rows;
        out.emit(slot, Touch { slot: slot as u32 });
    }
    Ok(())
}

fn sweep(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let provinces = ctx.table_mut::<ProvinceTable>()?;
    let ids: Vec<ProvinceId> = provinces.ids().collect();
    for id in ids {
        let population = provinces.get_population(id).unwrap_or(Fx::ZERO);
        provinces.set_population(id, population + Fx::ONE);
    }
    Ok(())
}

fn world(rows: u32) -> World {
    let mut provinces = ProvinceTable::new();
    for n in 0..rows {
        provinces
            .insert(Province {
                owner: n % 64,
                kind: 0,
                development: Fx::from_int(i64::from(n % 10)),
                population: Fx::from_int(i64::from(n % 1000)),
                besieger: 0,
                siege_days: 0,
            })
            .unwrap();
    }
    let mut world = World::new();
    world.insert(provinces).unwrap();
    world
}

fn sim(rows: u32) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(1);
    builder
        .add_system(SystemSpec::decide(
            "scatter",
            Schedule::daily(),
            Access::new().write::<ProvinceTable>(),
            scatter,
        ))
        .unwrap()
        .add_system(SystemSpec::exclusive(
            "sweep",
            Schedule::every(30),
            Access::new().write::<ProvinceTable>(),
            sweep,
        ))
        .unwrap();
    builder.build(world(rows)).unwrap()
}

const TICKS: u64 = 365;
const SEEK_BACK: u64 = 200;

/// Microseconds, whole.
fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// `value / unit` with two decimals, as text (no floating point in this repository).
fn fixed(value: u64, unit: u64) -> String {
    let hundredths = value.saturating_mul(100) / unit.max(1);
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

const MIB: u64 = 1024 * 1024;

#[test]
#[ignore = "a measurement, run on purpose"]
fn what_a_keyframe_costs() {
    println!(
        "rows | interval | live MiB | keyframes | held MiB | KiB/keyframe | tick us (plain) | tick us (timeline) | seek -{SEEK_BACK} us"
    );
    for rows in [1_000u32, 20_000, 100_000] {
        let live = ChunkIdentities::of(sim(rows).world()).bytes();
        let mut plain = sim(rows);
        let timer = Stopwatch::start();
        plain.run(TICKS).unwrap();
        let plain_us = micros(timer.elapsed()) / TICKS;

        for interval in [10u64, 30, 100] {
            let mut host = Host::new(
                sim(rows),
                HostConfig {
                    time_systems: false,
                    max_ticks_per_frame: 1024,
                    frame_budget: Duration::from_secs(3600),
                    ..HostConfig::default()
                },
            )
            .unwrap();
            host.enable_timeline(TimelineConfig {
                interval,
                budget_bytes: u64::MAX,
                recent_window: 365,
            })
            .unwrap();
            let timer = Stopwatch::start();
            host.step(TICKS);
            while host.has_work() {
                host.frame(Duration::ZERO);
            }
            let timeline_us = micros(timer.elapsed()) / TICKS;
            let stats = host.timeline().unwrap().stats();
            let seek = host.seek(TICKS - SEEK_BACK).unwrap();
            println!(
                "{rows:>6} | {interval:>8} | {:>8} | {:>9} | {:>8} | {:>12} | {plain_us:>15} | {timeline_us:>18} | {:>10}",
                fixed(live, MIB),
                stats.keyframes,
                fixed(stats.held_bytes, MIB),
                stats.held_bytes / 1024 / stats.keyframes.max(1) as u64,
                micros(seek.elapsed),
            );
        }
    }
}

type Prepare = dyn Fn(&mut Sim);

#[test]
#[ignore = "a measurement, run on purpose"]
fn what_the_other_tools_cost() {
    println!("rows | tool | tick us | x plain");
    for rows in [1_000u32, 20_000, 100_000] {
        let measure = |prepare: &Prepare| {
            let mut sim = sim(rows);
            prepare(&mut sim);
            let timer = Stopwatch::start();
            sim.run(TICKS).unwrap();
            micros(timer.elapsed()) / TICKS
        };
        let plain = measure(&|_| {});
        let tools: [(&str, &Prepare); 4] = [
            ("attribution", &|sim| sim.set_attribution(true)),
            ("causality", &|sim| sim.set_causality(Some(65_536))),
            ("shuffle", &|sim| {
                sim.set_shuffle(Some(parva_sim::Shuffle::systems(1)));
            }),
            ("verify every tick", &|sim| sim.set_cache_verification(1)),
        ];
        println!("{rows:>6} | plain | {plain} | 1.00");
        for (name, prepare) in tools {
            let took = measure(prepare);
            println!("{rows:>6} | {name} | {took} | {}", fixed(took, plain));
        }
    }
}
