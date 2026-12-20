//! Shared fixtures: a small world of three tables, built with the real derive so
//! the rule language is checked against genuine reflection metadata.

#![allow(dead_code, missing_docs)]

use parva_rules::{Ctx, MemorySource, Schema};
use parva_sim::{Fx, Reflect, Table};

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
pub struct Country {
    pub stability: Fx,
    pub treasury: Fx,
    pub is_player: bool,
    pub rank: u32,
    #[relation]
    pub capital: ProvinceId,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
pub struct Province {
    #[relation]
    pub owner: CountryId,
    pub population: Fx,
    pub level: u32,
    pub coastal: bool,
    #[save(skip)]
    #[derived]
    pub supply: Fx,
    #[save(skip)]
    pub scratch: Fx,
}

/// Schema with scopes `actor` (country), `province` and `target` (country).
pub fn schema() -> Schema {
    Schema::new(&[CountryTable::table_meta(), ProvinceTable::table_meta()])
        .unwrap()
        .with_scope("actor", "country")
        .unwrap()
        .with_scope("province", "province")
        .unwrap()
        .with_scope("target", "country")
        .unwrap()
}

pub const ACTOR_SCOPE: usize = 0;
pub const PROVINCE_SCOPE: usize = 1;
pub const TARGET_SCOPE: usize = 2;

/// Countries 0 (player, stability 60, treasury 120.5) and 1 (stability 35);
/// provinces 0 (owned by 0, population 1200, level 3, coastal) and 1 (owned by 1).
pub fn world() -> MemorySource {
    let mut data = MemorySource::new();
    data.set_fx("country", "stability", 0, Fx::from_int(60));
    data.set_fx("country", "treasury", 0, Fx::from_ratio(241, 2));
    data.set_bool("country", "is_player", 0, true);
    data.set_fx("country", "rank", 0, Fx::from_int(2));
    data.set_row("country", "capital", 0, Some(0));
    data.set_fx("country", "stability", 1, Fx::from_int(35));
    data.set_fx("country", "treasury", 1, Fx::from_int(80));
    data.set_bool("country", "is_player", 1, false);
    data.set_fx("country", "rank", 1, Fx::from_int(7));
    data.set_row("country", "capital", 1, Some(1));
    data.set_row("province", "owner", 0, Some(0));
    data.set_fx("province", "population", 0, Fx::from_int(1200));
    data.set_fx("province", "level", 0, Fx::from_int(3));
    data.set_bool("province", "coastal", 0, true);
    data.set_row("province", "owner", 1, Some(1));
    data.set_fx("province", "population", 1, Fx::from_int(40));
    data.set_fx("province", "level", 1, Fx::from_int(1));
    data.set_bool("province", "coastal", 1, false);
    data
}

/// Scope bindings: actor = country 0, province = province 0, target = country 1.
pub fn scopes() -> [Option<u32>; 3] {
    [Some(0), Some(0), Some(1)]
}

pub fn ctx<'a>(data: &'a MemorySource, scopes: &'a [Option<u32>]) -> Ctx<'a> {
    Ctx::new(data, scopes)
}

/// The standard world with three more provinces: 2 (owned by 0, population 500,
/// level 2), 3 (owned by 0, population 30, level 1) and 4 (owned by 1, population
/// 900, level 4). Provinces 0 to 4 and countries 0 and 1 exist.
pub fn large_world() -> MemorySource {
    let mut data = world();
    for (row, owner, population, level) in [(2, 0, 500, 2), (3, 0, 30, 1), (4, 1, 900, 4)] {
        data.set_row("province", "owner", row, Some(owner));
        data.set_fx("province", "population", row, Fx::from_int(population));
        data.set_fx("province", "level", row, Fx::from_int(level));
        data.set_bool("province", "coastal", row, row % 2 == 0);
    }
    data
}
