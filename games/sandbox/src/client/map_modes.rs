//! Map modes and the facts that colour the map.
//!
//! The renderer paints from [`ProvinceFacts`]: an owner key and one scalar per province. This
//! module reads them from the snapshot, but only when the columns they come from changed (the
//! column's Merkle root is the version), and hands the renderer only the provinces whose facts
//! differ from what it has.

use parva_map::ProvinceId;
use parva_map_render::{MapMode, MapRenderError, MapRenderer, ProvinceFacts};
use parva_sim::Snapshot;

use crate::sim::tables::ProvinceTable;

/// The value that gets the high end of the development ramp: development 15, in tenths.
pub const DEVELOPMENT_RAMP_MAX: u32 = 150;

/// The two map modes of the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKind {
    /// Land coloured by its owner.
    Political,
    /// Land coloured by its development.
    Development,
}

impl ModeKind {
    /// The renderer's mode.
    pub fn map_mode(self) -> MapMode {
        match self {
            ModeKind::Political => MapMode::Political,
            ModeKind::Development => MapMode::Data {
                max: DEVELOPMENT_RAMP_MAX,
            },
        }
    }

    /// The other mode.
    pub fn other(self) -> ModeKind {
        match self {
            ModeKind::Political => ModeKind::Development,
            ModeKind::Development => ModeKind::Political,
        }
    }

    /// The text of the button that selects the mode.
    pub fn label(self) -> &'static str {
        match self {
            ModeKind::Political => "Political",
            ModeKind::Development => "Development",
        }
    }
}

/// The owner key the map uses for a country row: its slot plus one, `0` for nobody.
pub fn owner_key(owner: crate::sim::tables::CountryId) -> u32 {
    if owner.is_none() {
        0
    } else {
        owner.index().saturating_add(1)
    }
}

/// Development as the ramp's value: tenths, so slow growth shows.
pub fn development_value(development: parva_det::Fx) -> u32 {
    u32::try_from((development.raw() / 1000).max(0)).unwrap_or(u32::MAX)
}

/// What the renderer was last told, and the column versions that produced it.
pub struct FactsCache {
    ids: Vec<ProvinceId>,
    facts: Vec<ProvinceFacts>,
    seen: Option<(u64, u64)>,
}

impl FactsCache {
    /// A cache for the provinces of `renderer`'s map, in graph order (the order of the province
    /// table's rows).
    pub fn new(renderer: &MapRenderer) -> FactsCache {
        let ids: Vec<ProvinceId> = renderer
            .map()
            .graph()
            .provinces()
            .iter()
            .map(|province| province.id)
            .collect();
        FactsCache {
            facts: vec![ProvinceFacts::default(); ids.len()],
            ids,
            seen: None,
        }
    }

    /// Forgets what the renderer was told (a new world was loaded).
    pub fn invalidate(&mut self) {
        self.seen = None;
    }

    /// Brings the renderer up to date with `snapshot`; returns how many provinces changed.
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table (the map and the world do
    /// not match).
    pub fn refresh(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
    ) -> Result<usize, MapRenderError> {
        let Some(provinces) = snapshot.table::<ProvinceTable>() else {
            return Ok(0);
        };
        let owners = provinces.owner_column();
        let developments = provinces.development_column();
        let versions = (owners.root_hash(), developments.root_hash());
        if self.seen == Some(versions) {
            return Ok(0);
        }
        let mut updates = Vec::new();
        for (row, (&id, known)) in self.ids.iter().zip(self.facts.iter_mut()).enumerate() {
            let facts = ProvinceFacts {
                owner: owners.get(row).map_or(0, |owner| owner_key(*owner)),
                value: developments
                    .get(row)
                    .map_or(0, |development| development_value(*development)),
            };
            if facts != *known {
                *known = facts;
                updates.push((id, facts));
            }
        }
        let changed = renderer.update_provinces(updates)?;
        self.seen = Some(versions);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parva_det::Fx;

    #[test]
    fn development_is_shown_in_tenths() {
        assert_eq!(development_value(Fx::from_int(2)), 20);
        assert_eq!(development_value(Fx::from_ratio(25, 10)), 25);
        assert_eq!(development_value(Fx::from_int(15)), DEVELOPMENT_RAMP_MAX);
        assert_eq!(development_value(Fx::from_int(-3)), 0);
    }

    #[test]
    fn owners_are_keyed_by_slot_plus_one() {
        use crate::sim::tables::CountryId;
        assert_eq!(owner_key(CountryId::NONE), 0);
        assert_eq!(owner_key(CountryId::new(0, 0)), 1);
        assert_eq!(owner_key(CountryId::new(18, 0)), 19);
    }

    #[test]
    fn the_modes_alternate() {
        assert_eq!(ModeKind::Political.other(), ModeKind::Development);
        assert_eq!(ModeKind::Development.other(), ModeKind::Political);
        assert_eq!(ModeKind::Political.map_mode(), MapMode::Political);
    }
}
