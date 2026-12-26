//! Offline map baker: turns the map source contract (ID raster, definitions, overrides) into the baked map artifact (tool crate, ADR-020).
//!
//! The baker is a tool, so it is free to use floats and wall-clock time; it does not need either. The
//! values that reach the simulation (graph distances, border lengths) are integers and ship inside the
//! artifact, which is distributed rather than regenerated on every machine. Baking is deterministic:
//! equal sources give bit-equal artifacts.
//!
//! - [`source`]: the source contract and its readers.
//! - [`mod@bake`]: the pipeline ([`bake()`], [`bake_dir`]).
//! - [`borders`]: border polyline extraction.
//! - [`geography`]: the region tree, terrain, typed edges, features and georeference block.
//! - [`validate`]: source and topology checks.
//! - [`synth`]: synthetic sources of any province count, from a seed.
//! - [`report`]: diagnostics and statistics.

pub mod bake;
pub mod borders;
pub mod geography;
pub mod report;
pub mod source;
pub mod synth;
pub mod validate;

pub use bake::{BakeError, BakeOutput, bake, bake_dir, source_hash};
pub use report::{BakeReport, BakeStats, DiagCode, Diagnostic, Severity};
pub use source::{MapSource, SourceError};
pub use synth::{MAX_PROVINCES, MIN_PROVINCES, SynthError, synth_source};
