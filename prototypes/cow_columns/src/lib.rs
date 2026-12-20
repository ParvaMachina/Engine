//! Prototype P1: chunked copy-on-write columns vs plain `Vec` vs double buffer.
//!
//! Throwaway code: nothing here moves into `crates/` (the M1 plan does that).

pub mod columns;
pub mod world;

pub use columns::{Column, CowColumn, CowSnapshot, DoubleBufferColumn, RowSel, VecColumn};
pub use world::{Workload, World, WorldSnapshot, WorldSpec};
