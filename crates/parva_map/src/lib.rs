//! Baked map reader, province graph, pathfinding, map analysis, label axes, wrap-aware coordinates
//! and the CPU picking raster (layer 1).
//!
//! The crate reads the artifact produced by `parva_mapbake` (ADR-020) and never sees a float: distances
//! are [`parva_det::Fx`] and every route is decided with integer arithmetic. The crate root enforces the
//! determinism rules of ADR-010.
//!
//! - [`mod@format`]: the artifact container and its reader/writer ([`BakedMap`]).
//! - [`graph`]: provinces and the CSR province graph ([`MapGraph`]).
//! - [`path`]: deterministic shortest paths and travel time: plain distance paths and weighted
//!   paths ([`find_path`]) with their shortest-path trees ([`PathTree`]).
//! - [`nav`]: the data a weighted path reads: [`NavMap`], [`NavProfile`] (cost per mover class),
//!   [`Passability`] (movement restrictions) and [`NavOverrides`] (what the game state closes).
//! - [`path_cache`]: the deterministic [`PathCache`] of shortest-path trees, bounded in bytes,
//!   and the searches it hands out to run outside a lock ([`solve`]).
//! - [`analysis`]: questions about many provinces at once: [`distance_field`] from several
//!   sources, connected [`components`], [`within_hops`] and [`within_box`].
//! - [`travel`]: the cost between every two regions of a map ([`TravelMatrix`]).
//! - [`mod@flow`]: capacitated shipments over any directed network ([`allocate`]).
//! - [`axis`]: the lines labels are written along, one per connected piece of a set of
//!   provinces ([`region_axes`]).
//! - [`coord`]: wrap-aware map coordinates ([`MapSize`], [`MapPos`]).
//! - [`raster`]: the province id raster and CPU picking ([`IdRaster`]).
//! - [`border`]: baked border polylines for rendering.
//! - [`geography`]: the baked geography block of format version 2 ([`Geography`]), made of
//!   [`region`] (the region tree), [`terrain`] (terrain types and attributes), [`feature`]
//!   (typed edges and features) and [`projection`] (the integer georeference).

#![deny(clippy::float_arithmetic)]

pub mod analysis;
pub mod axis;
pub mod border;
pub mod coord;
pub mod feature;
pub mod flow;
pub mod format;
pub mod geography;
pub mod graph;
pub mod nav;
pub mod path;
pub mod path_cache;
pub mod projection;
pub mod raster;
pub mod region;
pub mod terrain;
pub mod travel;

pub use analysis::{
    AnalysisError, Components, DistanceField, PixelBox, components, distance_field, within_box,
    within_hops,
};
pub use axis::{AxisPoint, RegionAxis, region_axes};
pub use border::{BorderError, BorderPolyline, Borders};
pub use coord::{MAX_PIXELS, MapPos, MapSize};
pub use feature::{
    EdgeKind, EdgeKindId, EdgeKindLink, Feature, FeatureId, FeatureKind, FeatureMember,
};
pub use flow::{
    FlowBudget, FlowEdge, FlowError, FlowNetwork, FlowPlan, FlowRoute, Shipment, allocate,
};
pub use format::{BakedMap, FORMAT_VERSION, FormatError, MAGIC, OLDEST_READABLE_VERSION};
pub use geography::{Geography, GeographyData, GeographyError};
pub use graph::{
    Edge, EdgeFlags, GraphError, Link, MapGraph, Province, ProvinceId, ProvinceKind, Traversal,
};
pub use nav::{
    MAX_PERMILLE, NavMap, NavOverrides, NavProfile, NavProfileBuilder, PERMILLE_ONE, Passability,
    TRAVERSALS,
};
pub use path::{
    Mobility, NavQuery, Path, PathScratch, PathTree, WeightedPath, find_path, shortest_path,
    shortest_path_tree, travel_time,
};
pub use path_cache::{
    COST_TABLES, CacheStats, DEFAULT_BUDGET, Lookup, PathCache, RouteAnswer, RouteJob, solve,
};
pub use projection::{Georef, GeorefError};
pub use raster::{IdRaster, RasterError};
pub use region::{Region, RegionError, RegionId, check_regions};
pub use terrain::{Terrain, TerrainId};
pub use travel::{MAX_TRAVEL_COST, MAX_TRAVEL_ROWS, TravelError, TravelMatrix, TravelOptions};
