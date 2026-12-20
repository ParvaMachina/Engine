//! The tables of the sandbox world (ADR-007): one row per map province, one per
//! country, one per army, and a single row that ties the world to its content.
//!
//! Province rows follow the map graph's order, so the row index of a province is
//! its position in [`MapGraph::provinces`](parva_map::MapGraph::provinces).

use parva_sim::{Fx, Table};

/// The row that records which content a world was built from.
///
/// Nothing reads it any more: the systems get the compiled content as a resource
/// (see [`super::content`]), and a save's header carries the content fingerprint.
/// The row stays in the world, and in the world hash, until a save migration
/// drops it.
#[derive(Table)]
#[table(name = "setup", id = SetupId, kind = Static)]
pub struct Setup {
    /// Short form of the content fingerprint the world was built from.
    pub content_key: u64,
}

/// A province of the map: land, water or impassable.
#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    /// The country that owns the province, or none.
    #[relation]
    pub owner: CountryId,
    /// `0` land, `1` water, `2` impassable (see [`super::KIND_LAND`]).
    pub kind: u8,
    /// How developed the province is; its monthly tax base.
    pub development: Fx,
    /// Inhabitants, in thousands.
    pub population: Fx,
    /// The country whose army is besieging the province, or none.
    #[relation]
    pub besieger: CountryId,
    /// Days of siege accumulated by `besieger`.
    pub siege_days: u32,
}

/// A country.
#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
pub struct Country {
    /// Up to four ASCII letters packed big-endian: the content id of the country.
    pub tag: u32,
    /// The capital province.
    #[relation]
    pub capital: ProvinceId,
    /// Gold in the treasury; may go negative.
    pub treasury: Fx,
    /// Share of the tax base collected each month, `0..=MAX_TAX_RATE`.
    pub tax_rate: Fx,
    /// Social order, `0..=100`.
    pub stability: Fx,
    /// Whether the AI plays this country.
    pub ai: bool,
    /// Whether the country is at war (then `enemy` names the other side).
    pub at_war: bool,
    /// The country at war with this one.
    #[relation]
    pub enemy: CountryId,
    /// The first tick a new war may be declared at.
    pub truce_until: u64,
}

/// An army.
#[derive(Table)]
#[table(name = "army", id = ArmyId, kind = Dynamic)]
pub struct Army {
    /// The country that raised the army.
    #[relation]
    pub owner: CountryId,
    /// The province the army is in, or was last in while it marches.
    #[relation]
    pub location: ProvinceId,
    /// The province the current leg of the march ends in, or none when standing.
    #[relation]
    pub next_stop: ProvinceId,
    /// Where the army is ordered to go, or none.
    #[relation]
    pub destination: ProvinceId,
    /// Days left until the army reaches `next_stop`.
    pub leg_days: u32,
    /// Men under arms, in hundreds.
    pub strength: Fx,
}
