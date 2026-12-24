//! A small game for the devtools tests: one table, one command that can be refused, an event that
//! records itself in the history ring, and a session around it.

#![allow(dead_code, missing_docs)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use parva_app::HostHandle;
use parva_host::{HostConfig, Speed};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Command, DayCalendar, DecodeError, Denial,
    DenialValue, EventHandler, EventHistoryTable, EventKind, Issuer, Sim, SimBuilder, Snapshot,
    SystemError, Table, World, record_event,
};

#[derive(Table)]
#[table(name = "counter", id = CounterId, kind = Dynamic)]
pub struct Counter {
    pub value: u32,
}

/// Adds `by` to a counter. Refused when `by` is zero (with a reason that has a parameter and a
/// cause) and when the counter does not exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bump {
    pub row: u32,
    pub by: u32,
}

impl Command for Bump {
    const KIND: &'static str = "test.bump";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.row);
        out.write_u32(self.by);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Bump {
            row: input.read_u32()?,
            by: input.read_u32()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        if self.by == 0 {
            return Err(Denial::new("bump.nothing")
                .with_param("by", DenialValue::Int(0))
                .with_cause(Denial::new("bump.zero_is_no_change")));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let counters = ctx
            .table_mut::<CounterTable>()
            .map_err(|error| Denial::new(error.to_string()))?;
        let id = CounterId::new(self.row, 0);
        let now = counters
            .get_value(id)
            .ok_or_else(|| Denial::new("bump.no_counter"))?;
        counters.set_value(id, now + self.by);
        Ok(())
    }
}

pub const PULSE: EventKind = EventKind(5);
pub const PULSE_DEF: u32 = 4;
/// The tick at which [`sim_failing`] breaks.
pub const FAILS_AT: u64 = 5;
const BREAK: EventKind = EventKind(6);

/// A tick that panics: the host halts.
fn break_down(_ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    panic!("the tick broke");
}

/// Records itself in the history ring and schedules the next pulse a week on.
fn pulse(ctx: &mut ApplyCtx<'_>, _payload: &[u8]) -> Result<(), SystemError> {
    let tick = ctx.tick();
    record_event(ctx, PULSE_DEF, 1, None)?;
    ctx.schedule_event(tick + 7, 0, PULSE, Vec::new())?;
    Ok(())
}

pub fn world() -> World {
    world_of([10, 20])
}

fn world_of(values: impl IntoIterator<Item = u32>) -> World {
    let mut counters = CounterTable::new();
    for value in values {
        counters.insert(Counter { value }).expect("a row");
    }
    let mut world = World::new();
    world.insert(counters).expect("the table");
    world.insert(EventHistoryTable::new()).expect("the history");
    world.schedule_event(3, 0, PULSE, Vec::new());
    world
}

pub fn sim() -> Sim {
    build(world())
}

/// The same game with a tick that panics at [`FAILS_AT`].
pub fn sim_failing() -> Sim {
    let mut world = world();
    world.schedule_event(FAILS_AT, 0, BREAK, Vec::new());
    build(world)
}

/// The same game over `rows` counters.
pub fn sim_with_rows(rows: u32) -> Sim {
    build(world_of(0..rows))
}

fn build(world: World) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(7);
    builder
        .register_command::<Bump>()
        .expect("a command")
        .add_event_handler(EventHandler::new(
            PULSE,
            "pulse",
            Access::new().write::<EventHistoryTable>(),
            pulse,
        ))
        .expect("a handler")
        .add_event_handler(EventHandler::new(BREAK, "break", Access::new(), break_down))
        .expect("a handler");
    builder.build(world).expect("a simulation")
}

pub fn paused() -> HostConfig {
    HostConfig {
        speed: Speed::Paused,
        ..HostConfig::default()
    }
}

/// A paused session around `sim`.
pub fn host(sim: Sim) -> HostHandle {
    HostHandle::spawn(sim, paused()).expect("a session")
}

/// Waits until `done` holds.
pub fn wait_for(mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the condition never held"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The simulation thread of `host`, held busy until this is released or dropped: what a slow tick
/// or a long seek looks like to the client.
pub struct Busy(std::sync::mpsc::Sender<()>);

impl Busy {
    /// Occupies the thread and returns once it is occupied.
    pub fn hold(host: &HostHandle) -> Busy {
        let (entered, started) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        drop(
            host.inspect_later(move |_| {
                let _ = entered.send(());
                let _ = released.recv_timeout(Duration::from_secs(20));
            })
            .expect("a session"),
        );
        started
            .recv_timeout(Duration::from_secs(30))
            .expect("the thread got to it");
        Busy(release)
    }

    pub fn release(self) {
        let _ = self.0.send(());
    }
}

/// Runs `ticks` more ticks and waits for them.
pub fn run_ticks(host: &HostHandle, ticks: u64) {
    let target = host.latest().tick + ticks;
    host.step(ticks).expect("a step");
    let started = Instant::now();
    while host.latest().tick < target {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the ticks never ran"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

pub fn env_is_one(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == "1")
}

/// The font the tests draw text with, if the machine has one.
pub fn font() -> Option<Vec<u8>> {
    [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ]
    .iter()
    .find_map(|path| std::fs::read(path).ok())
}

/// An egui context with the test font, or `None` (the caller skips) when there is no font.
pub fn egui_context() -> Option<egui::Context> {
    let Some(font) = font() else {
        assert!(
            !env_is_one("PARVA_REQUIRE_FONTS"),
            "PARVA_REQUIRE_FONTS=1 but no font was found"
        );
        eprintln!("SKIP: no system font");
        return None;
    };
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "test".to_owned(),
        Arc::new(egui::FontData::from_owned(font)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("test".to_owned());
    }
    ctx.set_fonts(fonts);
    Some(ctx)
}

/// One frame of egui over `ui`; what egui produced.
pub fn frame(
    ctx: &egui::Context,
    time: f64,
    mut ui: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 600.0),
        )),
        time: Some(time),
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(raw, |root| ui(root));
    // egui panics when a texture delta is dropped unapplied; nothing here draws, so it is spent.
    output.textures_delta.clear();
    output
}
