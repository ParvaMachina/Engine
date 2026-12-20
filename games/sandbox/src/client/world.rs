//! The simulation as the UI's data layer sees it.
//!
//! A bound panel re-runs its query only when a column it reads changed. The version of a column is
//! the Merkle root of its chunks (cached by the column, so reading it is a handful of loads); the
//! two choices the player makes on the client side, the selected province and the country played,
//! are pseudo-columns with a counter of their own.

use parva_sim::Snapshot as SimSnapshotData;
use parva_ui::{ColumnKey, ColumnVersion, Snapshot};

use crate::sim::tables::{CountryTable, ProvinceTable};

/// The owner of each province.
pub const COL_PROVINCE_OWNER: ColumnKey = ColumnKey(1);
/// The development of each province.
pub const COL_PROVINCE_DEVELOPMENT: ColumnKey = ColumnKey(2);
/// The population of each province.
pub const COL_PROVINCE_POPULATION: ColumnKey = ColumnKey(3);
/// The country besieging each province.
pub const COL_PROVINCE_BESIEGER: ColumnKey = ColumnKey(4);
/// The treasury of each country.
pub const COL_COUNTRY_TREASURY: ColumnKey = ColumnKey(5);
/// The tax rate of each country.
pub const COL_COUNTRY_TAX: ColumnKey = ColumnKey(6);
/// The stability of each country.
pub const COL_COUNTRY_STABILITY: ColumnKey = ColumnKey(7);
/// Whether each country is at war.
pub const COL_COUNTRY_WAR: ColumnKey = ColumnKey(8);
/// The province the player selected (client side).
pub const COL_SELECTION: ColumnKey = ColumnKey(9);
/// The country the player plays (client side).
pub const COL_PLAYER: ColumnKey = ColumnKey(10);

/// A snapshot with the client's own state, readable through the UI's [`Snapshot`] trait.
pub struct SimView<'a> {
    /// The province table, when the world has one.
    pub provinces: Option<&'a ProvinceTable>,
    /// The country table, when the world has one.
    pub countries: Option<&'a CountryTable>,
    selection: u64,
    player: u64,
}

impl<'a> SimView<'a> {
    /// A view of `snapshot` with the given versions of the client-side pseudo-columns.
    pub fn new(snapshot: &'a SimSnapshotData, selection: u64, player: u64) -> SimView<'a> {
        SimView {
            provinces: snapshot.table::<ProvinceTable>(),
            countries: snapshot.table::<CountryTable>(),
            selection,
            player,
        }
    }
}

impl Snapshot for SimView<'_> {
    fn column_version(&self, column: ColumnKey) -> ColumnVersion {
        let province = |read: fn(&ProvinceTable) -> u64| self.provinces.map_or(0, read);
        let country = |read: fn(&CountryTable) -> u64| self.countries.map_or(0, read);
        match column {
            COL_PROVINCE_OWNER => province(|t| t.owner_column().root_hash()),
            COL_PROVINCE_DEVELOPMENT => province(|t| t.development_column().root_hash()),
            COL_PROVINCE_POPULATION => province(|t| t.population_column().root_hash()),
            COL_PROVINCE_BESIEGER => province(|t| t.besieger_column().root_hash()),
            COL_COUNTRY_TREASURY => country(|t| t.treasury_column().root_hash()),
            COL_COUNTRY_TAX => country(|t| t.tax_rate_column().root_hash()),
            COL_COUNTRY_STABILITY => country(|t| t.stability_column().root_hash()),
            COL_COUNTRY_WAR => country(|t| t.at_war_column().root_hash()),
            COL_SELECTION => self.selection,
            COL_PLAYER => self.player,
            _ => 0,
        }
    }
}
