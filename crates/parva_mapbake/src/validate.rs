//! Validation of the source and of the baked topology.
//!
//! The baker never emits an artifact while any check here reports an error.

use std::collections::{BTreeMap, BTreeSet};

use parva_map::region::{MAX_KEY_LEN, valid_key as key_usable};
use parva_map::terrain::MAX_ATTRS;
use parva_map::{Georef, MapSize};

use crate::borders::ExtractedBorders;
use crate::report::{DiagCode, Diagnostic};
use crate::source::{Definitions, GeographyDef, Overrides, RasterMode, RecordDef};

/// Most diagnostics of one kind that are listed individually; the rest are summarised.
pub const LIST_LIMIT: usize = 20;

/// Pushes `items` as individual diagnostics, followed by a summary when they exceed [`LIST_LIMIT`].
pub fn push_limited(
    out: &mut Vec<Diagnostic>,
    code: DiagCode,
    items: Vec<String>,
    make: fn(DiagCode, String) -> Diagnostic,
) {
    let total = items.len();
    for item in items.into_iter().take(LIST_LIMIT) {
        out.push(make(code, item));
    }
    if total > LIST_LIMIT {
        out.push(make(
            code,
            format!("... and {} more of the same kind", total - LIST_LIMIT),
        ));
    }
}

/// Checks the raster size.
pub fn raster_size(width: u32, height: u32) -> Vec<Diagnostic> {
    if width < 3 {
        return vec![Diagnostic::error(
            DiagCode::RasterSize,
            format!("raster is {width} pixels wide; at least 3 are needed for the horizontal wrap"),
        )];
    }
    if MapSize::new(width, height).is_none() {
        return vec![Diagnostic::error(
            DiagCode::RasterSize,
            format!("raster {width}x{height} exceeds the supported size"),
        )];
    }
    Vec::new()
}

/// Checks the province definitions on their own.
pub fn definitions(defs: &Definitions, mode: RasterMode, size: Option<MapSize>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut ids = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut colors = BTreeSet::new();
    for def in &defs.provinces {
        if def.id == 0 || def.id > u32::from(u16::MAX) {
            out.push(Diagnostic::error(
                DiagCode::InvalidId,
                format!(
                    "province `{}` has id {}; ids must be 1..=65535",
                    def.key, def.id
                ),
            ));
        } else if !ids.insert(def.id) {
            out.push(Diagnostic::error(
                DiagCode::DuplicateId,
                format!("id {} is defined more than once (`{}`)", def.id, def.key),
            ));
        }
        if def.key.is_empty() {
            out.push(Diagnostic::error(
                DiagCode::DuplicateKey,
                format!("province {} has an empty key", def.id),
            ));
        } else if !keys.insert(def.key.as_str()) {
            out.push(Diagnostic::error(
                DiagCode::DuplicateKey,
                format!("key `{}` is defined more than once", def.key),
            ));
        }
        if mode == RasterMode::Rgb {
            match def.color {
                None => out.push(Diagnostic::error(
                    DiagCode::MissingColor,
                    format!("province `{}` has no colour but the raster is RGB", def.key),
                )),
                Some(color) if !colors.insert(color) => out.push(Diagnostic::error(
                    DiagCode::DuplicateColor,
                    format!(
                        "colour {color:?} is used by more than one province (`{}`)",
                        def.key
                    ),
                )),
                Some(_) => {}
            }
        }
        if let (Some([x, y]), Some(size)) = (def.center, size)
            && (x < 0
                || y < 0
                || i64::from(x) >= i64::from(size.width)
                || i64::from(y) >= i64::from(size.height))
        {
            out.push(Diagnostic::error(
                DiagCode::CenterOutOfRange,
                format!(
                    "province `{}` has centre ({x}, {y}) outside the raster",
                    def.key
                ),
            ));
        }
    }
    out
}

/// Checks the overrides against the province keys.
pub fn overrides(over: &Overrides, keys: &BTreeMap<&str, u16>) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for link in &over.links {
        let mut known = true;
        for key in [&link.a, &link.b] {
            if !keys.contains_key(key.as_str()) {
                known = false;
                out.push(Diagnostic::error(
                    DiagCode::UnknownLinkProvince,
                    format!("{:?} override names unknown province `{key}`", link.kind),
                ));
            }
        }
        if !known {
            continue;
        }
        if link.a == link.b {
            out.push(Diagnostic::error(
                DiagCode::SelfLink,
                format!("{:?} override joins `{}` to itself", link.kind, link.a),
            ));
            continue;
        }
        if link.distance == Some(0) {
            out.push(Diagnostic::error(
                DiagCode::InvalidLinkDistance,
                format!("override `{}` - `{}` has distance 0", link.a, link.b),
            ));
        }
        let pair = if link.a <= link.b {
            (&link.a, &link.b)
        } else {
            (&link.b, &link.a)
        };
        if !seen.insert((pair, link.kind)) {
            out.push(Diagnostic::error(
                DiagCode::DuplicateLink,
                format!(
                    "{:?} override `{}` - `{}` appears more than once",
                    link.kind, link.a, link.b
                ),
            ));
        }
    }
    out
}

/// Most records one geography list can hold: ids are `u16` and `0` is reserved.
const MAX_RECORDS: usize = u16::MAX as usize;

/// Checks that keys of one geography list are usable and unique.
fn geography_keys<'a>(
    out: &mut Vec<Diagnostic>,
    what: &str,
    keys: impl Iterator<Item = &'a str>,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut total = 0usize;
    for key in keys {
        total += 1;
        if !key_usable(key) {
            out.push(Diagnostic::error(
                DiagCode::GeographyKey,
                format!("{what} key `{key}` is empty, longer than {MAX_KEY_LEN} bytes or has control characters"),
            ));
        } else if !seen.insert(key) {
            out.push(Diagnostic::error(
                DiagCode::GeographyKey,
                format!("{what} key `{key}` is defined more than once"),
            ));
        }
    }
    if total > MAX_RECORDS {
        out.push(Diagnostic::error(
            DiagCode::GeographyKey,
            format!("{total} {what} records; at most {MAX_RECORDS} are allowed"),
        ));
    }
    seen
}

fn geography_records(
    out: &mut Vec<Diagnostic>,
    what: &str,
    records: &[RecordDef],
) -> BTreeSet<String> {
    let keys = geography_keys(out, what, records.iter().map(|r| r.key.as_str()));
    for record in records {
        if record.attrs.len() > MAX_ATTRS {
            out.push(Diagnostic::error(
                DiagCode::InvalidAttrs,
                format!(
                    "{what} `{}` has {} attributes; at most {MAX_ATTRS} are allowed",
                    record.key,
                    record.attrs.len()
                ),
            ));
        }
        for name in record.attrs.keys().filter(|name| !key_usable(name)) {
            out.push(Diagnostic::error(
                DiagCode::InvalidAttrs,
                format!(
                    "{what} `{}` has an attribute name `{name}` that is empty, too long or has control characters",
                    record.key
                ),
            ));
        }
    }
    keys.into_iter().map(str::to_owned).collect()
}

/// Checks `geography.jsonc` against the province keys: unique usable keys, resolvable
/// references, an acyclic region tree and, when a tree is declared, one leaf region for every
/// province. Whether a typed edge or feature edge is a link of the graph is checked once the
/// graph exists; see [`geography_edges`].
pub fn geography(def: &GeographyDef, provinces: &BTreeMap<&str, u16>) -> Vec<Diagnostic> {
    let mut out = Vec::new();

    // Regions: keys, parents, cycles, depth.
    let region_keys = geography_keys(
        &mut out,
        "region",
        def.regions.iter().map(|r| r.key.as_str()),
    );
    let mut parent_of: BTreeMap<&str, &str> = BTreeMap::new();
    for region in &def.regions {
        if let Some(parent) = region.parent.as_deref() {
            if region_keys.contains(parent) {
                parent_of.insert(region.key.as_str(), parent);
            } else {
                out.push(Diagnostic::error(
                    DiagCode::UnknownRegionParent,
                    format!("region `{}` names unknown parent `{parent}`", region.key),
                ));
            }
        }
    }
    // Walk every region up to its root. A walk longer than the region count is a cycle; the
    // lowest key on the cycle is the one reported, once.
    let mut reported: BTreeSet<&str> = BTreeSet::new();
    let mut too_deep: Vec<String> = Vec::new();
    for &start in &region_keys {
        let mut node = start;
        let mut steps = 0usize;
        while let Some(&parent) = parent_of.get(node) {
            node = parent;
            steps += 1;
            if steps > region_keys.len() {
                break;
            }
        }
        if steps > region_keys.len() {
            // `node` is on a cycle somewhere; find its lowest member.
            let mut lowest = node;
            let mut cursor = parent_of[node];
            while cursor != node {
                lowest = lowest.min(cursor);
                cursor = parent_of[cursor];
            }
            if reported.insert(lowest) {
                out.push(Diagnostic::error(
                    DiagCode::RegionCycle,
                    format!("region `{lowest}` is its own ancestor"),
                ));
            }
        } else if steps > usize::from(u8::MAX) {
            too_deep.push(format!(
                "region `{start}` is nested {steps} levels deep; at most 255 are allowed"
            ));
        }
    }
    push_limited(
        &mut out,
        DiagCode::RegionTooDeep,
        too_deep,
        Diagnostic::error,
    );
    let parents: BTreeSet<&str> = parent_of.values().copied().collect();

    // Terrains and edge kinds.
    let terrain_keys = geography_records(&mut out, "terrain", &def.terrains);
    let edge_kind_keys = geography_records(&mut out, "edge kind", &def.edge_kinds);

    // Per-province assignments.
    let mut assigned: BTreeSet<&str> = BTreeSet::new();
    for entry in &def.provinces {
        let province = entry.province.as_str();
        if !provinces.contains_key(province) {
            out.push(Diagnostic::error(
                DiagCode::UnknownGeographyRef,
                format!("geography names unknown province `{province}`"),
            ));
            continue;
        }
        if !assigned.insert(province) {
            out.push(Diagnostic::error(
                DiagCode::DuplicateAssignment,
                format!("province `{province}` appears more than once in `provinces`"),
            ));
        }
        if let Some(region) = entry.region.as_deref() {
            if !region_keys.contains(region) {
                out.push(Diagnostic::error(
                    DiagCode::UnknownGeographyRef,
                    format!("province `{province}` names unknown region `{region}`"),
                ));
            } else if parents.contains(region) {
                out.push(Diagnostic::error(
                    DiagCode::RegionNotLeaf,
                    format!("province `{province}` is attached to region `{region}`, which has child regions"),
                ));
            }
        }
        if let Some(terrain) = entry.terrain.as_deref()
            && !terrain_keys.contains(terrain)
        {
            out.push(Diagnostic::error(
                DiagCode::UnknownGeographyRef,
                format!("province `{province}` names unknown terrain `{terrain}`"),
            ));
        }
    }
    if !def.regions.is_empty() {
        let named: BTreeSet<&str> = def
            .provinces
            .iter()
            .filter(|entry| entry.region.is_some())
            .map(|entry| entry.province.as_str())
            .collect();
        let missing: Vec<String> = provinces
            .keys()
            .filter(|key| !named.contains(**key))
            .map(|key| format!("province `{key}` belongs to no region"))
            .collect();
        push_limited(
            &mut out,
            DiagCode::ProvinceWithoutRegion,
            missing,
            Diagnostic::error,
        );
    }

    // Typed edges.
    let mut typed: BTreeSet<(u16, u16)> = BTreeSet::new();
    for edge in &def.edges {
        let ends = [edge.a.as_str(), edge.b.as_str()];
        let mut known = true;
        for key in ends {
            if !provinces.contains_key(key) {
                known = false;
                out.push(Diagnostic::error(
                    DiagCode::UnknownGeographyRef,
                    format!("edge names unknown province `{key}`"),
                ));
            }
        }
        if !edge_kind_keys.contains(edge.kind.as_str()) {
            known = false;
            out.push(Diagnostic::error(
                DiagCode::UnknownGeographyRef,
                format!(
                    "edge `{}` - `{}` names unknown edge kind `{}`",
                    edge.a, edge.b, edge.kind
                ),
            ));
        }
        if !known {
            continue;
        }
        if edge.a == edge.b {
            out.push(Diagnostic::error(
                DiagCode::EdgeNotLinked,
                format!("edge joins `{}` to itself", edge.a),
            ));
            continue;
        }
        let (a, b) = (provinces[edge.a.as_str()], provinces[edge.b.as_str()]);
        if !typed.insert((a.min(b), a.max(b))) {
            out.push(Diagnostic::error(
                DiagCode::DuplicateAssignment,
                format!(
                    "edge `{}` - `{}` is given a kind more than once",
                    edge.a, edge.b
                ),
            ));
        }
    }

    // Features.
    geography_keys(
        &mut out,
        "feature",
        def.features.iter().map(|f| f.key.as_str()),
    );
    for feature in &def.features {
        if feature.provinces.is_empty() && feature.edges.is_empty() {
            out.push(Diagnostic::error(
                DiagCode::EmptyFeature,
                format!("feature `{}` has no province and no edge", feature.key),
            ));
        }
        // Provinces are recorded as `(id, 0)` and edges as `(low, high)`; ids start at 1, so the two never collide.
        let mut members: BTreeSet<(u16, u16)> = BTreeSet::new();
        for key in &feature.provinces {
            match provinces.get(key.as_str()) {
                None => out.push(Diagnostic::error(
                    DiagCode::UnknownGeographyRef,
                    format!("feature `{}` names unknown province `{key}`", feature.key),
                )),
                Some(&id) => {
                    if !members.insert((id, 0)) {
                        out.push(Diagnostic::error(
                            DiagCode::DuplicateAssignment,
                            format!("feature `{}` lists province `{key}` twice", feature.key),
                        ));
                    }
                }
            }
        }
        for [a, b] in &feature.edges {
            let (ia, ib) = (provinces.get(a.as_str()), provinces.get(b.as_str()));
            let (Some(&ia), Some(&ib)) = (ia, ib) else {
                for key in [a, b]
                    .into_iter()
                    .filter(|k| !provinces.contains_key(k.as_str()))
                {
                    out.push(Diagnostic::error(
                        DiagCode::UnknownGeographyRef,
                        format!("feature `{}` names unknown province `{key}`", feature.key),
                    ));
                }
                continue;
            };
            if ia == ib {
                out.push(Diagnostic::error(
                    DiagCode::EdgeNotLinked,
                    format!("feature `{}` has an edge from `{a}` to itself", feature.key),
                ));
            } else if !members.insert((ia.min(ib), ia.max(ib))) {
                out.push(Diagnostic::error(
                    DiagCode::DuplicateAssignment,
                    format!("feature `{}` lists edge `{a}` - `{b}` twice", feature.key),
                ));
            }
        }
    }

    // Georeference.
    if let Some(georef) = &def.georef
        && let Err(error) = Georef::new(
            georef.origin_microdeg,
            georef.microdeg_per_px,
            &georef.projection,
        )
    {
        out.push(Diagnostic::error(
            DiagCode::InvalidGeoref,
            format!("georeference: {error}"),
        ));
    }
    out
}

/// Checks that every typed edge and every feature edge is a link of the baked graph.
///
/// `links` holds the undirected links as `(low id, high id)`; `provinces` maps keys to ids.
/// Both inputs are assumed to have passed [`geography`].
pub fn geography_edges(
    def: &GeographyDef,
    provinces: &BTreeMap<&str, u16>,
    links: &BTreeSet<(u16, u16)>,
) -> Vec<Diagnostic> {
    let linked = |a: &str, b: &str| {
        let (a, b) = (provinces[a], provinces[b]);
        links.contains(&(a.min(b), a.max(b)))
    };
    let mut out = Vec::new();
    for edge in &def.edges {
        if edge.a != edge.b && !linked(&edge.a, &edge.b) {
            out.push(Diagnostic::error(
                DiagCode::EdgeNotLinked,
                format!(
                    "typed edge `{}` - `{}` joins provinces that are not linked",
                    edge.a, edge.b
                ),
            ));
        }
    }
    for feature in &def.features {
        for [a, b] in &feature.edges {
            if a != b && !linked(a, b) {
                out.push(Diagnostic::error(
                    DiagCode::EdgeNotLinked,
                    format!(
                        "feature `{}` has an edge `{a}` - `{b}` between provinces that are not linked",
                        feature.key
                    ),
                ));
            }
        }
    }
    out
}

/// A `blocked` override must sit on an existing link.
pub fn blocked_target(a: &str, b: &str) -> Diagnostic {
    Diagnostic::error(
        DiagCode::BlockedNotAdjacent,
        format!("`blocked` override `{a}` - `{b}` names provinces that are not linked"),
    )
}

/// Compares the chained polylines with the raster they came from.
///
/// Three independent checks: the polylines cover every unit edge exactly once and per
/// province pair; no polyline ends in the middle of a boundary; no interior point of a
/// polyline is a junction.
///
/// `expected` holds the per-pair edge counts read straight off the raster
/// ([`crate::borders::pair_edge_counts`]); it is computed by the caller, once, and deliberately not by
/// [`crate::borders::extract`], so the two stay independent.
pub fn borders(
    extracted: &ExtractedBorders,
    expected: &BTreeMap<(u16, u16), u64>,
    width: u32,
) -> Vec<Diagnostic> {
    let mut out = Vec::new();

    let mut found: BTreeMap<(u16, u16), u64> = BTreeMap::new();
    for polyline in &extracted.polylines {
        let segments = u64::from(polyline.len) - 1;
        *found.entry((polyline.a.0, polyline.b.0)).or_insert(0) += segments;
    }
    for (pair, count) in expected {
        match found.get(pair) {
            Some(have) if have == count => {}
            have => out.push(Diagnostic::error(
                DiagCode::BorderTopology,
                format!(
                    "provinces {} and {} share {count} border edges but the polylines cover {}",
                    pair.0,
                    pair.1,
                    have.copied().unwrap_or(0)
                ),
            )),
        }
    }
    for pair in found.keys().filter(|pair| !expected.contains_key(pair)) {
        out.push(Diagnostic::error(
            DiagCode::BorderTopology,
            format!(
                "polyline between {} and {} has no border in the raster",
                pair.0, pair.1
            ),
        ));
    }

    // Incidence of polyline segments per lattice node (x taken modulo the width).
    let wrap = |x: i32| x.rem_euclid(width as i32);
    let mut incidence: BTreeMap<(i32, i32), (u32, u32, bool)> = BTreeMap::new();
    for polyline in &extracted.polylines {
        let points =
            &extracted.points[polyline.start as usize..(polyline.start + polyline.len) as usize];
        let key = (u32::from(polyline.a.0) << 16) | u32::from(polyline.b.0);
        for pair in points.windows(2) {
            for point in pair {
                let slot = incidence
                    .entry((wrap(point[0]), point[1]))
                    .or_insert((0, key, false));
                slot.0 += 1;
                slot.2 |= slot.1 != key;
            }
        }
    }
    let is_through = |point: [i32; 2]| {
        incidence
            .get(&(wrap(point[0]), point[1]))
            .is_some_and(|&(count, _, mixed)| count == 2 && !mixed)
    };
    for (index, polyline) in extracted.polylines.iter().enumerate() {
        let points =
            &extracted.points[polyline.start as usize..(polyline.start + polyline.len) as usize];
        let (first, last) = (points[0], points[points.len() - 1]);
        let wrapped_equal = wrap(first[0]) == wrap(last[0]) && first[1] == last[1];
        let describe = || {
            format!(
                "polyline {index} between {} and {}",
                polyline.a.0, polyline.b.0
            )
        };
        if points[1..points.len() - 1].iter().any(|&p| !is_through(p)) {
            out.push(Diagnostic::error(
                DiagCode::BorderTopology,
                format!("{} passes through a junction without ending", describe()),
            ));
        }
        if !wrapped_equal && (is_through(first) || is_through(last)) {
            out.push(Diagnostic::error(
                DiagCode::BorderTopology,
                format!("{} ends in the middle of a boundary", describe()),
            ));
        }
    }
    out
}

/// Warns about provinces made of several disconnected regions (4-connectivity, horizontal wrap).
///
/// Returns `(province id, region count)` for every province with more than one region.
pub fn split_provinces(ids: &[u16], width: u32, height: u32) -> Vec<(u16, u32)> {
    let (w, h) = (width as usize, height as usize);
    let mut parent: Vec<u32> = (0..ids.len() as u32).collect();
    fn find(parent: &mut [u32], mut node: u32) -> u32 {
        while parent[node as usize] != node {
            let grand = parent[parent[node as usize] as usize];
            parent[node as usize] = grand;
            node = grand;
        }
        node
    }
    let union = |parent: &mut Vec<u32>, a: usize, b: usize| {
        let (ra, rb) = (find(parent, a as u32), find(parent, b as u32));
        if ra != rb {
            let (low, high) = (ra.min(rb), ra.max(rb));
            parent[high as usize] = low;
        }
    };
    for y in 0..h {
        for x in 0..w {
            let here = y * w + x;
            let right = y * w + (x + 1) % w;
            if ids[here] == ids[right] {
                union(&mut parent, here, right);
            }
            if y + 1 < h && ids[here] == ids[here + w] {
                union(&mut parent, here, here + w);
            }
        }
    }
    let mut regions: BTreeMap<u16, u32> = BTreeMap::new();
    for (pixel, &id) in ids.iter().enumerate() {
        if find(&mut parent, pixel as u32) as usize == pixel {
            *regions.entry(id).or_insert(0) += 1;
        }
    }
    regions
        .into_iter()
        .filter(|&(_, count)| count > 1)
        .collect()
}
