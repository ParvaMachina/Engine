//! Developer tools: egui-based inspector, explain viewer, timeline and system profile (layer 4).
//!
//! egui is a tool here, never the game's UI (ADR-014). The crate is an [`Overlay`](parva_app::Overlay)
//! of the client loop, so it lives in its own failure domain: if it panics or fails while preparing its frame or panics while drawing,
//! the loop switches it off and the game goes on.
//!
//! - [`Inspector`] lists every table of the simulation through reflection ([`decode_table`]); a
//!   cell edit is a proposal that the game's [`EditHandler`] turns into a command (ADR-011), so the
//!   inspector never writes the world.
//! - [`profile`] shows the host's per-system timings and the client's recent frame times.
//! - [`EguiRenderer`] draws egui's meshes through `parva_gfx`: `egui-wgpu` is not used because it
//!   builds on another wgpu major version than the engine.
//!
//! Not here yet (M2): the timeline and the explain viewer.

mod egui_render;
mod inspector;
pub mod profile;

pub use egui_render::EguiRenderer;
pub use inspector::{
    CellEdit, DecodedColumn, DecodedTable, DevtoolsError, EditHandler, Inspector, InspectorConfig,
    InspectorStats, ReadOnly, TableSource, decode_table, format_cell,
};
