//! Map modes and the facts that colour the map.
//!
//! The renderer paints from [`ProvinceFacts`]: an owner key and one scalar per province. This
//! module reads them from the snapshot, but only when the columns they come from changed (the
//! column's Merkle root is the version), and hands the renderer only the provinces whose facts
//! differ from what it has. The debug mode colours every province by one column of the province
//! table, read through the simulation's reflection.

use parva_devtools::column_numbers;
use parva_map::{ProvinceId, ProvinceKind};
use parva_map_render::{MapMode, MapRenderError, MapRenderer, ProvinceFacts};
use parva_sim::Snapshot;

use crate::sim::tables::ProvinceTable;

/// The colour of land nothing crosses, in every mode: a dark neutral, close to the sea and the
/// unowned land around it. The only such province of the sandbox is the map's edge, a strip the
/// world wraps at, which is no feature to draw the eye.
pub const IMPASSABLE_COLOR: [u8; 4] = [46, 58, 74, 255];

/// The value that gets the high end of the development ramp: development 15, in tenths.
pub const DEVELOPMENT_RAMP_MAX: u32 = 150;

/// The columns of the province table the debug mode can colour by.
pub const DEBUG_COLUMNS: [&str; 6] = [
    "development",
    "owner",
    "kind",
    "population",
    "besieger",
    "siege_days",
];

/// The map modes of the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKind {
    /// Land coloured by its owner.
    Political,
    /// Land coloured by its development.
    Development,
    /// Every province coloured by one column of the province table.
    Debug,
}

impl ModeKind {
    /// The renderer's mode.
    pub fn map_mode(self) -> MapMode {
        match self {
            ModeKind::Political => MapMode::Political,
            ModeKind::Development => MapMode::Data {
                max: DEVELOPMENT_RAMP_MAX,
            },
            ModeKind::Debug => MapMode::Debug,
        }
    }

    /// The mode the key `M` switches to.
    pub fn other(self) -> ModeKind {
        match self {
            ModeKind::Political => ModeKind::Development,
            ModeKind::Development | ModeKind::Debug => ModeKind::Political,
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

/// The value the debug mode draws: that of the column, or the neutral zero for impassable land.
fn debug_value(impassable: Option<&bool>, value: u32) -> u32 {
    if impassable == Some(&true) { 0 } else { value }
}

/// Development as the ramp's value: tenths, so slow growth shows.
pub fn development_value(development: parva_det::Fx) -> u32 {
    u32::try_from((development.raw() / 1000).max(0)).unwrap_or(u32::MAX)
}

/// What the renderer was last told, and the column versions that produced it.
pub struct FactsCache {
    ids: Vec<ProvinceId>,
    /// By row: land nothing crosses, which the debug mode leaves neutral too.
    impassable: Vec<bool>,
    facts: Vec<Option<ProvinceFacts>>,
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
        let impassable = renderer
            .map()
            .graph()
            .provinces()
            .iter()
            .map(|province| province.kind == ProvinceKind::Impassable)
            .collect();
        FactsCache {
            facts: vec![None; ids.len()],
            ids,
            impassable,
            seen: None,
        }
    }

    /// Forgets what the renderer was told (another mode, a new world): every province is told
    /// again.
    pub fn invalidate(&mut self) {
        self.facts.fill(None);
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
            if *known != Some(facts) {
                *known = Some(facts);
                updates.push((id, facts));
            }
        }
        let changed = renderer.update_provinces(updates)?;
        self.seen = Some(versions);
        Ok(changed)
    }

    /// Colours every province by `column` of the province table, when the column changed
    /// (`version` is its Merkle root).
    ///
    /// # Errors
    ///
    /// Fails when the renderer does not know a province of the table.
    pub fn refresh_debug(
        &mut self,
        snapshot: &Snapshot,
        renderer: &mut MapRenderer,
        column: usize,
        version: u64,
    ) -> Result<usize, MapRenderError> {
        let seen = (version, column as u64);
        if self.seen == Some(seen) {
            return Ok(0);
        }
        let Some(provinces) = snapshot.table::<ProvinceTable>() else {
            return Ok(0);
        };
        let name = DEBUG_COLUMNS[column % DEBUG_COLUMNS.len()];
        let numbers = match column_numbers(provinces, name) {
            Ok(numbers) => numbers,
            Err(error) => {
                tracing::warn!(%error, "the column cannot be shown on the map");
                Vec::new()
            }
        };
        let updates = numbers.into_iter().filter_map(|(slot, value)| {
            let row = usize::try_from(slot).ok()?;
            let id = *self.ids.get(row)?;
            Some((id, debug_value(self.impassable.get(row), value)))
        });
        let changed = renderer.update_values(updates)?;
        self.seen = Some(seen);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use parva_det::Fx;
    use parva_map_render::{ModeColors, province_color};

    use super::*;

    #[test]
    fn impassable_land_is_neutral_in_every_mode() {
        let colors = ModeColors {
            impassable: IMPASSABLE_COLOR,
            ..ModeColors::default()
        };
        let facts = |value| ProvinceFacts { owner: 0, value };
        for mode in [ModeKind::Political, ModeKind::Development] {
            let color = province_color(
                mode.map_mode(),
                ProvinceKind::Impassable,
                facts(9),
                &colors,
                &BTreeMap::new(),
            );
            assert_eq!(color, IMPASSABLE_COLOR);
        }
        // Darker than the unowned land beside it and close to the sea.
        assert!(IMPASSABLE_COLOR[..3].iter().all(|channel| *channel < 100));
        assert_eq!(debug_value(Some(&true), 2), 0);
        assert_eq!(debug_value(Some(&false), 2), 2);
    }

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
        assert_eq!(ModeKind::Debug.other(), ModeKind::Political);
        assert_eq!(ModeKind::Political.map_mode(), MapMode::Political);
        assert_eq!(ModeKind::Debug.map_mode(), MapMode::Debug);
    }
}
