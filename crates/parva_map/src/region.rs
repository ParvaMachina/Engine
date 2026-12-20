//! Regions: the geographic hierarchy above provinces (province, region, continent).
//!
//! The tree is baked into the artifact (ADR-020). Every province belongs to exactly one
//! *leaf* region; larger groupings are the ancestors of that leaf. A region's `level` is its
//! depth: roots are level `0` and a child is one level deeper than its parent, so the
//! number is checkable and never a free label.
//!
//! Regions are geography: fixed, integer and part of the artifact. Groupings that change
//! while a game runs (alliances, administrative areas) are not regions.

use serde::{Deserialize, Serialize};

/// A region id. `0` is reserved for "no region".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RegionId(pub u16);

/// One node of the region tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    /// Id, unique and non-zero.
    pub id: RegionId,
    /// Stable string key from the map source, unique across the tree.
    pub key: String,
    /// The enclosing region; `None` for a root.
    pub parent: Option<RegionId>,
    /// Depth in the tree: `0` for a root, `parent.level + 1` otherwise.
    pub level: u8,
}

/// Why a region list is not a well-formed tree.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegionError {
    /// A map always has at least one region.
    #[error("the map has no region")]
    Empty,
    /// Region ids must be non-zero and strictly ascending.
    #[error("region ids must be non-zero and strictly ascending (at position {0})")]
    IdOrder(usize),
    /// A key is empty, too long or not unique.
    #[error("region {0} has an invalid or duplicate key")]
    Key(u16),
    /// A parent id names no region.
    #[error("region {region} names unknown parent {parent}")]
    UnknownParent {
        /// The child.
        region: u16,
        /// The missing parent.
        parent: u16,
    },
    /// Following parents from a region comes back to it.
    #[error("region {0} is its own ancestor")]
    Cycle(u16),
    /// A region is nested deeper than a `u8` level can describe.
    #[error("region {0} is nested too deep")]
    TooDeep(u16),
    /// The recorded level is not the depth of the region.
    #[error("region {region} records level {found} but its depth is {expected}")]
    Level {
        /// The region.
        region: u16,
        /// The depth.
        expected: u8,
        /// The recorded level.
        found: u8,
    },
}

/// Longest key accepted for regions, terrains, edge kinds and features, in bytes.
pub const MAX_KEY_LEN: usize = 128;

/// `true` for a key the artifact accepts: non-empty, at most [`MAX_KEY_LEN`] bytes and free of
/// control characters. The baker applies the same rule to the keys of its source.
pub fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_LEN && !key.chars().any(char::is_control)
}

/// Checks that `regions` is a forest: ascending ids, unique keys, existing parents, no
/// cycle, and every `level` equal to the node's depth.
pub fn check_regions(regions: &[Region]) -> Result<(), RegionError> {
    if regions.is_empty() {
        return Err(RegionError::Empty);
    }
    let mut previous = 0u16;
    let mut keys: Vec<&str> = Vec::with_capacity(regions.len());
    for (position, region) in regions.iter().enumerate() {
        if region.id.0 <= previous {
            return Err(RegionError::IdOrder(position));
        }
        previous = region.id.0;
        if !valid_key(&region.key) {
            return Err(RegionError::Key(region.id.0));
        }
        keys.push(&region.key);
    }
    keys.sort_unstable();
    if let Some(pair) = keys.windows(2).find(|pair| pair[0] == pair[1]) {
        let duplicate = regions
            .iter()
            .rfind(|region| region.key == pair[0])
            .map_or(0, |region| region.id.0);
        return Err(RegionError::Key(duplicate));
    }

    let index_of = |id: RegionId| {
        regions
            .binary_search_by_key(&id.0, |region| region.id.0)
            .ok()
    };
    let mut parent_index: Vec<Option<usize>> = Vec::with_capacity(regions.len());
    for region in regions {
        parent_index.push(match region.parent {
            None => None,
            Some(parent) => Some(index_of(parent).ok_or(RegionError::UnknownParent {
                region: region.id.0,
                parent: parent.0,
            })?),
        });
    }

    // Depth of every node by walking up; `Visiting` marks the path in progress, so meeting it again is a cycle.
    #[derive(Clone, Copy)]
    enum Depth {
        Unknown,
        Visiting,
        Known(u32),
    }
    let mut depth = vec![Depth::Unknown; regions.len()];
    for start in 0..regions.len() {
        let mut path = Vec::new();
        let mut node = Some(start);
        let mut base = 0u32;
        while let Some(current) = node {
            match depth[current] {
                Depth::Visiting => return Err(RegionError::Cycle(regions[current].id.0)),
                Depth::Known(known) => {
                    base = known + 1;
                    break;
                }
                Depth::Unknown => {
                    depth[current] = Depth::Visiting;
                    path.push(current);
                    node = parent_index[current];
                }
            }
        }
        // `path` runs from the start up to (excluding) the first resolved ancestor.
        for (offset, &member) in path.iter().rev().enumerate() {
            depth[member] = Depth::Known(base + offset as u32);
        }
    }
    for (region, depth) in regions.iter().zip(&depth) {
        let Depth::Known(depth) = *depth else {
            unreachable!("every node was resolved above");
        };
        let expected = u8::try_from(depth).map_err(|_| RegionError::TooDeep(region.id.0))?;
        if region.level != expected {
            return Err(RegionError::Level {
                region: region.id.0,
                expected,
                found: region.level,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(id: u16, parent: Option<u16>, level: u8) -> Region {
        Region {
            id: RegionId(id),
            key: format!("r{id}"),
            parent: parent.map(RegionId),
            level,
        }
    }

    #[test]
    fn accepts_a_forest() {
        let regions = [
            region(1, None, 0),
            region(2, Some(1), 1),
            region(3, Some(2), 2),
            region(4, None, 0),
        ];
        assert_eq!(check_regions(&regions), Ok(()));
    }

    #[test]
    fn rejects_cycles_orphans_and_wrong_levels() {
        assert_eq!(check_regions(&[]), Err(RegionError::Empty));
        // 1 -> 2 -> 1.
        assert_eq!(
            check_regions(&[region(1, Some(2), 1), region(2, Some(1), 1)]),
            Err(RegionError::Cycle(1))
        );
        // A region that is its own parent.
        assert_eq!(
            check_regions(&[region(1, Some(1), 0)]),
            Err(RegionError::Cycle(1))
        );
        assert_eq!(
            check_regions(&[region(1, Some(9), 1)]),
            Err(RegionError::UnknownParent {
                region: 1,
                parent: 9
            })
        );
        assert_eq!(
            check_regions(&[region(1, None, 0), region(2, Some(1), 0)]),
            Err(RegionError::Level {
                region: 2,
                expected: 1,
                found: 0
            })
        );
        assert_eq!(
            check_regions(&[region(2, None, 0), region(1, None, 0)]),
            Err(RegionError::IdOrder(1))
        );
    }
}
