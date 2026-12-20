//! Terrain: the baked terrain type of each province and its integer attributes.
//!
//! A terrain is a record the map source defines (`forest`, `marsh`, ...): a key and a list of
//! named integer attributes (`movement_cost`, `defense`, ...). The engine attaches no meaning
//! to any key or attribute (ADR-024); a game reads the numbers it cares about. Every value is
//! an integer, so a terrain can feed the simulation directly. Each province carries at most
//! one terrain.

use serde::{Deserialize, Serialize};

/// A terrain id. `0` is reserved for "none".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TerrainId(pub u16);

/// Most attributes a terrain or an edge kind may carry.
pub const MAX_ATTRS: usize = 64;

/// A named integer attribute: `(key, value)`.
pub type Attr = (String, i64);

/// One terrain type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terrain {
    /// Id, unique and non-zero.
    pub id: TerrainId,
    /// Stable string key from the map source, unique among terrains.
    pub key: String,
    /// Integer attributes, strictly ascending by name (so equal terrains encode equally).
    pub attrs: Vec<Attr>,
}

impl Terrain {
    /// The value of attribute `name`, `None` when the terrain does not define it.
    pub fn attr(&self, name: &str) -> Option<i64> {
        attr_of(&self.attrs, name)
    }
}

pub(crate) fn attr_of(attrs: &[Attr], name: &str) -> Option<i64> {
    attrs
        .binary_search_by(|(key, _)| key.as_str().cmp(name))
        .ok()
        .map(|position| attrs[position].1)
}

/// `true` when `attrs` is within bounds, has valid names and ascends strictly.
pub(crate) fn valid_attrs(attrs: &[Attr]) -> bool {
    attrs.len() <= MAX_ATTRS
        && attrs.iter().all(|(key, _)| crate::region::valid_key(key))
        && attrs.windows(2).all(|pair| pair[0].0 < pair[1].0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribute_lookup_and_validation() {
        let attrs = vec![("defense".to_owned(), 2), ("movement_cost".to_owned(), -1)];
        let terrain = Terrain {
            id: TerrainId(1),
            key: "hills".to_owned(),
            attrs: attrs.clone(),
        };
        assert_eq!(terrain.attr("movement_cost"), Some(-1));
        assert_eq!(terrain.attr("defense"), Some(2));
        assert_eq!(terrain.attr("missing"), None);
        assert!(valid_attrs(&attrs));
        assert!(!valid_attrs(&[("b".to_owned(), 1), ("a".to_owned(), 1)]));
        assert!(!valid_attrs(&[("a".to_owned(), 1), ("a".to_owned(), 2)]));
        assert!(!valid_attrs(&[(String::new(), 1)]));
    }
}
