//! Navigation data: what a mover pays, what it may cross and what the game has closed.
//!
//! Weighted pathfinding ([`find_path`](crate::path::find_path)) reads four plain-data inputs
//! and never calls back into the game, so a result is a pure function of them (ADR-010) and
//! can be cached ([`PathCache`](crate::path_cache::PathCache)).
//!
//! - [`NavMap`]: the baked map seen by the pathfinder, with the terrain of every province and
//!   the kind of every link resolved to dense arrays. Build it once per loaded map.
//! - [`NavProfile`]: one *mover class*. A table of integer per-mille factors (terrain of the
//!   province being entered, kind of the link crossed, kind of transition) and flat
//!   per-province entry costs. The game computes the numbers once, by whatever formula it
//!   likes, and may seed the tables from the integer attributes of the map
//!   ([`NavProfileBuilder::terrains_from_attr`]).
//! - [`Passability`]: the movement restriction of a mover class: which province kinds and
//!   transitions it may use and which terrains and link kinds it may not enter.
//! - [`NavOverrides`]: what the *current game state* closes or reprices (a siege, a war, a
//!   toll). The game rebuilds it when the state changes; it is derived data and never saved.
//!
//! # Cost of a step
//!
//! Stepping from `u` to `v` along a link costs
//!
//! ```text
//! scale(scale(scale(distance, traversal), terrain(v)), edge kind) + entry(v)
//! ```
//!
//! where `distance` is the raw [`Fx`](parva_det::Fx) of the link, `scale(x, f)` is
//! `x * f / 1000` in 128-bit integers truncated towards zero, and every factor defaults to
//! 1000 (one). An override cost replaces the whole scaled term. A step always costs at
//! least 1, so costs strictly grow along a route and the deterministic tie-break of the
//! pathfinder is sound. With [`NavProfile::neutral`] a route costs exactly its raw distance.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::{CanonWriter, StableHasher};

use crate::feature::EdgeKindId;
use crate::format::BakedMap;
use crate::geography::Geography;
use crate::graph::{MapGraph, ProvinceId, ProvinceKind, Traversal};
use crate::terrain::TerrainId;

/// A per-mille factor of one: the cost is unchanged.
pub const PERMILLE_ONE: u64 = 1000;

/// Largest per-mille factor a profile accepts (a thousand times the base cost); larger
/// values are clamped so a step cost can never overflow its 128-bit intermediate.
pub const MAX_PERMILLE: u64 = 1_000_000;

/// The four transitions, in the order their factors are stored.
pub const TRAVERSALS: [Traversal; 4] = [
    Traversal::Land,
    Traversal::Sea,
    Traversal::Embark,
    Traversal::Disembark,
];

pub(crate) const fn traversal_index(traversal: Traversal) -> usize {
    match traversal {
        Traversal::Land => 0,
        Traversal::Sea => 1,
        Traversal::Embark => 2,
        Traversal::Disembark => 3,
    }
}

const fn kind_tag(kind: ProvinceKind) -> u8 {
    match kind {
        ProvinceKind::Land => 0,
        ProvinceKind::Water => 1,
        ProvinceKind::Impassable => 2,
    }
}

fn digest(fill: impl FnOnce(&mut CanonWriter<StableHasher>)) -> u64 {
    let mut writer = CanonWriter::new(StableHasher::new());
    fill(&mut writer);
    writer.into_inner().finish()
}

fn factor_of<K: Ord>(table: &[(K, u64)], key: K) -> u64 {
    table
        .binary_search_by(|(known, _)| known.cmp(&key))
        .map_or(PERMILLE_ONE, |position| table[position].1)
}

// ---------------------------------------------------------------------------------------------
// NavMap
// ---------------------------------------------------------------------------------------------

/// The map as the pathfinder sees it. See the [module docs](self).
///
/// It borrows the graph and copies what it needs from the geography (the terrain of each
/// province and the kind of each link), so lookups in the search are array reads. A
/// [`PathCache`](crate::path_cache::PathCache) is keyed by [`NavMap::fingerprint`], which
/// covers the graph, the terrain assignment and the link kinds.
#[derive(Clone, Debug)]
pub struct NavMap<'a> {
    graph: &'a MapGraph,
    /// Terrain id of each province, by dense index; `0` for none.
    terrain: Vec<u16>,
    /// Edge kind id of each directed edge, by edge index; `0` for an untyped link.
    edge_kind: Vec<u16>,
    /// Dense index of the province at the far end of each directed edge.
    target: Vec<u32>,
    fingerprint: u64,
}

impl<'a> NavMap<'a> {
    /// A navigation view of `graph` with the terrain and link kinds of `geography`.
    pub fn new(graph: &'a MapGraph, geography: &Geography) -> NavMap<'a> {
        let provinces = graph.provinces();
        let offsets = graph.offsets();
        let edges = graph.edges();
        let terrain: Vec<u16> = provinces
            .iter()
            .map(|province| geography.terrain_of(province.id).map_or(0, |t| t.id.0))
            .collect();
        let mut edge_kind = Vec::with_capacity(edges.len());
        let mut target = Vec::with_capacity(edges.len());
        for (index, province) in provinces.iter().enumerate() {
            for edge in &edges[offsets[index] as usize..offsets[index + 1] as usize] {
                edge_kind.push(
                    geography
                        .edge_kind_between(province.id, edge.to)
                        .map_or(0, |kind| kind.id.0),
                );
                // The graph guarantees every neighbour exists; the index fits because ids are `u16`.
                let far = graph.index_of(edge.to).unwrap_or(0);
                target.push(u32::try_from(far).unwrap_or(0));
            }
        }
        let fingerprint = digest(|writer| {
            writer.write_len(provinces.len());
            for province in provinces {
                writer
                    .write_u16(province.id.0)
                    .write_u8(kind_tag(province.kind));
            }
            writer.write_len(offsets.len());
            for &offset in offsets {
                writer.write_u32(offset);
            }
            for edge in edges {
                writer
                    .write_u16(edge.to.0)
                    .write_fx(edge.distance)
                    .write_u16(edge.flags.0);
            }
            for &id in &terrain {
                writer.write_u16(id);
            }
            for &id in &edge_kind {
                writer.write_u16(id);
            }
        });
        NavMap {
            graph,
            terrain,
            edge_kind,
            target,
            fingerprint,
        }
    }

    /// The navigation view of a baked map.
    pub fn of(map: &'a BakedMap) -> NavMap<'a> {
        NavMap::new(map.graph(), map.geography())
    }

    /// The province graph.
    pub fn graph(&self) -> &'a MapGraph {
        self.graph
    }

    /// A stable digest of everything the pathfinder reads from the map.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// Terrain id of the province at dense index `index`; `0` for none.
    pub(crate) fn terrain_at(&self, index: usize) -> u16 {
        self.terrain[index]
    }

    /// Edge kind id of the directed edge at `edge`; `0` for an untyped link.
    pub(crate) fn edge_kind_at(&self, edge: usize) -> u16 {
        self.edge_kind[edge]
    }

    /// Dense index of the province the directed edge at `edge` leads to.
    pub(crate) fn target_at(&self, edge: usize) -> usize {
        self.target[edge] as usize
    }
}

// ---------------------------------------------------------------------------------------------
// NavProfile
// ---------------------------------------------------------------------------------------------

/// The price list of one mover class. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavProfile {
    traversal: [u64; 4],
    terrains: Vec<(TerrainId, u64)>,
    edge_kinds: Vec<(EdgeKindId, u64)>,
    entries: Vec<(ProvinceId, u64)>,
    fingerprint: u64,
}

impl NavProfile {
    /// The profile that charges exactly the raw distance of every link.
    pub fn neutral() -> NavProfile {
        NavProfile::builder().build()
    }

    /// Starts a profile; every factor is one until set.
    pub fn builder() -> NavProfileBuilder {
        NavProfileBuilder::default()
    }

    /// Per-mille factor of a transition.
    pub fn traversal_permille(&self, traversal: Traversal) -> u64 {
        self.traversal[traversal_index(traversal)]
    }

    /// Per-mille factor of entering a province of `terrain`.
    pub fn terrain_permille(&self, terrain: TerrainId) -> u64 {
        factor_of(&self.terrains, terrain)
    }

    /// Per-mille factor of crossing a link of `kind`.
    pub fn edge_kind_permille(&self, kind: EdgeKindId) -> u64 {
        factor_of(&self.edge_kinds, kind)
    }

    /// Flat cost added whenever `province` is entered.
    pub fn entry_cost(&self, province: ProvinceId) -> u64 {
        self.entries
            .binary_search_by_key(&province, |&(known, _)| known)
            .map_or(0, |position| self.entries[position].1)
    }

    /// A stable digest of the whole table; equal profiles have equal digests.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

fn clamp_permille(value: i64) -> u64 {
    u64::try_from(value).map_or(0, |factor| factor.min(MAX_PERMILLE))
}

/// Builds a [`NavProfile`]. Setting the same key twice keeps the last value.
#[derive(Clone, Debug)]
pub struct NavProfileBuilder {
    traversal: [u64; 4],
    terrains: BTreeMap<TerrainId, u64>,
    edge_kinds: BTreeMap<EdgeKindId, u64>,
    entries: BTreeMap<ProvinceId, u64>,
}

impl Default for NavProfileBuilder {
    fn default() -> Self {
        NavProfileBuilder {
            traversal: [PERMILLE_ONE; 4],
            terrains: BTreeMap::new(),
            edge_kinds: BTreeMap::new(),
            entries: BTreeMap::new(),
        }
    }
}

impl NavProfileBuilder {
    /// Sets the factor of a transition (clamped to [`MAX_PERMILLE`]).
    pub fn traversal(&mut self, traversal: Traversal, permille: u64) -> &mut Self {
        self.traversal[traversal_index(traversal)] = permille.min(MAX_PERMILLE);
        self
    }

    /// Sets the factor of entering a province of `terrain` (clamped to [`MAX_PERMILLE`]).
    pub fn terrain(&mut self, terrain: TerrainId, permille: u64) -> &mut Self {
        self.terrains.insert(terrain, permille.min(MAX_PERMILLE));
        self
    }

    /// Sets the factor of crossing a link of `kind` (clamped to [`MAX_PERMILLE`]).
    pub fn edge_kind(&mut self, kind: EdgeKindId, permille: u64) -> &mut Self {
        self.edge_kinds.insert(kind, permille.min(MAX_PERMILLE));
        self
    }

    /// Sets the flat cost of entering `province`.
    pub fn province_entry(&mut self, province: ProvinceId, cost: u64) -> &mut Self {
        self.entries.insert(province, cost);
        self
    }

    /// Reads the per-mille factor of every terrain from its integer attribute `attr`
    /// (for example `movement_cost`); a terrain without the attribute keeps its factor.
    /// Negative values count as 0 and large ones are clamped to [`MAX_PERMILLE`].
    pub fn terrains_from_attr(&mut self, geography: &Geography, attr: &str) -> &mut Self {
        for terrain in geography.terrains() {
            if let Some(value) = terrain.attr(attr) {
                self.terrains.insert(terrain.id, clamp_permille(value));
            }
        }
        self
    }

    /// Reads the per-mille factor of every edge kind from its integer attribute `attr`,
    /// like [`terrains_from_attr`](Self::terrains_from_attr).
    pub fn edge_kinds_from_attr(&mut self, geography: &Geography, attr: &str) -> &mut Self {
        for kind in geography.edge_kinds() {
            if let Some(value) = kind.attr(attr) {
                self.edge_kinds.insert(kind.id, clamp_permille(value));
            }
        }
        self
    }

    /// Freezes the table.
    pub fn build(&self) -> NavProfile {
        let terrains: Vec<(TerrainId, u64)> = self
            .terrains
            .iter()
            .map(|(&key, &value)| (key, value))
            .collect();
        let edge_kinds: Vec<(EdgeKindId, u64)> = self
            .edge_kinds
            .iter()
            .map(|(&key, &value)| (key, value))
            .collect();
        let entries: Vec<(ProvinceId, u64)> = self
            .entries
            .iter()
            .map(|(&key, &value)| (key, value))
            .collect();
        let fingerprint = digest(|writer| {
            writer.write_u8(1);
            for factor in self.traversal {
                writer.write_u64(factor);
            }
            writer.write_len(terrains.len());
            for &(key, value) in &terrains {
                writer.write_u16(key.0).write_u64(value);
            }
            writer.write_len(edge_kinds.len());
            for &(key, value) in &edge_kinds {
                writer.write_u16(key.0).write_u64(value);
            }
            writer.write_len(entries.len());
            for &(key, value) in &entries {
                writer.write_u16(key.0).write_u64(value);
            }
        });
        NavProfile {
            traversal: self.traversal,
            terrains,
            edge_kinds,
            entries,
            fingerprint,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Passability
// ---------------------------------------------------------------------------------------------

/// The movement restriction of a mover class: what it may enter. See the
/// [module docs](self).
///
/// The default allows everything the map itself allows. Impassable provinces and blocked
/// links are never crossable, whatever this says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passability {
    land: bool,
    water: bool,
    traversals: [bool; 4],
    denied_terrains: BTreeSet<TerrainId>,
    denied_edge_kinds: BTreeSet<EdgeKindId>,
    fingerprint: u64,
}

impl Default for Passability {
    fn default() -> Self {
        Passability::new()
    }
}

impl Passability {
    /// Land and water, every transition, every terrain and link kind.
    pub fn new() -> Passability {
        Passability {
            land: true,
            water: true,
            traversals: [true; 4],
            denied_terrains: BTreeSet::new(),
            denied_edge_kinds: BTreeSet::new(),
            fingerprint: 0,
        }
        .sealed()
    }

    /// The restriction equivalent to a [`Mobility`](crate::path::Mobility).
    pub fn from_mobility(mobility: crate::path::Mobility) -> Passability {
        use crate::path::Mobility;
        let (land, water) = match mobility {
            Mobility::Land => (true, false),
            Mobility::Sea => (false, true),
            Mobility::Any => (true, true),
        };
        Passability::new()
            .with_province_kind(ProvinceKind::Land, land)
            .with_province_kind(ProvinceKind::Water, water)
    }

    fn sealed(mut self) -> Passability {
        self.fingerprint = digest(|writer| {
            writer
                .write_u8(2)
                .write_bool(self.land)
                .write_bool(self.water);
            for allowed in self.traversals {
                writer.write_bool(allowed);
            }
            writer.write_len(self.denied_terrains.len());
            for terrain in &self.denied_terrains {
                writer.write_u16(terrain.0);
            }
            writer.write_len(self.denied_edge_kinds.len());
            for kind in &self.denied_edge_kinds {
                writer.write_u16(kind.0);
            }
        });
        self
    }

    /// Allows or forbids entering provinces of `kind`. Impassable provinces stay closed.
    #[must_use]
    pub fn with_province_kind(mut self, kind: ProvinceKind, allowed: bool) -> Passability {
        match kind {
            ProvinceKind::Land => self.land = allowed,
            ProvinceKind::Water => self.water = allowed,
            ProvinceKind::Impassable => {}
        }
        self.sealed()
    }

    /// Allows or forbids one kind of transition (for example embarking).
    #[must_use]
    pub fn with_traversal(mut self, traversal: Traversal, allowed: bool) -> Passability {
        self.traversals[traversal_index(traversal)] = allowed;
        self.sealed()
    }

    /// Forbids entering provinces of `terrain`.
    #[must_use]
    pub fn deny_terrain(mut self, terrain: TerrainId) -> Passability {
        self.denied_terrains.insert(terrain);
        self.sealed()
    }

    /// Forbids crossing links of `kind`.
    #[must_use]
    pub fn deny_edge_kind(mut self, kind: EdgeKindId) -> Passability {
        self.denied_edge_kinds.insert(kind);
        self.sealed()
    }

    /// `true` when a province of `kind` may be entered (or started from).
    pub fn allows_province(&self, kind: ProvinceKind) -> bool {
        match kind {
            ProvinceKind::Land => self.land,
            ProvinceKind::Water => self.water,
            ProvinceKind::Impassable => false,
        }
    }

    /// `true` when `traversal` is allowed.
    pub fn allows_traversal(&self, traversal: Traversal) -> bool {
        self.traversals[traversal_index(traversal)]
    }

    /// `true` when entering provinces of `terrain` is allowed.
    pub fn allows_terrain(&self, terrain: TerrainId) -> bool {
        !self.denied_terrains.contains(&terrain)
    }

    /// `true` when crossing links of `kind` is allowed.
    pub fn allows_edge_kind(&self, kind: EdgeKindId) -> bool {
        !self.denied_edge_kinds.contains(&kind)
    }

    pub(crate) fn has_terrain_denials(&self) -> bool {
        !self.denied_terrains.is_empty()
    }

    pub(crate) fn has_edge_kind_denials(&self) -> bool {
        !self.denied_edge_kinds.is_empty()
    }

    /// A stable digest of the restriction; equal restrictions have equal digests.
    pub fn fingerprint(&self) -> u64 {
        self.fingerprint
    }
}

// ---------------------------------------------------------------------------------------------
// NavOverrides
// ---------------------------------------------------------------------------------------------

fn ordered(a: ProvinceId, b: ProvinceId) -> (ProvinceId, ProvinceId) {
    if a <= b { (a, b) } else { (b, a) }
}

fn entry_digest(tag: u8, a: u64, b: u64) -> u64 {
    digest(|writer| {
        writer.write_u8(tag).write_u64(a).write_u64(b);
    })
}

/// What the current game state closes or reprices. See the [module docs](self).
///
/// The game derives it from its state (a war closes borders, a siege closes a province) and
/// rebuilds it when that state changes. Links are undirected: blocking or pricing `(a, b)`
/// is the same as `(b, a)`. A blocked province cannot be entered, but a mover standing in
/// one may leave it.
///
/// Every change that alters the content bumps [`generation`](Self::generation). Caches do not
/// trust the counter alone: [`fingerprint`](Self::fingerprint) is a digest of the content,
/// kept in step in constant time per change, so two overrides with equal content share
/// cache entries no matter how they were built.
#[derive(Clone, Debug, Default)]
pub struct NavOverrides {
    blocked_provinces: BTreeSet<ProvinceId>,
    blocked_edges: BTreeSet<(ProvinceId, ProvinceId)>,
    costs: BTreeMap<(ProvinceId, ProvinceId), u64>,
    generation: u64,
    provinces_digest: u64,
    edges_digest: u64,
    costs_digest: u64,
}

impl NavOverrides {
    /// No overrides, generation 0.
    pub fn new() -> NavOverrides {
        NavOverrides::default()
    }

    /// Closes a province for entry; `true` when it was open.
    pub fn block_province(&mut self, province: ProvinceId) -> bool {
        let changed = self.blocked_provinces.insert(province);
        if changed {
            self.provinces_digest ^= entry_digest(1, u64::from(province.0), 0);
            self.generation += 1;
        }
        changed
    }

    /// Reopens a province; `true` when it was closed.
    pub fn unblock_province(&mut self, province: ProvinceId) -> bool {
        let changed = self.blocked_provinces.remove(&province);
        if changed {
            self.provinces_digest ^= entry_digest(1, u64::from(province.0), 0);
            self.generation += 1;
        }
        changed
    }

    /// Closes the link between two provinces in both directions; `true` when it was open.
    pub fn block_edge(&mut self, a: ProvinceId, b: ProvinceId) -> bool {
        let (low, high) = ordered(a, b);
        let changed = self.blocked_edges.insert((low, high));
        if changed {
            self.edges_digest ^= entry_digest(2, u64::from(low.0), u64::from(high.0));
            self.generation += 1;
        }
        changed
    }

    /// Reopens a link; `true` when it was closed.
    pub fn unblock_edge(&mut self, a: ProvinceId, b: ProvinceId) -> bool {
        let (low, high) = ordered(a, b);
        let changed = self.blocked_edges.remove(&(low, high));
        if changed {
            self.edges_digest ^= entry_digest(2, u64::from(low.0), u64::from(high.0));
            self.generation += 1;
        }
        changed
    }

    /// Replaces the scaled cost of crossing the link in either direction (the entry cost of
    /// the destination is still added); `true` when the value changed.
    pub fn set_edge_cost(&mut self, a: ProvinceId, b: ProvinceId, cost: u64) -> bool {
        let (low, high) = ordered(a, b);
        let key = (low, high);
        let pair = (u64::from(low.0) << 16) | u64::from(high.0);
        let previous = self.costs.insert(key, cost);
        if previous == Some(cost) {
            return false;
        }
        if let Some(old) = previous {
            self.costs_digest ^= entry_digest(3, pair, old);
        }
        self.costs_digest ^= entry_digest(3, pair, cost);
        self.generation += 1;
        true
    }

    /// Removes a link's cost override; `true` when there was one.
    pub fn clear_edge_cost(&mut self, a: ProvinceId, b: ProvinceId) -> bool {
        let (low, high) = ordered(a, b);
        let Some(old) = self.costs.remove(&(low, high)) else {
            return false;
        };
        let pair = (u64::from(low.0) << 16) | u64::from(high.0);
        self.costs_digest ^= entry_digest(3, pair, old);
        self.generation += 1;
        true
    }

    /// Removes every override; `true` when there was any.
    pub fn clear(&mut self) -> bool {
        if self.is_empty() {
            return false;
        }
        self.blocked_provinces.clear();
        self.blocked_edges.clear();
        self.costs.clear();
        self.provinces_digest = 0;
        self.edges_digest = 0;
        self.costs_digest = 0;
        self.generation += 1;
        true
    }

    /// `true` when nothing is overridden.
    pub fn is_empty(&self) -> bool {
        self.blocked_provinces.is_empty() && self.blocked_edges.is_empty() && self.costs.is_empty()
    }

    /// `true` when `province` is closed for entry.
    pub fn is_province_blocked(&self, province: ProvinceId) -> bool {
        self.blocked_provinces.contains(&province)
    }

    /// `true` when the link between the two provinces is closed.
    pub fn is_edge_blocked(&self, a: ProvinceId, b: ProvinceId) -> bool {
        self.blocked_edges.contains(&ordered(a, b))
    }

    /// The cost override of the link between the two provinces.
    pub fn edge_cost(&self, a: ProvinceId, b: ProvinceId) -> Option<u64> {
        self.costs.get(&ordered(a, b)).copied()
    }

    /// Counts the content changes made so far. It only ever grows.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// A digest of the content (not of the order it was built in or of the generation).
    pub fn fingerprint(&self) -> u64 {
        digest(|writer| {
            writer
                .write_u8(3)
                .write_u64(self.provinces_digest)
                .write_u64(self.edges_digest)
                .write_u64(self.costs_digest);
        })
    }

    pub(crate) fn has_blocked_provinces(&self) -> bool {
        !self.blocked_provinces.is_empty()
    }

    pub(crate) fn has_blocked_edges(&self) -> bool {
        !self.blocked_edges.is_empty()
    }

    pub(crate) fn has_costs(&self) -> bool {
        !self.costs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_fingerprint_follows_content_not_history() {
        let id = ProvinceId;
        let mut one = NavOverrides::new();
        one.block_province(id(3));
        one.block_edge(id(2), id(1));
        one.set_edge_cost(id(4), id(5), 9);

        let mut two = NavOverrides::new();
        two.set_edge_cost(id(5), id(4), 7);
        two.set_edge_cost(id(5), id(4), 9);
        two.block_edge(id(1), id(2));
        two.block_province(id(8));
        two.unblock_province(id(8));
        two.block_province(id(3));

        assert_eq!(one.fingerprint(), two.fingerprint());
        assert_ne!(one.generation(), two.generation());
        two.clear_edge_cost(id(4), id(5));
        assert_ne!(one.fingerprint(), two.fingerprint());
        assert_eq!(NavOverrides::new().fingerprint(), {
            let mut cleared = one.clone();
            assert!(cleared.clear());
            cleared.fingerprint()
        });
    }

    #[test]
    fn profile_and_passability_digests_follow_content() {
        let mut a = NavProfile::builder();
        a.terrain(TerrainId(2), 3000).terrain(TerrainId(1), 500);
        let mut b = NavProfile::builder();
        b.terrain(TerrainId(1), 500).terrain(TerrainId(2), 3000);
        assert_eq!(a.build().fingerprint(), b.build().fingerprint());
        b.terrain(TerrainId(2), 3001);
        assert_ne!(a.build().fingerprint(), b.build().fingerprint());
        assert_ne!(a.build().fingerprint(), NavProfile::neutral().fingerprint());
        assert_eq!(NavProfile::neutral().terrain_permille(TerrainId(9)), 1000);

        let open = Passability::new();
        let closed = Passability::new().deny_edge_kind(EdgeKindId(1));
        assert_ne!(open.fingerprint(), closed.fingerprint());
        assert_eq!(
            closed.fingerprint(),
            Passability::new()
                .deny_edge_kind(EdgeKindId(1))
                .fingerprint()
        );
    }
}
