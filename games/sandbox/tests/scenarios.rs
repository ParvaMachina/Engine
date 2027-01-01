//! Scenario tests: a scenario is a file in `tests/scenarios/` that says which content and seed
//! to start from, what the players order and how long the world runs, and what is expected to be
//! true along the way. The runner plays each file against the simulation and reports every
//! expectation that does not hold.
//!
//! A scenario is one JSON object:
//!
//! | Field | Meaning |
//! |---|---|
//! | `description` | what the scenario shows |
//! | `seed` | world seed |
//! | `content` | content layers, base first, relative to `games/sandbox` (default: the base game) |
//! | `setup` | what is changed in the world before the first tick (see [`Setup`]) |
//! | `players` | country tags handed to a player before the first step (the AI plays the rest) |
//! | `steps` | what happens, in order (see [`Step`]) |
//!
//! The markets are named by their row (the order of the map's regions), the goods by their
//! content id. The economy steps need the economy features, which are on by default.
//!
//! An order is given in the name of its own country unless `by` names another. `refused` is the
//! denial key the order is expected to be refused with; without it the order has to be accepted
//! when it is given and applied when its tick comes.
//!
//! A value is expected as it is printed (`"0.3"`, `"fra"`, `true`, `12`) or as a range
//! (`{ "at_least": "90", "at_most": "100" }`).

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::{build_db, country, manifest_dir};
use parva_cli::{Game, SimStart};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_rules::{ExplainKind, Value};
use parva_sim::ledger::Reason;
use parva_sim::{
    ChooseOption, Command, CommandOutcome, CommandSource, EventHistoryTable, Party,
    PendingChoiceTable, RowId, Sim, SubmitError, World,
};
use sandbox::SandboxGame;
use sandbox::sim::assemble;
use sandbox::sim::commands::{Build, DeclareWar, MoveArmy, SetController, SetTaxRate, issuer_of};
use sandbox::sim::content::KIND_GOOD;
use sandbox::sim::econ::markets::MarketMap;
use sandbox::sim::econ::setup::Definitions;
use sandbox::sim::econ::tables::{
    CohortTable, MarketGoodId, MarketGoodTable, WorkplaceId, WorkplaceTable,
};
use sandbox::sim::map::graph;
use sandbox::sim::setup::pack_tag;
use sandbox::sim::tables::{ArmyId, ArmyTable, CountryId, CountryTable, ProvinceId, ProvinceTable};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    description: String,
    seed: u64,
    #[serde(default)]
    content: Vec<String>,
    #[serde(default)]
    setup: Vec<Setup>,
    #[serde(default)]
    players: Vec<String>,
    steps: Vec<Step>,
}

/// A change of the world before the first tick: what no command can do, named by its `do` field.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Setup {
    /// The workplaces of a market that make `good` lose their room for workers.
    IdleWorkplaces { market: usize, good: String },
    /// Every province of a market goes to a country, so that a war can close its passages.
    GiveMarket { market: usize, country: String },
}

/// One step of a scenario, named by its `do` field.
#[derive(Debug, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    /// The world runs `days` days.
    Run { days: u64 },
    /// A tax rate is ordered.
    SetTaxRate {
        country: String,
        rate: String,
        by: Option<String>,
        refused: Option<String>,
    },
    /// The development of a province is paid for.
    Build {
        country: String,
        province: String,
        by: Option<String>,
        refused: Option<String>,
    },
    /// War is declared.
    DeclareWar {
        country: String,
        target: String,
        by: Option<String>,
        refused: Option<String>,
    },
    /// The army number `army` of a country (from 0) is ordered to a province.
    MoveArmy {
        country: String,
        army: usize,
        province: String,
        by: Option<String>,
        refused: Option<String>,
    },
    /// The first choice that waits for `country` is answered.
    Choose {
        country: String,
        option: u16,
        by: Option<String>,
        refused: Option<String>,
    },
    /// Columns of a country's row.
    ExpectCountry {
        country: String,
        values: BTreeMap<String, Expected>,
    },
    /// Columns of a province's row.
    ExpectProvince {
        province: String,
        values: BTreeMap<String, Expected>,
    },
    /// Columns of the army number `army` of a country.
    ExpectArmy {
        country: String,
        army: usize,
        values: BTreeMap<String, Expected>,
    },
    /// How often `event` has fired for `country`, and, with `option`, was answered that way.
    ExpectEvent {
        country: String,
        event: String,
        option: Option<u32>,
        times: u64,
    },
    /// How many choices wait for `country`.
    ExpectChoices { country: String, waiting: u64 },
    /// Columns of a good of a market: `price`, `stock`, `supply`, `demand`, `traded`.
    ExpectMarketGood {
        market: u32,
        good: String,
        values: BTreeMap<String, Expected>,
    },
    /// The explanation of the price of a good of a market adds up to it and lists a shortage
    /// that raises it.
    ExpectShortage { market: u32, good: String },
    /// The share of their needs met by the people of a country, weighted by head count.
    ExpectNeeds { country: String, met: Expected },
    /// Whether goods went from one of the two markets to the other since the last such step (or
    /// since the start).
    ExpectTrade { markets: [u32; 2], traded: bool },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Expected {
    Flag(bool),
    Number(i64),
    Text(String),
    Range(Range),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    at_least: Option<String>,
    at_most: Option<String>,
}

/// A decimal number with at most four places, as the fixed point of the simulation.
fn fx(text: &str) -> Result<Fx, String> {
    let bad = || format!("`{text}` is not a decimal number with at most four places");
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let digits_only = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || fraction.len() > 4 || !digits_only(whole) || !digits_only(fraction) {
        return Err(bad());
    }
    let whole: i64 = whole.parse().map_err(|_| bad())?;
    let fraction: i64 = format!("{fraction:0<4}").parse().map_err(|_| bad())?;
    let raw = whole
        .checked_mul(10_000)
        .and_then(|scaled| scaled.checked_add(fraction))
        .ok_or_else(bad)?;
    Ok(Fx::from_raw(if negative { -raw } else { raw }))
}

/// Why `actual` (as printed) is not what was expected, or `None` when it is.
fn mismatch(expected: &Expected, actual: &str) -> Option<String> {
    let equal = |wanted: String| (wanted != actual).then(|| format!("is {actual}, not {wanted}"));
    match expected {
        Expected::Flag(flag) => equal(flag.to_string()),
        Expected::Number(number) => equal(number.to_string()),
        Expected::Text(text) => equal(text.clone()),
        Expected::Range(range) => {
            if range.at_least.is_none() && range.at_most.is_none() {
                return Some("an empty range holds every number: give a bound".to_owned());
            }
            let value = match fx(actual) {
                Ok(value) => value,
                Err(error) => return Some(error),
            };
            for (bound, low) in [(&range.at_least, true), (&range.at_most, false)] {
                let Some(bound) = bound else { continue };
                match fx(bound) {
                    Ok(limit) if (low && value < limit) || (!low && value > limit) => {
                        let side = if low { "below" } else { "above" };
                        return Some(format!("is {actual}, {side} {bound}"));
                    }
                    Ok(_) => {}
                    Err(error) => return Some(error),
                }
            }
            None
        }
    }
}

/// A scenario being played.
struct Play {
    db: ContentDb,
    sim: Sim,
    /// The sequence number of the next order.
    seq: u64,
    /// Accepted orders that no day has passed for.
    waiting: usize,
    /// Records of the command log that were already looked at.
    seen_records: usize,
    /// The tick the exports are looked at from.
    trade_from: u64,
    /// The goods of the content, in their order.
    goods: usize,
}

fn province_row(key: &str) -> Result<ProvinceId, String> {
    let row = graph()
        .map_err(|error| error.to_string())?
        .provinces()
        .iter()
        .position(|info| info.key == key)
        .ok_or_else(|| format!("the map has no province `{key}`"))?;
    let row = u32::try_from(row).map_err(|error| error.to_string())?;
    Ok(ProvinceId::new(row, 0))
}

fn province_key(id: ProvinceId) -> String {
    if id.is_none() {
        return "none".to_owned();
    }
    graph()
        .ok()
        .and_then(|graph| graph.provinces().get(id.index() as usize))
        .map_or_else(|| format!("row {}", id.index()), |info| info.key.clone())
}

/// The content index of the good `good`.
fn good_index(db: &ContentDb, good: &str) -> Result<u32, String> {
    db.kind(KIND_GOOD)
        .and_then(|goods| goods.index_of(good))
        .ok_or_else(|| format!("the content has no good `{good}`"))
}

/// Makes the change `setup` in a world that has not run yet.
fn apply(setup: &Setup, db: &ContentDb, world: &mut World) -> Result<(), String> {
    let map = MarketMap::new().map_err(|error| error.to_string())?;
    let provinces_of = |market: usize| {
        map.provinces
            .get(market)
            .ok_or_else(|| format!("there is no market {market}"))
    };
    match setup {
        Setup::IdleWorkplaces { market, good } => {
            let good = good_index(db, good)?;
            let definitions = Definitions::read(db).map_err(|error| error.to_string())?;
            let makes = |recipe: u32| {
                usize::try_from(recipe)
                    .ok()
                    .and_then(|recipe| definitions.recipes().get(recipe))
                    .is_some_and(|recipe| recipe.outputs.iter().any(|(made, _)| *made == good))
            };
            let workplaces = world
                .table::<WorkplaceTable>()
                .ok_or("no workplace table")?;
            let posts: Vec<WorkplaceId> = provinces_of(*market)?
                .iter()
                .flat_map(|row| workplaces.by_province(ProvinceId::new(*row, 0)))
                .copied()
                .filter(|id| workplaces.get_recipe(*id).is_some_and(makes))
                .collect();
            if posts.is_empty() {
                return Err(format!("market {market} has no workplace of that good"));
            }
            let workplaces = world
                .table_mut::<WorkplaceTable>()
                .ok_or("no workplace table")?;
            for post in posts {
                workplaces.set_capacity(post, Fx::ZERO);
            }
        }
        Setup::GiveMarket { market, country } => {
            let tag = pack_tag(country).ok_or_else(|| format!("`{country}` is not a tag"))?;
            let countries = world.table::<CountryTable>().ok_or("no country table")?;
            let owner = countries
                .ids()
                .find(|id| countries.get_tag(*id) == Some(tag))
                .ok_or_else(|| format!("no country `{country}`"))?;
            let rows = provinces_of(*market)?;
            let provinces = world
                .table_mut::<ProvinceTable>()
                .ok_or("no province table")?;
            for row in rows {
                provinces.set_owner(ProvinceId::new(*row, 0), owner);
            }
        }
    }
    Ok(())
}

impl Play {
    /// The row of `good` in `market`.
    fn good_row(&self, market: u32, good: &str) -> Result<MarketGoodId, String> {
        let good = good_index(&self.db, good)?;
        let snapshot = self.sim.snapshot();
        let goods = snapshot
            .table::<MarketGoodTable>()
            .ok_or("no market_good table")?;
        goods
            .ids()
            .find(|id| {
                goods.get_good(*id) == Some(good)
                    && goods.get_market(*id).is_some_and(|of| of.index() == market)
            })
            .ok_or_else(|| format!("market {market} has no such good"))
    }

    fn market_good_value(&self, id: MarketGoodId, column: &str) -> Result<String, String> {
        let snapshot = self.sim.snapshot();
        let goods = snapshot
            .table::<MarketGoodTable>()
            .ok_or("no market_good table")?;
        let value = match column {
            "price" => goods.get_price(id),
            "stock" => goods.get_stock(id),
            "supply" => goods.get_supply(id),
            "demand" => goods.get_demand(id),
            "traded" => goods.get_traded(id),
            _ => return Err(format!("unknown market_good column `{column}`")),
        };
        value
            .map(|value| value.to_string())
            .ok_or_else(|| format!("no `{column}`"))
    }

    fn shortage(&self, market: u32, good: &str) -> Result<(), String> {
        let id = self.good_row(market, good)?;
        let snapshot = self.sim.snapshot();
        let price = snapshot
            .table::<MarketGoodTable>()
            .and_then(|goods| goods.get_price(id))
            .ok_or("no price")?;
        let tree = SandboxGame
            .derivation(&snapshot, "market_good", "price", id.index())
            .ok_or("the price is not explained")?;
        if tree.value != Value::Fx(price) {
            return Err(format!("the explanation does not add up to {price}"));
        }
        let mut open = vec![&tree];
        while let Some(node) = open.pop() {
            if node.text.starts_with("shortage: ")
                && matches!(node.kind, ExplainKind::Contribution(_))
                && node.value.fx() > Fx::ZERO
            {
                return Ok(());
            }
            open.extend(&node.children);
        }
        Err(format!("no shortage raises the price: {tree:?}"))
    }

    /// The share of the needs met by the people of `tag`, weighted by head count.
    fn needs_met(&self, tag: &str) -> Result<Fx, String> {
        let owner = self.country(tag);
        let snapshot = self.sim.snapshot();
        let provinces = snapshot
            .table::<ProvinceTable>()
            .ok_or("no province table")?;
        let cohorts = snapshot.table::<CohortTable>().ok_or("no cohort table")?;
        // In millions, so that the products stay in range.
        let (mut people, mut served) = (Fx::ZERO, Fx::ZERO);
        for province in provinces.by_owner(owner) {
            for cohort in cohorts.by_home(*province) {
                let size = cohorts.get_size(*cohort).unwrap_or_default() / Fx::from_int(1_000);
                people += size;
                served += size * cohorts.get_needs_met(*cohort).unwrap_or_default();
            }
        }
        (people > Fx::ZERO)
            .then(|| served / people)
            .ok_or_else(|| format!("`{tag}` has no people"))
    }

    /// Whether goods went between the two markets since `trade_from`.
    fn traded(&mut self, markets: [u32; 2]) -> Result<bool, String> {
        let log = self.sim.causality().ok_or("postings are not recorded")?;
        if log.postings_dropped() > 0 {
            return Err("the record of postings overflowed".to_owned());
        }
        // The two legs of one transfer of stock share their number.
        let mut legs: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let goods = u64::try_from(self.goods).map_err(|error| error.to_string())?;
        for record in log.postings() {
            if record.tick >= self.trade_from
                && record.reason == Reason::new("exported")
                && let Party::Cell(cell) = record.party
                && cell.table() == "market_good"
            {
                let row = cell.row() & u64::from(u32::MAX);
                legs.entry(record.id).or_default().push(row / goods);
            }
        }
        let [first, second] = markets.map(u64::from);
        self.trade_from = self.sim.tick();
        Ok(legs
            .values()
            .any(|sides| sides.contains(&first) && sides.contains(&second)))
    }

    fn country(&self, tag: &str) -> CountryId {
        country(&self.sim.snapshot(), tag)
    }

    fn country_tag(&self, id: CountryId) -> String {
        if id.is_none() {
            return "none".to_owned();
        }
        let snapshot = self.sim.snapshot();
        snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_tag(id))
            .map_or_else(
                || format!("row {}", id.index()),
                |tag| {
                    tag.to_be_bytes()
                        .iter()
                        .filter(|byte| **byte != 0)
                        .map(|byte| char::from(*byte))
                        .collect()
                },
            )
    }

    fn army(&self, tag: &str, number: usize) -> Result<ArmyId, String> {
        let owner = self.country(tag);
        let snapshot = self.sim.snapshot();
        let armies = snapshot.table::<ArmyTable>().ok_or("no army table")?;
        armies
            .by_owner(owner)
            .get(number)
            .copied()
            .ok_or_else(|| format!("`{tag}` has no army number {number}"))
    }

    /// Gives an order for `country` (in the name of `by` when it names another) and compares the
    /// answer with `refused`.
    fn order<C: Command>(
        &mut self,
        country: &str,
        by: Option<&str>,
        refused: Option<&str>,
        command: C,
    ) -> Result<(), String> {
        let issuer = issuer_of(self.country(by.unwrap_or(country)));
        self.seq += 1;
        match (self.sim.submit(issuer, self.seq, command), refused) {
            (Ok(_), None) => {
                self.waiting += 1;
                Ok(())
            }
            (Ok(_), Some(key)) => Err(format!("was accepted, expected to be refused with {key}")),
            (Err(SubmitError::Denied(denial)), Some(key)) if denial.key == key => Ok(()),
            (Err(error), Some(key)) => Err(format!("expected to be refused with {key}: {error}")),
            (Err(error), None) => Err(format!("was refused: {error}")),
        }
    }

    /// Runs `days` days. An accepted order that the rules refuse when its tick comes is a failure.
    fn run(&mut self, days: u64) -> Result<(), String> {
        self.sim
            .run_until(self.sim.tick() + days)
            .map_err(|error| error.to_string())?;
        if days > 0 {
            self.waiting = 0;
        }
        let log = self.sim.command_log();
        let rejected: Vec<String> = log
            .sourced()
            .skip(self.seen_records)
            .filter(|(_, source)| *source == CommandSource::External)
            .filter_map(|(record, _)| match &record.outcome {
                CommandOutcome::Applied => None,
                CommandOutcome::Rejected { key } => {
                    Some(format!("{} at tick {}: {key}", record.kind, record.tick))
                }
            })
            .collect();
        self.seen_records = log.records().len();
        if rejected.is_empty() {
            Ok(())
        } else {
            Err(format!("orders refused on their tick: {rejected:?}"))
        }
    }

    fn country_value(&self, tag: &str, column: &str) -> Result<String, String> {
        let id = self.country(tag);
        let snapshot = self.sim.snapshot();
        let table = snapshot.table::<CountryTable>().ok_or("no country table")?;
        let value = match column {
            "capital" => table.get_capital(id).map(province_key),
            "treasury" => table.get_treasury(id).map(|v| v.to_string()),
            "tax_rate" => table.get_tax_rate(id).map(|v| v.to_string()),
            "stability" => table.get_stability(id).map(|v| v.to_string()),
            "ai" => table.get_ai(id).map(|v| v.to_string()),
            "at_war" => table.get_at_war(id).map(|v| v.to_string()),
            "enemy" => table.get_enemy(id).map(|v| self.country_tag(v)),
            _ => return Err(format!("unknown country column `{column}`")),
        };
        value.ok_or_else(|| format!("`{tag}` has no `{column}`"))
    }

    fn province_value(&self, key: &str, column: &str) -> Result<String, String> {
        let id = province_row(key)?;
        let snapshot = self.sim.snapshot();
        let table = snapshot
            .table::<ProvinceTable>()
            .ok_or("no province table")?;
        let value = match column {
            "owner" => table.get_owner(id).map(|v| self.country_tag(v)),
            "development" => table.get_development(id).map(|v| v.to_string()),
            "population" => table.get_population(id).map(|v| v.to_string()),
            _ => return Err(format!("unknown province column `{column}`")),
        };
        value.ok_or_else(|| format!("`{key}` has no `{column}`"))
    }

    fn army_value(&self, id: ArmyId, column: &str) -> Result<String, String> {
        let snapshot = self.sim.snapshot();
        let army = snapshot
            .table::<ArmyTable>()
            .and_then(|armies| armies.get(id))
            .ok_or("the army is gone")?;
        Ok(match column {
            "owner" => self.country_tag(army.owner),
            "location" => province_key(army.location),
            "destination" => province_key(army.destination),
            "strength" => army.strength.to_string(),
            _ => return Err(format!("unknown army column `{column}`")),
        })
    }

    fn event_times(&self, tag: &str, event: &str, option: Option<u32>) -> Result<u64, String> {
        let def = self
            .db
            .events()
            .and_then(|events| events.index_of(event))
            .ok_or_else(|| format!("the content has no event `{event}`"))?;
        let scope = self.country(tag).to_raw();
        let snapshot = self.sim.snapshot();
        let history = snapshot
            .table::<EventHistoryTable>()
            .ok_or("no event history")?;
        let fired = history.ids().filter(|id| {
            history.get_def(*id) == Some(def)
                && history.get_scope(*id) == Some(scope)
                && option.is_none_or(|wanted| history.get_option(*id) == Some(wanted))
        });
        Ok(fired.count() as u64)
    }

    fn take(&mut self, step: &Step) -> Vec<String> {
        let done = |result: Result<(), String>| result.err().into_iter().collect::<Vec<_>>();
        match step {
            Step::Run { days } => done(self.run(*days)),
            Step::SetTaxRate {
                country,
                rate,
                by,
                refused,
            } => done(fx(rate).and_then(|rate| {
                let command = SetTaxRate {
                    country: self.country(country),
                    rate,
                };
                self.order(country, by.as_deref(), refused.as_deref(), command)
            })),
            Step::Build {
                country,
                province,
                by,
                refused,
            } => done(province_row(province).and_then(|province| {
                let command = Build { province };
                self.order(country, by.as_deref(), refused.as_deref(), command)
            })),
            Step::DeclareWar {
                country,
                target,
                by,
                refused,
            } => {
                let command = DeclareWar {
                    aggressor: self.country(country),
                    target: self.country(target),
                };
                done(self.order(country, by.as_deref(), refused.as_deref(), command))
            }
            Step::MoveArmy {
                country,
                army,
                province,
                by,
                refused,
            } => done(self.army(country, *army).and_then(|army| {
                let command = MoveArmy {
                    army,
                    destination: province_row(province)?,
                };
                self.order(country, by.as_deref(), refused.as_deref(), command)
            })),
            Step::Choose {
                country,
                option,
                by,
                refused,
            } => {
                let scope = self.country(country).to_raw();
                let choice = {
                    let snapshot = self.sim.snapshot();
                    snapshot.table::<PendingChoiceTable>().and_then(|pending| {
                        pending
                            .ids()
                            .find(|id| pending.get_scope(*id) == Some(scope))
                    })
                };
                done(match choice {
                    Some(choice) => {
                        let command = ChooseOption {
                            choice,
                            option: *option,
                        };
                        self.order(country, by.as_deref(), refused.as_deref(), command)
                    }
                    None => Err(format!("no choice waits for `{country}`")),
                })
            }
            Step::ExpectCountry { country, values } => compare(country, values, |column| {
                self.country_value(country, column)
            }),
            Step::ExpectProvince { province, values } => compare(province, values, |column| {
                self.province_value(province, column)
            }),
            Step::ExpectArmy {
                country,
                army,
                values,
            } => match self.army(country, *army) {
                Ok(id) => compare(&format!("{country} army {army}"), values, |column| {
                    self.army_value(id, column)
                }),
                Err(error) => vec![error],
            },
            Step::ExpectEvent {
                country,
                event,
                option,
                times,
            } => done(
                self.event_times(country, event, *option)
                    .and_then(|actual| {
                        if actual == *times {
                            Ok(())
                        } else {
                            Err(format!("fired {actual} time(s), expected {times}"))
                        }
                    }),
            ),
            Step::ExpectMarketGood {
                market,
                good,
                values,
            } => match self.good_row(*market, good) {
                Ok(id) => compare(&format!("market {market} {good}"), values, |column| {
                    self.market_good_value(id, column)
                }),
                Err(error) => vec![error],
            },
            Step::ExpectShortage { market, good } => done(self.shortage(*market, good)),
            Step::ExpectNeeds { country, met } => {
                done(self.needs_met(country).and_then(|actual| {
                    mismatch(met, &actual.to_string())
                        .map_or(Ok(()), |why| Err(format!("{country}.needs_met {why}")))
                }))
            }
            Step::ExpectTrade { markets, traded } => {
                done(self.traded(*markets).and_then(|actual| {
                    (actual == *traded).then_some(()).ok_or_else(|| {
                        format!("goods went between {markets:?}: {actual}, expected {traded}")
                    })
                }))
            }
            Step::ExpectChoices { country, waiting } => {
                let scope = self.country(country).to_raw();
                let snapshot = self.sim.snapshot();
                let actual = snapshot.table::<PendingChoiceTable>().map_or(0, |pending| {
                    pending
                        .ids()
                        .filter(|id| pending.get_scope(*id) == Some(scope))
                        .count() as u64
                });
                done((actual == *waiting).then_some(()).ok_or_else(|| {
                    format!("{actual} choice(s) wait for `{country}`, expected {waiting}")
                }))
            }
        }
    }
}

fn compare(
    what: &str,
    values: &BTreeMap<String, Expected>,
    read: impl Fn(&str) -> Result<String, String>,
) -> Vec<String> {
    values
        .iter()
        .filter_map(|(column, expected)| match read(column) {
            Ok(actual) => mismatch(expected, &actual).map(|why| format!("{what}.{column} {why}")),
            Err(error) => Some(error),
        })
        .collect()
}

/// Plays `scenario` and returns every expectation that did not hold.
///
/// Country ids are looked up by tag in the world, and ids read back from a row are printed as
/// tags and province keys, so a scenario never names a row number.
fn play(scenario: &Scenario) -> Vec<String> {
    let layers: Vec<PathBuf> = if scenario.content.is_empty() {
        vec![manifest_dir().join("content/base")]
    } else {
        scenario
            .content
            .iter()
            .map(|layer| manifest_dir().join(layer))
            .collect()
    };
    let db = build_db(&layers);
    let mut sim = if scenario.setup.is_empty() {
        common::new_sim(&db, scenario.seed)
    } else {
        let start = SimStart::New {
            scenario: parva_cli::DEFAULT_SCENARIO,
        };
        let (builder, mut world) = assemble(&db, scenario.seed, start).expect("the world is built");
        for setup in &scenario.setup {
            if let Err(error) = apply(setup, &db, &mut world) {
                return vec![format!("{setup:?}: {error}")];
            }
        }
        builder.build(world).expect("the simulation builds")
    };
    if scenario
        .steps
        .iter()
        .any(|step| matches!(step, Step::ExpectTrade { .. }))
    {
        sim.set_causality(Some(4_000_000));
    }
    let goods = db.kind(KIND_GOOD).map_or(0, |goods| goods.len());
    let mut play = Play {
        db,
        sim,
        seq: 0,
        waiting: 0,
        seen_records: 0,
        trade_from: 0,
        goods,
    };
    for tag in &scenario.players {
        let command = SetController {
            country: play.country(tag),
            ai: false,
        };
        if let Err(error) = play.order(tag, None, None, command) {
            return vec![format!("`{tag}` cannot be taken by a player: {error}")];
        }
    }
    let mut failures = Vec::new();
    for (index, step) in scenario.steps.iter().enumerate() {
        let tick = play.sim.tick();
        failures.extend(
            play.take(step)
                .into_iter()
                .map(|why| format!("step {} (tick {tick}, {step:?}): {why}", index + 1)),
        );
    }
    // An order is judged twice: when it is given and on its tick. One that no day passed for
    // was only judged once.
    if play.waiting > 0 {
        failures.push(format!(
            "{} order(s) were never applied: end with a `run` step",
            play.waiting
        ));
    }
    failures
}

fn scenario_files() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(manifest_dir().join("tests/scenarios"))
        .expect("the scenario directory")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    files
}

fn read(path: &Path) -> Scenario {
    let text = std::fs::read_to_string(path).expect("the scenario is readable");
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn every_scenario_ends_as_it_expects() {
    let files = scenario_files();
    assert!(!files.is_empty(), "no scenario was found");
    let mut report = String::new();
    for path in &files {
        let scenario = read(path);
        assert!(!scenario.description.is_empty(), "{}", path.display());
        let failures = play(&scenario);
        eprintln!(
            "scenario {}: {} step(s), {} failure(s)",
            path.file_stem().unwrap_or_default().to_string_lossy(),
            scenario.steps.len(),
            failures.len()
        );
        for failure in failures {
            report.push_str(&format!("{}: {failure}\n", path.display()));
        }
    }
    assert!(report.is_empty(), "\n{report}");
}

/// The runner reports what does not hold: a wrong value, a wrong range, a range without bounds,
/// a refusal that did not come, one that was not expected, an event that did not fire, a price, a
/// shortage, needs or a trade that are not there, and an order that no day passed for.
#[test]
fn a_wrong_expectation_is_reported() {
    let scenario: Scenario = serde_json::from_str(
        r#"{ "description": "wrong on purpose", "seed": 1, "players": ["ita"], "steps": [
          { "do": "set_tax_rate", "country": "ita", "rate": "0.3", "refused": "tax.out_of_range" },
          { "do": "set_tax_rate", "country": "ita", "rate": "0.9" },
          { "do": "run", "days": 1 },
          { "do": "expect_country", "country": "ita",
            "values": { "stability": {}, "tax_rate": "0.25", "treasury": { "at_most": "1" } } },
          { "do": "expect_event", "country": "ita", "event": "plague", "times": 1 },
          { "do": "expect_market_good", "market": 0, "good": "grain",
            "values": { "price": { "at_most": "0.1" } } },
          { "do": "expect_shortage", "market": 0, "good": "grain" },
          { "do": "expect_needs", "country": "ita", "met": { "at_least": "2" } },
          { "do": "expect_trade", "markets": [0, 5], "traded": true },
          { "do": "set_tax_rate", "country": "ita", "rate": "0.3" }
        ] }"#,
    )
    .expect("the scenario parses");
    let failures = play(&scenario);
    let expected = [
        "was accepted, expected to be refused with tax.out_of_range",
        "was refused: ",
        "an empty range holds every number",
        "ita.tax_rate is 0.3, not 0.25",
        "above 1",
        "fired 0 time(s), expected 1",
        "market 0 grain.price is 0.3, above 0.1",
        "no shortage raises the price",
        "ita.needs_met is 1, below 2",
        "goods went between [0, 5]: false, expected true",
        "1 order(s) were never applied",
    ];
    assert_eq!(failures.len(), expected.len(), "{failures:#?}");
    for (failure, wanted) in failures.iter().zip(expected) {
        assert!(failure.contains(wanted), "{failure}");
    }
}
