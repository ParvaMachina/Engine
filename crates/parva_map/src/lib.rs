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
//! - [`geography`]: the baked geography block of format version 2 ([`Geography`]), made of
//!   [`region`] (the region tree), [`terrain`] (terrain types and attributes), [`feature`]
//!   (typed edges and features) and [`projection`] (the integer georeference).

#![deny(clippy::float_arithmetic)]

pub mod border;
pub mod coord;
pub mod feature;
pub mod format;
pub mod geography;
pub mod graph;
pub mod path;
pub mod projection;
pub mod raster;
pub mod region;
pub mod terrain;

pub use border::{BorderError, BorderPolyline, Borders};
pub use coord::{MAX_PIXELS, MapPos, MapSize};
pub use feature::{
    EdgeKind, EdgeKindId, EdgeKindLink, Feature, FeatureId, FeatureKind, FeatureMember,
};
pub use format::{BakedMap, FORMAT_VERSION, FormatError, MAGIC, OLDEST_READABLE_VERSION};
pub use geography::{Geography, GeographyData, GeographyError};
pub use graph::{
    Edge, EdgeFlags, GraphError, Link, MapGraph, Province, ProvinceId, ProvinceKind, Traversal,
};
pub use path::{Mobility, Path, shortest_path, travel_time};
pub use projection::{Georef, GeorefError};
pub use raster::{IdRaster, RasterError};
pub use region::{Region, RegionError, RegionId, check_regions};
pub use terrain::{Terrain, TerrainId};
