//! Raster helpers: polygon scan conversion, connected components and small-region absorption.
//!
//! Everything here is deterministic: plain `f64` arithmetic (no libm calls), fixed iteration orders
//! and ties broken by the lowest label.

use std::collections::BTreeMap;

/// Fills the pixels whose centre lies inside `rings` (even-odd rule) with `label`.
///
/// Row `r` samples at `y = r + 0.5`; a pixel is inside when its centre `x + 0.5` lies in a
/// half-open crossing interval. Two polygons sharing an edge compute the same crossing (the
/// endpoints are ordered by `y` first), so shared borders leave neither a gap nor an overlap.
pub fn fill_polygon(
    labels: &mut [u32],
    width: usize,
    height: usize,
    rings: &[Vec<[f64; 2]>],
    label: u32,
) {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for point in rings.iter().flatten() {
        min_y = min_y.min(point[1]);
        max_y = max_y.max(point[1]);
    }
    let first_row = (min_y - 0.5).ceil().max(0.0) as usize;
    let end_row = ((max_y - 0.5).ceil().min(height as f64)).max(0.0) as usize;
    if first_row >= end_row {
        return;
    }
    let mut crossings: Vec<Vec<f64>> = vec![Vec::new(); end_row - first_row];
    for ring in rings {
        for (index, &p) in ring.iter().enumerate() {
            let q = ring[(index + 1) % ring.len()];
            if p[1] == q[1] {
                continue;
            }
            let (lo, hi) = if p[1] < q[1] { (p, q) } else { (q, p) };
            let from = ((lo[1] - 0.5).ceil().max(first_row as f64)) as usize;
            let to = ((hi[1] - 0.5).ceil().min(end_row as f64)) as usize;
            for row in from..to {
                let y = row as f64 + 0.5;
                let x = lo[0] + (y - lo[1]) * (hi[0] - lo[0]) / (hi[1] - lo[1]);
                crossings[row - first_row].push(x);
            }
        }
    }
    for (offset, xs) in crossings.iter_mut().enumerate() {
        xs.sort_by(f64::total_cmp);
        let row = first_row + offset;
        let (pairs, _) = xs.as_chunks::<2>();
        for pair in pairs {
            let start = (pair[0] - 0.5).ceil().max(0.0);
            let stop = (pair[1] - 0.5).ceil().min(width as f64);
            if start < stop {
                let (start, stop) = (start as usize, stop as usize);
                labels[row * width + start..row * width + stop].fill(label);
            }
        }
    }
}

/// The 4-connected components of a label raster (no wrap), in scan order of their first pixel.
pub struct Components {
    /// Pixel indices grouped by component, in breadth-first order.
    pub order: Vec<u32>,
    /// `(start, length, label)` of every component inside [`Components::order`].
    pub spans: Vec<(u32, u32, u32)>,
}

/// Labels the connected components of `labels`.
pub fn components(labels: &[u32], width: usize, height: usize) -> Components {
    let mut visited = vec![false; labels.len()];
    let mut order: Vec<u32> = Vec::with_capacity(labels.len());
    let mut spans = Vec::new();
    for seed in 0..labels.len() {
        if visited[seed] {
            continue;
        }
        let label = labels[seed];
        let start = order.len();
        visited[seed] = true;
        order.push(seed as u32);
        let mut head = start;
        while head < order.len() {
            let index = order[head] as usize;
            head += 1;
            for next in neighbours(index, width, height).into_iter().flatten() {
                if !visited[next] && labels[next] == label {
                    visited[next] = true;
                    order.push(next as u32);
                }
            }
        }
        spans.push((start as u32, (order.len() - start) as u32, label));
    }
    Components { order, spans }
}

/// The up/left/right/down neighbours of a pixel (`None` outside the raster; no horizontal wrap).
pub fn neighbours(index: usize, width: usize, height: usize) -> [Option<usize>; 4] {
    let (x, y) = (index % width, index / width);
    [
        (y > 0).then(|| index - width),
        (x > 0).then(|| index - 1),
        (x + 1 < width).then(|| index + 1),
        (y + 1 < height).then(|| index + width),
    ]
}

/// Reassigns every component for which `is_small(label, area, is_largest_of_label)` holds to the
/// label it borders most (ties: the lowest label). Components are handled in scan order, each
/// seeing the earlier changes. Returns how many were absorbed.
pub fn absorb_small(
    labels: &mut [u32],
    width: usize,
    height: usize,
    is_small: &dyn Fn(u32, u32, bool) -> bool,
) -> usize {
    let found = components(labels, width, height);
    let mut largest: BTreeMap<u32, (u32, usize)> = BTreeMap::new();
    for (index, &(_, area, label)) in found.spans.iter().enumerate() {
        let best = largest.entry(label).or_insert((0, index));
        if area > best.0 {
            *best = (area, index);
        }
    }
    let mut absorbed = 0;
    for (index, &(start, area, label)) in found.spans.iter().enumerate() {
        let is_largest = largest.get(&label).is_some_and(|&(_, best)| best == index);
        if !is_small(label, area, is_largest) {
            continue;
        }
        let pixels = &found.order[start as usize..(start + area) as usize];
        let mut tally: BTreeMap<u32, u32> = BTreeMap::new();
        for &pixel in pixels {
            for next in neighbours(pixel as usize, width, height)
                .into_iter()
                .flatten()
            {
                let other = labels[next];
                if other != label {
                    *tally.entry(other).or_insert(0) += 1;
                }
            }
        }
        let Some(target) = tally
            .iter()
            .max_by_key(|&(&other, &count)| (count, std::cmp::Reverse(other)))
            .map(|(&other, _)| other)
        else {
            continue;
        };
        for &pixel in pixels {
            labels[pixel as usize] = target;
        }
        absorbed += 1;
    }
    absorbed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<[f64; 2]> {
        vec![[x0, y0], [x0, y1], [x1, y1], [x1, y0], [x0, y0]]
    }

    #[test]
    fn shared_edge_leaves_no_gap_and_no_overlap() {
        // Two squares sharing the slanted-free edge x = 3.3; every pixel centre belongs to one.
        let mut labels = vec![0u32; 8 * 4];
        fill_polygon(&mut labels, 8, 4, &[square(0.0, 0.0, 3.3, 4.0)], 1);
        let left = labels.clone();
        let mut both = left.clone();
        fill_polygon(&mut both, 8, 4, &[square(3.3, 0.0, 8.0, 4.0)], 2);
        for row in 0..4 {
            let line = &both[row * 8..row * 8 + 8];
            assert_eq!(line, [1, 1, 1, 2, 2, 2, 2, 2]);
        }
        let mut right_only = vec![0u32; 8 * 4];
        fill_polygon(&mut right_only, 8, 4, &[square(3.3, 0.0, 8.0, 4.0)], 2);
        for index in 0..32 {
            assert!(
                (left[index] == 1) != (right_only[index] == 2),
                "pixel {index} is covered {}",
                if left[index] == 1 { "twice" } else { "never" }
            );
        }
    }

    #[test]
    fn holes_stay_empty() {
        let mut labels = vec![0u32; 10 * 10];
        let rings = [square(0.0, 0.0, 10.0, 10.0), square(3.0, 3.0, 7.0, 7.0)];
        fill_polygon(&mut labels, 10, 10, &rings, 5);
        assert_eq!(labels[0], 5);
        assert_eq!(labels[5 * 10 + 5], 0);
        assert_eq!(labels.iter().filter(|&&l| l == 5).count(), 100 - 16);
    }

    #[test]
    fn polygons_outside_the_raster_are_clipped() {
        let mut labels = vec![0u32; 4 * 4];
        fill_polygon(&mut labels, 4, 4, &[square(-50.0, -50.0, 2.0, 100.0)], 3);
        assert_eq!(labels.iter().filter(|&&l| l == 3).count(), 8);
    }

    #[test]
    fn absorbs_a_small_island_into_its_dominant_neighbour() {
        let mut labels = vec![1u32; 6 * 6];
        labels[2 * 6 + 2] = 2;
        let absorbed = absorb_small(&mut labels, 6, 6, &|label, area, _| label == 2 && area < 3);
        assert_eq!(absorbed, 1);
        assert!(labels.iter().all(|&l| l == 1));
    }

    #[test]
    fn fragments_of_a_split_label_are_told_apart() {
        // Label 2 has a big part and a one-pixel part; only the latter is a small non-largest one.
        let mut labels = vec![1u32; 8 * 4];
        for x in 0..4 {
            for y in 0..4 {
                labels[y * 8 + x] = 2;
            }
        }
        labels[7] = 2;
        let absorbed = absorb_small(&mut labels, 8, 4, &|label, area, largest| {
            label == 2 && !largest && area < 3
        });
        assert_eq!(absorbed, 1);
        assert_eq!(labels[7], 1);
        assert_eq!(labels[0], 2);
    }
}
