//! Baked map reader, province graph, pathfinding, wrap-aware coordinates and the CPU picking raster (layer 1).
//!
//! The crate reads the artifact produced by `parva_mapbake` (ADR-020) and never sees a float: distances
//! are [`parva_det::Fx`] and every route is decided with integer arithmetic. The crate root enforces the
//! determinism rules of ADR-010.
//!
//! - [`format`]: the artifact container and its reader/writer ([`BakedMap`]).
//! - [`graph`]: provinces and the CSR province graph ([`MapGraph`]).
//! - [`path`]: deterministic shortest paths and travel time.
//! - [`coord`]: wrap-aware map coordinates ([`MapSize`], [`MapPos`]).
//! - [`raster`]: the province id raster and CPU picking ([`IdRaster`]).
//! - [`border`]: baked border polylines for rendering.

#![deny(clippy::float_arithmetic)]

pub mod border;
pub mod coord;
pub mod format;
pub mod graph;
pub mod path;
pub mod raster;

pub use border::{BorderError, BorderPolyline, Borders};
pub use coord::{MAX_PIXELS, MapPos, MapSize};
pub use format::{BakedMap, FORMAT_VERSION, FormatError, MAGIC};
pub use graph::{Edge, EdgeFlags, GraphError, Link, MapGraph, Province, ProvinceId, ProvinceKind};
pub use path::{Mobility, Path, shortest_path, travel_time};
pub use raster::{IdRaster, RasterError};
