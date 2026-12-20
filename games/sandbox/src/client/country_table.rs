//! The country table: every country with its treasury, tax rate, stability and size.
//!
//! The table is virtual (only the rows in view exist as nodes) and sortable; this module is its
//! data source. The rows are rebuilt only when a column they read changed.

use parva_det::Fx;
use parva_sim::Snapshot;
use parva_ui::{RowSource, SortKey, TableColumn, TableSpec};

use super::names::{country_name, fx_fixed, percent};
use super::world::{
    COL_COUNTRY_STABILITY, COL_COUNTRY_TAX, COL_COUNTRY_TREASURY, COL_COUNTRY_WAR,
    COL_PROVINCE_OWNER, SimView,
};
use crate::sim::tables::{CountryId, CountryTable, ProvinceTable};

/// The columns of the table, left to right.
pub fn spec() -> TableSpec {
    TableSpec::new(vec![
        TableColumn::new("Country", 76.0),
        TableColumn::new("Treasury", 92.0),
        TableColumn::new("Tax", 72.0),
        TableColumn::new("Stability", 90.0),
        TableColumn::new("Provinces", 92.0),
        TableColumn::new("War", 56.0),
    ])
}

/// One row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountryRow {
    /// The country.
    pub id: CountryId,
    /// Its tag.
    pub tag: u32,
    /// Gold in the treasury.
    pub treasury: Fx,
    /// Tax rate.
    pub tax_rate: Fx,
    /// Stability.
    pub stability: Fx,
    /// Provinces owned.
    pub provinces: u32,
    /// Whether it is at war.
    pub at_war: bool,
    /// Row of its capital province.
    pub capital: u32,
}

/// The rows of the table and what they were read from.
#[derive(Default)]
pub struct CountryRows {
    rows: Vec<CountryRow>,
    version: u64,
    seen: Option<[u64; 5]>,
}

impl CountryRows {
    /// No rows yet.
    pub fn new() -> CountryRows {
        CountryRows::default()
    }

    /// The row at `index` in the source.
    pub fn row(&self, index: usize) -> Option<&CountryRow> {
        self.rows.get(index)
    }

    /// Reads the rows again when a column they come from changed; returns whether it did.
    pub fn refresh(&mut self, snapshot: &Snapshot, view: &SimView<'_>) -> bool {
        use parva_ui::Snapshot as _;
        let versions = [
            view.column_version(COL_COUNTRY_TREASURY),
            view.column_version(COL_COUNTRY_TAX),
            view.column_version(COL_COUNTRY_STABILITY),
            view.column_version(COL_COUNTRY_WAR),
            view.column_version(COL_PROVINCE_OWNER),
        ];
        if self.seen == Some(versions) {
            return false;
        }
        self.seen = Some(versions);
        let (Some(countries), Some(provinces)) = (
            snapshot.table::<CountryTable>(),
            snapshot.table::<ProvinceTable>(),
        ) else {
            self.rows.clear();
            self.version += 1;
            return true;
        };
        self.rows = countries
            .ids()
            .filter_map(|id| countries.get(id).map(|country| (id, country)))
            .map(|(id, country)| CountryRow {
                id,
                tag: country.tag,
                treasury: country.treasury,
                tax_rate: country.tax_rate,
                stability: country.stability,
                provinces: u32::try_from(provinces.by_owner(id).len()).unwrap_or(u32::MAX),
                at_war: country.at_war,
                capital: country.capital.index(),
            })
            .collect();
        self.version += 1;
        true
    }
}

impl RowSource for CountryRows {
    fn version(&self) -> u64 {
        self.version
    }

    fn len(&self) -> usize {
        self.rows.len()
    }

    fn cell(&self, row: usize, column: usize, out: &mut String) {
        let Some(country) = self.rows.get(row) else {
            return;
        };
        match column {
            0 => out.push_str(&country_name(country.tag)),
            1 => out.push_str(&fx_fixed(country.treasury, 1)),
            2 => out.push_str(&percent(country.tax_rate)),
            3 => out.push_str(&fx_fixed(country.stability, 1)),
            4 => out.push_str(&country.provinces.to_string()),
            5 => out.push_str(if country.at_war { "yes" } else { "no" }),
            _ => {}
        }
    }

    fn sort_key(&self, row: usize, column: usize) -> SortKey {
        let Some(country) = self.rows.get(row) else {
            return SortKey::Number(0);
        };
        match column {
            0 => SortKey::text(&country_name(country.tag)),
            1 => SortKey::Number(country.treasury.raw()),
            2 => SortKey::Number(country.tax_rate.raw()),
            3 => SortKey::Number(country.stability.raw()),
            4 => SortKey::Number(i64::from(country.provinces)),
            _ => SortKey::Number(i64::from(country.at_war)),
        }
    }
}
