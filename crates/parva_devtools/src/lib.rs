//! Developer tools: an egui window with a table inspector, event, command, write and rule
//! inspectors, a timeline, a debug console, a localisation report and a system profile (layer 4).
//!
//! egui is a tool here, never the game's UI (ADR-014). The crate is an [`Overlay`](parva_app::Overlay)
//! of the client loop, so it lives in its own failure domain: if it panics or fails while preparing
//! its frame or panics while drawing, the loop switches it off and the game goes on. Inside the
//! window each tab is a [`Panel`] and a failure domain of its own: a panel that panics is closed
//! and the rest of the window stays.
//!
//! **The tools read; they do not write the world.** Everything a developer changes goes through a
//! command (ADR-011), on the same queue and under the same validation as the player's:
//!
//! - [`Inspector`] lists every table of the simulation through reflection ([`decode_table`]); a
//!   cell edit is a proposal that the game's [`EditHandler`] turns into a command. A history ring
//!   column is read as a series ([`format_series`]), not as a number.
//! - [`console`]: a line of text becomes a command through the verbs a game registers
//!   ([`ConsoleHandler`]); the command shows up in the command log at its tick boundary.
//! - [`events`]: the event history, the pending choices and the event queue, decoded from the
//!   published snapshot, with the names the game gives its content ([`NameSource`]).
//! - [`commands`]: the command log and the reasons behind refusals; [`writes`]: who wrote each cell
//!   of a table last. Both read a [`SimCapture`], a copy of the logs only the simulation holds
//!   (a read-only look at the running host, [`capture_sim`]; the session does not restart).
//! - [`rules`]: the game's rules and the explanation of one for one row ([`RuleSource`]).
//! - [`timeline`]: the keyframes of the host's timeline and the seek ([`TimelineControl`]).
//! - [`strings`]: the messages the localisation could not find or format ([`StringsSource`]).
//! - [`profile`] shows the host's per-system timings and the client's recent frame times.
//! - [`knowledge`]: what an observer knows of the observed columns next to what is, with the age
//!   and the source of every value ([`KnowledgeSource`]); it can ask for the map to be painted
//!   from that knowledge.
//! - [`ai`]: the goals, the memory, the recorded decisions and the refused orders of one actor,
//!   and the score trees of a decision replayed beside the game ([`AiSource`]).
//! - [`numbers`] turns a table column into one number per row, the feed of the map's debug mode.
//! - [`EguiRenderer`] draws egui's meshes through `parva_gfx`: `egui-wgpu` is not used because it
//!   builds on another wgpu major version than the engine.
//!
//! The crate links neither `parva_rules`, `parva_content`, `parva_l10n` nor `parva_ai`: what comes
//! from them (rules, names, missing strings, knowledge, goals and score trees) is handed over by
//! the game as plain data.

pub mod ai;
pub mod capture;
pub mod commands;
pub mod console;
mod egui_render;
pub mod events;
mod inspector;
pub mod knowledge;
pub mod names;
pub mod numbers;
pub mod panel;
pub mod profile;
pub mod rules;
pub mod strings;
pub mod timeline;
pub mod writes;

pub use ai::{
    ActorState, AiPanel, AiSource, CandidateView, GoalRow, MemoryRow, PendingReplay, ReplayReply,
    Replayed, TurnView, replay_channel,
};
pub use capture::{
    AiCapture, AiRequest, AiRow, CacheCheck, CaptureRequest, CellWriter, CommandRow, OrderOutcome,
    SimCapture, SystemNames, WriterRow, capture_ai, capture_sim,
};
pub use console::{Console, ConsoleCx, ConsoleHandler, ConsoleLine, ConsoleVerb, NoVerbs};
pub use egui_render::EguiRenderer;
pub use events::{EventLimits, EventsReport, read_events};
pub use inspector::{
    CellEdit, DecodedColumn, DecodedTable, DevtoolsError, EditHandler, Inspector, InspectorConfig,
    InspectorStats, ReadOnly, TableSource, decode_table, format_cell, format_series, format_value,
    series_floats,
};
pub use knowledge::{
    ActorEntry, KnowledgePanel, KnowledgeRow, KnowledgeSource, MapLayer, MapRequest,
};
pub use names::{NameSource, NoNames};
pub use numbers::{NumbersError, column_numbers, number_of};
pub use panel::{Action, CellRef, Panel, PanelCx, PanelSlot, Shared, guarded};
pub use rules::{ExplainTree, RuleEntry, RuleSource};
pub use strings::{StringsReport, StringsSource};
pub use timeline::{
    HostTimeline, RestartCause, SeekPlan, TimelineControl, TimelineInfo, plan_seek,
};
