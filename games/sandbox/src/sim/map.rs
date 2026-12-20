//! The baked map as the simulation uses it: decoded once, read-only, and the
//! deterministic route lookups the armies need.
//!
//! The map is a constant of the game, like the code: it is compiled in, never
//! changes while the process runs, and its fingerprint is written into every save
//! and replay. The decoded graph is a plain read-only value, shared by anything
//! that wants to look at the map (the interface, the setup of a new world). The
//! route lookups are a [resource](MapRoutes) the systems declare: their memo
//! belongs to one simulation, not to the process.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use parva_det::{Fx, StableHasher};
use parva_map::{BakedMap, FormatError, MapGraph, Mobility, shortest_path};
use parva_sim::Resource;

/// The committed baked map (`games/sandbox/map/baked/sandbox.pmap`).
const MAP_BYTES: &[u8] = include_bytes!("../../map/baked/sandbox.pmap");

static MAP: OnceLock<Result<BakedMap, FormatError>> = OnceLock::new();

/// The map could not be decoded: the committed artifact is damaged.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the baked sandbox map is unreadable: {0}")]
pub struct MapError(String);

/// The baked map, decoded on first use.
///
/// # Errors
///
/// Fails if the compiled-in artifact does not decode.
pub fn baked_map() -> Result<&'static BakedMap, MapError> {
    MAP.get_or_init(|| BakedMap::decode(MAP_BYTES))
        .as_ref()
        .map_err(|error| MapError(error.to_string()))
}

/// The map's province graph.
///
/// # Errors
///
/// As [`baked_map`].
pub fn graph() -> Result<&'static MapGraph, MapError> {
    baked_map().map(BakedMap::graph)
}

/// Fingerprint of the baked map: four independent XXH64 lanes over the artifact
/// bytes. A compatibility identity, not a security primitive.
pub fn map_fingerprint() -> [u8; 32] {
    let mut out = [0u8; 32];
    for lane in 0..4usize {
        let mut hasher = StableHasher::with_seed(0x5afe_0000 + lane as u64);
        hasher.write(MAP_BYTES);
        out[lane * 8..(lane + 1) * 8].copy_from_slice(&hasher.finish().to_le_bytes());
    }
    out
}

/// Map pixels a marching army covers in a day.
pub const MARCH_SPEED: Fx = Fx::from_int(8);

/// One step of a route: the next province and the days the step takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hop {
    /// Row index of the province the step ends in.
    pub next: u32,
    /// Whole days the step takes (at least one).
    pub days: u32,
}

type HopKey = (u32, u32);

/// The route lookups of the map, as a resource of the simulation.
///
/// The first step of a route is a pure function of the constant map, so the
/// answers are remembered: a memo can change how long an answer takes, never the
/// answer. It is the one interior state a resource may have (see
/// [`parva_sim::resource`]) and it is never part of the world state.
#[derive(Debug, Default)]
pub struct MapRoutes {
    hops: Mutex<BTreeMap<HopKey, Option<Hop>>>,
}

impl Resource for MapRoutes {
    const NAME: &'static str = "sandbox.map";

    fn fingerprint(&self) -> [u8; 32] {
        map_fingerprint()
    }
}

impl MapRoutes {
    /// Route lookups with nothing remembered yet.
    pub fn new() -> MapRoutes {
        MapRoutes::default()
    }

    /// The first step of the shortest land route from province row `from` to row `to`.
    ///
    /// `None` when no land route exists, or either end is not a land province.
    pub fn next_hop(&self, from: u32, to: u32) -> Option<Hop> {
        if from == to {
            return None;
        }
        let mut memo = self.hops.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = memo.get(&(from, to)) {
            return *known;
        }
        let computed = compute_hop(from, to);
        memo.insert((from, to), computed);
        computed
    }
}

fn compute_hop(from: u32, to: u32) -> Option<Hop> {
    let graph = graph().ok()?;
    let provinces = graph.provinces();
    let source = provinces.get(usize::try_from(from).ok()?)?.id;
    let target = provinces.get(usize::try_from(to).ok()?)?.id;
    let path = shortest_path(graph, source, target, Mobility::Land)?;
    let next = *path.provinces.get(1)?;
    let edge = graph.edge(source, next)?;
    let next_row = u32::try_from(graph.index_of(next)?).ok()?;
    Some(Hop {
        next: next_row,
        days: days_for(edge.distance),
    })
}

/// Whole days a march of `distance` pixels takes, rounded up, at least one.
pub fn days_for(distance: Fx) -> u32 {
    let speed = MARCH_SPEED.raw();
    let days = distance.raw().saturating_add(speed - 1) / speed;
    u32::try_from(days.max(1)).unwrap_or(u32::MAX)
}

/// Squared distance between the label anchors of two province rows, in pixels
/// squared: a cheap way to order candidates by closeness.
pub fn center_distance_squared(graph: &MapGraph, a: u32, b: u32) -> Option<i64> {
    let provinces = graph.provinces();
    let a = provinces.get(usize::try_from(a).ok()?)?;
    let b = provinces.get(usize::try_from(b).ok()?)?;
    let dx = i64::from(a.center[0]) - i64::from(b.center[0]);
    let dy = i64::from(a.center[1]) - i64::from(b.center[1]);
    Some(dx * dx + dy * dy)
}
