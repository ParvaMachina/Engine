//! The tables of the sandbox world (ADR-007): one row per map province, one per
//! country, one per army, and a row for every pair of countries that have an
//! opinion of each other.
//!
//! Province rows follow the map graph's order, so the row index of a province is
//! its position in [`MapGraph::provinces`](parva_map::MapGraph::provinces).
//!
//! The engine's own tables sit next to them: the framework tables (`process`,
//! `cooldown`, `group`, `group_member`, `template_origin`; see
//! [`parva_sim::add_framework_tables`]) and the event tables (`event_history`,
//! `pending_choice`). The markets, cohorts and workplaces are in
//! [`super::econ`].
//!
//! The `#[observed]` columns are what an actor can learn about a row that is not
//! its own: the derive keeps their recent past in `province_frames` and
//! `country_frames` (ADR-031; see [`super::knowledge`]).

use parva_sim::{Fx, Table};

/// A province of the map: land, water or impassable.
#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    /// The country that owns the province, or none.
    #[relation]
    #[observed]
    pub owner: CountryId,
    /// `0` land, `1` water, `2` impassable (see [`super::KIND_LAND`]).
    pub kind: u8,
    /// How developed the province is: it raises what its workplaces make and
    /// sets the room for workers they can have. Without the `market` module it
    /// is also the monthly tax base.
    #[observed]
    pub development: Fx,
    /// Inhabitants, in thousands: a summary of the province's cohorts
    /// ([`super::econ`]), kept by the `summaries` system so that news can carry
    /// it.
    #[observed]
    pub population: Fx,
    /// The country whose army is besieging the province, or none.
    #[relation]
    pub besieger: CountryId,
    /// Days of siege accumulated by `besieger`.
    pub siege_days: u32,
    /// Strength of the armies standing in the province. A summary of the army
    /// table, kept by the `summaries` system so that news can carry it.
    #[observed]
    pub garrison_strength: Fx,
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
    /// Gold in the treasury; may go negative. The last two years of monthly
    /// values are kept in `treasury_history`. A balance: it changes only by a
    /// posting, and the month's postings are added up by reason.
    #[balance(unit = "gold", overdraft, lines)]
    #[history(len = 24, every = "monthly")]
    #[observed]
    pub treasury: Fx,
    /// Share of the tax base collected each month, `0..=MAX_TAX_RATE`.
    pub tax_rate: Fx,
    /// Social order, `0..=100`.
    pub stability: Fx,
    /// Whether the AI plays this country.
    pub ai: bool,
    /// Whether the country is at war (then `enemy` names the other side).
    #[observed]
    pub at_war: bool,
    /// The country at war with this one.
    #[relation]
    pub enemy: CountryId,
    /// The first tick a new war may be declared at.
    pub truce_until: u64,
    /// Strength of all the country's armies: a summary of the army table, kept
    /// by the `summaries` system so that news can carry it.
    #[observed]
    pub army_strength: Fx,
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

/// What one country thinks of another, `-100..=100`. The relation has a
/// direction: `from` thinks of `to`. A pair without a row is neutral (`0`).
#[derive(Table)]
#[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
pub struct Opinion {
    /// Whose opinion it is.
    #[relation]
    pub from: CountryId,
    /// About whom.
    #[relation]
    pub to: CountryId,
    /// The opinion.
    pub value: Fx,
}
