//! Border extraction: turn the province-id raster into one polyline per province
//! pair run, in map space (raster pixels).
//!
//! Every boundary between two different ids is a unit edge on the pixel-corner
//! lattice. Unit edges are chained into polylines that break wherever the
//! boundary stops being a simple path: at a junction of three or more provinces,
//! at a degree-4 corner, or at a dead end (the map's top and bottom edge).
//! Closed boundaries (an enclave) become one closed polyline. The raster wraps
//! horizontally, so the lattice is a cylinder; a polyline that crosses the seam
//! keeps continuous *unwrapped* x coordinates, which may leave `0..width`.

use std::collections::BTreeMap;

use parva_map::{BorderPolyline, ProvinceId};

/// Borders of a raster, before they are packed into an artifact.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractedBorders {
    /// Polylines; each pair `a < b`.
    pub polylines: Vec<BorderPolyline>,
    /// Points of every polyline, unwrapped pixel-corner coordinates.
    pub points: Vec<[i32; 2]>,
    /// Number of unit edges found in the raster (before chaining).
    pub unit_edges: u64,
}

struct Edge {
    a: u32,
    b: u32,
    key: u32,
    dx: i8,
    dy: i8,
}

fn pair_key(p: u16, q: u16) -> u32 {
    (u32::from(p.min(q)) << 16) | u32::from(p.max(q))
}

/// Number of unit edges between every pair of different ids, read straight off the raster.
///
/// This is deliberately independent of [`extract`]: the validator compares the two.
pub fn pair_edge_counts(ids: &[u16], width: u32, height: u32) -> BTreeMap<(u16, u16), u64> {
    let (w, h) = (width as usize, height as usize);
    let mut counts = BTreeMap::new();
    let mut bump = |p: u16, q: u16| {
        if p != q {
            *counts.entry((p.min(q), p.max(q))).or_insert(0) += 1;
        }
    };
    for y in 0..h {
        for x in 0..w {
            let id = ids[y * w + x];
            bump(id, ids[y * w + (x + 1) % w]);
            if y + 1 < h {
                bump(id, ids[(y + 1) * w + x]);
            }
        }
    }
    counts
}

/// Extracts every province-pair border polyline from an id raster.
///
/// `ids` is row-major with `ids.len() == width * height` and `width >= 3`; the raster
/// wraps horizontally only.
pub fn extract(ids: &[u16], width: u32, height: u32) -> ExtractedBorders {
    let (w, h) = (width as usize, height as usize);
    debug_assert!(w >= 3 && h >= 1 && ids.len() == w * h);
    let node = |x: usize, y: usize| (y * w + x % w) as u32;

    let mut edges: Vec<Edge> = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let id = ids[y * w + x];
            let right = ids[y * w + (x + 1) % w];
            if id != right {
                edges.push(Edge {
                    a: node(x + 1, y),
                    b: node(x + 1, y + 1),
                    key: pair_key(id, right),
                    dx: 0,
                    dy: 1,
                });
            }
            if y + 1 < h {
                let below = ids[(y + 1) * w + x];
                if id != below {
                    edges.push(Edge {
                        a: node(x, y + 1),
                        b: node(x + 1, y + 1),
                        key: pair_key(id, below),
                        dx: 1,
                        dy: 0,
                    });
                }
            }
        }
    }

    let mut incidence: Vec<(u32, u32)> = Vec::with_capacity(edges.len() * 2);
    for (i, e) in edges.iter().enumerate() {
        incidence.push((e.a, i as u32));
        incidence.push((e.b, i as u32));
    }
    incidence.sort_unstable();

    let at_node = |n: u32| {
        let lo = incidence.partition_point(|&(m, _)| m < n);
        let hi = incidence.partition_point(|&(m, _)| m <= n);
        &incidence[lo..hi]
    };
    // A node continues a polyline only when exactly two unit edges of the same pair meet there.
    let is_through = |n: u32| {
        let inc = at_node(n);
        inc.len() == 2 && edges[inc[0].1 as usize].key == edges[inc[1].1 as usize].key
    };

    let mut set = ExtractedBorders {
        unit_edges: edges.len() as u64,
        ..ExtractedBorders::default()
    };
    let mut visited = vec![false; edges.len()];

    let mut walk = |start: u32, first: usize, visited: &mut Vec<bool>| {
        let key = edges[first].key;
        let begin = set.points.len() as u32;
        let (mut x, mut y) = ((start as usize % w) as i32, (start as usize / w) as i32);
        set.points.push([x, y]);
        let (mut cur, mut e) = (start, first);
        loop {
            visited[e] = true;
            let ed = &edges[e];
            let (next, sign) = if ed.a == cur { (ed.b, 1) } else { (ed.a, -1) };
            x += sign * i32::from(ed.dx);
            y += sign * i32::from(ed.dy);
            set.points.push([x, y]);
            cur = next;
            if cur == start || !is_through(cur) {
                break;
            }
            let inc = at_node(cur);
            let next_edge = if inc[0].1 as usize == e {
                inc[1].1
            } else {
                inc[0].1
            } as usize;
            if visited[next_edge] {
                break;
            }
            e = next_edge;
        }
        set.polylines.push(BorderPolyline {
            a: ProvinceId((key >> 16) as u16),
            b: ProvinceId((key & 0xffff) as u16),
            start: begin,
            len: set.points.len() as u32 - begin,
        });
    };

    // Open chains first: they start at a node where the boundary is not a simple path.
    for i in 0..edges.len() {
        if visited[i] {
            continue;
        }
        if !is_through(edges[i].a) {
            walk(edges[i].a, i, &mut visited);
        } else if !is_through(edges[i].b) {
            walk(edges[i].b, i, &mut visited);
        }
    }
    // What is left only consists of closed loops.
    for i in 0..edges.len() {
        if !visited[i] {
            walk(edges[i].a, i, &mut visited);
        }
    }
    set
}
