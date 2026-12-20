//! Validation of the source and of the baked topology.
//!
//! The baker never emits an artifact while any check here reports an error.

use std::collections::{BTreeMap, BTreeSet};

use parva_map::MapSize;

use crate::borders::ExtractedBorders;
use crate::report::{DiagCode, Diagnostic};
use crate::source::{Definitions, Overrides, RasterMode};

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
