//! The AI (ADR-011, ADR-032): the sandbox wired to [`parva_ai`].
//!
//! The code offers what a country **could** do; its `ai_profile` in content says
//! how much each of those is worth, so the character of a country is data.
//! What the AI changes it changes with the very commands a player sends
//! (`EffectSink::command`): they run at the next tick boundary, are validated
//! against the state of that boundary and are logged with the AI as their
//! source, and every applied one is confirmed back (an unconfirmed order waits
//! longer each time). What it reads is what the country knows
//! ([`CountryKnowledge`]): its own things and the provinces its armies stand in
//! as they are, its borders as they are, everything else as old as the news of
//! it.
//!
//! Two row systems over the countries:
//!
//! - `ai.strategy` (every 90 days, spread by country) keeps the goals: a
//!   country may want to `conquer` a neighbour (`rival`);
//! - `ai` (monthly, spread by country) acts: it changes the tax rate
//!   (`raise_tax`, `lower_tax`), declares war on the rival of a goal
//!   (`declare_war`), marches idle armies on the enemy (`march`) or back to the
//!   capital (`return_home`), develops a province (`build`) and gives a workplace
//!   room for more workers (`invest`).
//!
//! Expressions of a profile may read `actor` (the country), `sense` (the numbers
//! below) and the target of the goal or action: `rival` (a country) or `site` (a
//! province). `invest` is offered for one workplace of each good in each market
//! the country has land in, in its most developed province that can take it, with
//! the price and the shortage of the good there as the country knows them; the
//! `site` is the province of the workplace. Candidates that the rules of the game
//! would refuse are not offered; everything else, how often and how eagerly
//! included, is the profile's.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use parva_ai::{
    ActionKind, ActionOffer, ActionOffers, Budget, Choice, Confirm, FeatureTable, Goal, GoalKind,
    GoalOffer, GoalOffers, Limits, Operator, Profiles, Progress, Stage, Strategist, Turn,
    Vocabulary, operation, strategy,
};
use parva_det::Fx;
use parva_sim::{
    ActorView, CooldownTable, DecideCtx, EffectSink, Observer, ProcessTable, RawRef, Reflect,
    RowId, SystemError, TableTag, TaggedRow, WorkBudget,
};

use super::commands::{
    Build, DeclareWar, Invest, MoveArmy, SetTaxRate, controller_issuer, id_from_raw,
};
use super::construction::grown_capacity;
use super::content::Runtime;
use super::econ::MARKET;
use super::econ::markets::{MarketMap, NO_MARKET};
use super::econ::tables::{MarketGoodTable, MarketId, WorkplaceId, WorkplaceTable};
use super::knowledge::{Books, CountryKnowledge};
use super::map::{MapRoutes, borders, center_distance_squared, graph};
use super::tables::{
    ArmyId, ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceId, ProvinceTable,
};
use super::view::WorldData;
use super::{
    BUILD_DEVELOPMENT_GAIN, COOLDOWN_BUILD, COOLDOWN_INVEST, GROWTH_PER_MONTH, INVEST_COST,
    KIND_LAND, MAX_DEVELOPMENT, MAX_TAX_RATE, PROCESS_BUILD, PROCESS_INVEST,
};

/// Random-stream purpose of the war dice.
const PURPOSE_WAR: u32 = 2;
/// Random-stream purpose of the construction dice.
const PURPOSE_BUILD: u32 = 3;
/// Random-stream purpose of the investment dice.
const PURPOSE_INVEST: u32 = 4;

/// The tax steps offered, in hundredths.
const TAX_STEPS: i64 = 5;
/// The nearest enemy provinces offered to an idle army.
const MARCH_CHOICES: usize = 4;

/// The work one turn of one country may do; a profile may narrow it.
const LIMITS: Limits = Limits {
    candidates: 256,
    nodes: 4096,
    routes: 32,
    orders: 16,
};

/// The numbers the game works out for a candidate, read as `sense.<name>`. It is
/// in the rule schema and never in the world; a number a candidate does not
/// carry reads as zero.
#[derive(parva_sim::Table)]
#[table(name = "sense", id = SenseId, kind = Static)]
pub struct Sense {
    /// A throw of `0..=99`, one for the wars, one for the constructions and one
    /// for the investments of a turn: `sense.roll < 17` is about one turn in six.
    pub roll: Fx,
    /// A little chance of `0..=4` in weighing a war.
    pub noise: Fx,
    /// What the actor thinks of the rival, `-100..=100`.
    pub opinion: Fx,
    /// How far the province is from the army, in map pixels.
    pub distance: Fx,
    /// Men under arms of the army that would march.
    pub strength: Fx,
    /// Constructions under way in the actor's provinces.
    pub building: Fx,
    /// The size of a tax change, `0.01..=0.05`.
    pub step: Fx,
    /// The tax rate after the change.
    pub rate: Fx,
    /// The price of the good a workplace makes, in its market, as a multiple of
    /// the good's base price: `1` is the base.
    pub price: Fx,
    /// The share of what was asked for of that good in its market that was not
    /// on offer in the last turn of the market, `0..=1`.
    pub shortage: Fx,
    /// Investments under way in the actor's workplaces.
    pub investing: Fx,
}

/// Index of the goal `conquer`.
pub const CONQUER: u32 = 0;

/// Index of the action `raise_tax`.
pub const RAISE_TAX: u32 = 0;
/// Index of the action `lower_tax`.
pub const LOWER_TAX: u32 = 1;
/// Index of the action `declare_war`.
pub const DECLARE_WAR: u32 = 2;
/// Index of the action `march`.
pub const MARCH: u32 = 3;
/// Index of the action `return_home`.
pub const RETURN_HOME: u32 = 4;
/// Index of the action `build`.
pub const BUILD: u32 = 5;
/// Index of the action `invest`.
pub const INVEST: u32 = 6;

const fn ordered(name: &'static str, target: Option<&'static str>) -> ActionKind {
    ActionKind {
        name,
        target,
        confirm: Confirm::ByCommand,
    }
}

/// What a country can pursue and do.
pub const VOCABULARY: Vocabulary = Vocabulary {
    actor_scope: "actor",
    features: Some(FeatureTable {
        scope: "sense",
        table: SenseTable::table_meta,
    }),
    goals: &[GoalKind {
        name: "conquer",
        target: Some("rival"),
    }],
    actions: &[
        ordered("raise_tax", None),
        ordered("lower_tax", None),
        ordered("declare_war", Some("rival")),
        ordered("march", Some("site")),
        ordered("return_home", Some("site")),
        ordered("build", Some("site")),
        ordered("invest", Some("site")),
    ],
    notes: &[],
};

/// The exclusive keys: of the candidates with one key at most one is ordered in
/// a turn. A kind is in the top byte, what it is about below. A tax key holds
/// the step too (the order needs it), so two steps do not exclude each other:
/// only one is ordered because [`Government::taxed`] declines the rest, and
/// `explain` shows them as `declined`, not `outranked`.
const KEY_KIND_SHIFT: u32 = 56;
const KEY_TAX: u64 = 1 << KEY_KIND_SHIFT;
const KEY_WAR: u64 = 2 << KEY_KIND_SHIFT;
const KEY_BUILD: u64 = 3 << KEY_KIND_SHIFT;
const KEY_ARMY: u64 = 4 << KEY_KIND_SHIFT;
/// As a tax key, it holds what the order needs, the number of the workplace:
/// [`Government::invested`] declines all but one.
const KEY_INVEST: u64 = 5 << KEY_KIND_SHIFT;
const KEY_VALUE: u64 = (1 << KEY_KIND_SHIFT) - 1;

fn country_of(row: TaggedRow) -> CountryId {
    id_from_raw(row.raw)
}

fn whole(value: u64) -> Fx {
    Fx::from_int(i64::try_from(value).unwrap_or(i64::MAX))
}

/// The dice of a turn for one kind of decision.
fn roll(turn: &Turn<'_>, purpose: u32) -> (Fx, Fx) {
    let mut dice = turn.rng(purpose);
    let roll = whole(dice.next_below(100));
    let noise = whole(dice.next_below(5));
    (roll, noise)
}

/// What the actor thinks of `other`, from its own opinions.
fn opinion_of(turn: &Turn<'_>, me: CountryId, other: CountryId) -> Result<Fx, SystemError> {
    let view = turn.view();
    for row in view.owned_by(OpinionTable::BY_FROM, me)? {
        if view.read(OpinionTable::TO, row)? == Some(other) {
            return Ok(view.read(OpinionTable::VALUE, row)?.unwrap_or(Fx::ZERO));
        }
    }
    Ok(Fx::ZERO)
}

/// The owner rows of the actor's processes of `kind`.
fn own_processes(turn: &Turn<'_>, kind: u32) -> Result<Vec<u64>, SystemError> {
    let view = turn.view();
    let mut owners = Vec::new();
    for process in view.owned::<ProcessTable>()? {
        if view.read(ProcessTable::KIND, process)? == Some(kind)
            && let Some(owner) = view.read(ProcessTable::OWNER, process)?
        {
            owners.push(owner);
        }
    }
    Ok(owners)
}

/// The owner rows of the actor's cooldowns of `key` (the key and the tag of the
/// owner's table) that have not run out.
fn own_resting(turn: &Turn<'_>, key: RawRef) -> Result<Vec<u64>, SystemError> {
    let view = turn.view();
    let now = turn.now();
    let mut owners = Vec::new();
    for cooldown in view.owned::<CooldownTable>()? {
        if view.read(CooldownTable::TAGGED_KEY, cooldown)? == Some(key)
            && view
                .read(CooldownTable::READY, cooldown)?
                .is_some_and(|ready| ready > now)
            && let Some(owner) = view.read(CooldownTable::OWNER, cooldown)?
        {
            owners.push(owner.raw());
        }
    }
    Ok(owners)
}

/// Offers the goals a country could have: conquering a neighbour.
struct Ambition {
    me: CountryId,
    neighbours: Vec<CountryId>,
}

impl Strategist for Ambition {
    fn goals(&mut self, turn: &Turn<'_>, offers: &mut GoalOffers<'_>) -> Result<(), SystemError> {
        if !offers.wants(CONQUER) {
            return Ok(());
        }
        let (_, noise) = roll(turn, PURPOSE_WAR);
        for rival in &self.neighbours {
            let offer = GoalOffer::new(CONQUER)
                .at(TaggedRow::of(*rival))
                .feature("noise", noise)
                .feature("opinion", opinion_of(turn, self.me, *rival)?);
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }
}

/// Offers what a country could do this month, and turns the chosen into
/// commands.
struct Government {
    me: CountryId,
    /// The idle armies offered, by the number in their exclusive key.
    armies: Vec<ArmyId>,
    /// Whether the tax rate was already ordered changed.
    taxed: bool,
    /// The workplaces offered an investment, by the number in their exclusive
    /// key.
    workplaces: Vec<WorkplaceId>,
    /// Whether an investment was already ordered.
    invested: bool,
}

impl Government {
    fn new(me: CountryId) -> Government {
        Government {
            me,
            armies: Vec::new(),
            taxed: false,
            workplaces: Vec::new(),
            invested: false,
        }
    }

    fn offer_taxes(
        &self,
        turn: &Turn<'_>,
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let current = turn.view().read(CountryTable::TAX_RATE, self.me)?;
        let Some(current) = current else {
            return Ok(());
        };
        for action in [RAISE_TAX, LOWER_TAX] {
            if !offers.wants(action) {
                continue;
            }
            for hundredths in 1..=TAX_STEPS {
                let step = Fx::from_ratio(hundredths, 100);
                let rate = if action == RAISE_TAX {
                    current + step
                } else {
                    current - step
                };
                if rate < Fx::ZERO || rate > MAX_TAX_RATE {
                    continue;
                }
                let key = KEY_TAX | u64::try_from(step.raw()).unwrap_or(0);
                let offer = ActionOffer::new(action)
                    .exclusive(key)
                    .feature("step", step)
                    .feature("rate", rate);
                if !offers.offer(offer)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// War on the rivals of the goals, those a declaration would be accepted
    /// against as far as the country knows.
    fn offer_wars(
        &self,
        turn: &Turn<'_>,
        goals: &[Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let view = turn.view();
        let now = turn.now();
        if !offers.wants(DECLARE_WAR)
            || view.read(CountryTable::AT_WAR, self.me)? != Some(false)
            || view
                .read(CountryTable::TRUCE_UNTIL, self.me)?
                .is_none_or(|until| now < until)
        {
            return Ok(());
        }
        let (roll, noise) = roll(turn, PURPOSE_WAR);
        for goal in goals {
            let Some(target) = goal.target.filter(|_| goal.kind == CONQUER) else {
                continue;
            };
            let rival = country_of(target);
            if view.known(CountryTable::AT_WAR, rival)?.value() == Some(true)
                || view
                    .read(CountryTable::TRUCE_UNTIL, rival)?
                    .is_none_or(|until| now < until)
            {
                continue;
            }
            let offer = ActionOffer::new(DECLARE_WAR)
                .at(target)
                .exclusive(KEY_WAR)
                .feature("roll", roll)
                .feature("noise", noise)
                .feature("opinion", opinion_of(turn, self.me, rival)?);
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }

    /// The land provinces the country knows to be the enemy's.
    fn enemy_land(
        &self,
        turn: &Turn<'_>,
        enemy: CountryId,
        budget: &mut Budget,
    ) -> Result<Vec<ProvinceId>, SystemError> {
        let view = turn.view();
        let mut found = Vec::new();
        for province in view.subjects::<ProvinceTable>()? {
            if !budget.node(1) {
                break;
            }
            if view.known(ProvinceTable::OWNER, province)?.value() == Some(enemy)
                && view.read(ProvinceTable::KIND, province)? == Some(KIND_LAND)
            {
                found.push(province);
            }
        }
        Ok(found)
    }

    /// Somewhere to go for every idle army: at war the nearest enemy provinces,
    /// unless it already stands in one, and at peace the capital.
    fn offer_marches(
        &mut self,
        turn: &Turn<'_>,
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let view = turn.view();
        let graph = graph().map_err(|error| SystemError::Failed(error.to_string()))?;
        let enemy = (view.read(CountryTable::AT_WAR, self.me)? == Some(true))
            .then(|| view.read(CountryTable::ENEMY, self.me))
            .transpose()?
            .flatten();
        let action = if enemy.is_some() { MARCH } else { RETURN_HOME };
        if !offers.wants(action) {
            return Ok(());
        }
        let capital: Option<ProvinceId> = view.read(CountryTable::CAPITAL, self.me)?;
        // Looked for once, and only if some army needs somewhere to go.
        let mut targets: Option<Vec<ProvinceId>> = None;
        for army in view.owned_by(ArmyTable::BY_OWNER, self.me)? {
            let idle = view
                .read(ArmyTable::NEXT_STOP, army)?
                .is_some_and(|stop: ProvinceId| stop.is_none())
                && view
                    .read(ArmyTable::DESTINATION, army)?
                    .is_some_and(|stop: ProvinceId| stop.is_none());
            let location: Option<ProvinceId> = view.read(ArmyTable::LOCATION, army)?;
            let (Some(location), Some(strength), true) =
                (location, view.read(ArmyTable::STRENGTH, army)?, idle)
            else {
                continue;
            };
            let number = u64::try_from(self.armies.len()).unwrap_or(KEY_VALUE);
            self.armies.push(army);
            let offer = |province: ProvinceId| {
                ActionOffer::new(action)
                    .at(TaggedRow::of(province))
                    .exclusive(KEY_ARMY | number)
                    .feature("strength", strength)
            };
            if let Some(enemy) = enemy {
                if view.known(ProvinceTable::OWNER, location)?.value() == Some(enemy) {
                    continue;
                }
                if targets.is_none() {
                    targets = Some(self.enemy_land(turn, enemy, offers.budget())?);
                }
                let mut near: Vec<(i64, ProvinceId)> = targets
                    .iter()
                    .flatten()
                    .filter_map(|province| {
                        let squared =
                            center_distance_squared(graph, location.index(), province.index())?;
                        Some((squared, *province))
                    })
                    .collect();
                near.sort();
                for (squared, province) in near.into_iter().take(MARCH_CHOICES) {
                    let distance = whole(squared.unsigned_abs().isqrt());
                    if !offers.offer(offer(province).feature("distance", distance))? {
                        return Ok(());
                    }
                }
            } else if let Some(capital) =
                capital.filter(|capital| !capital.is_none() && *capital != location)
                && !offers.offer(offer(capital))?
            {
                return Ok(());
            }
        }
        Ok(())
    }

    /// The own provinces a construction could start in.
    fn offer_constructions(
        &self,
        turn: &Turn<'_>,
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        if !offers.wants(BUILD) {
            return Ok(());
        }
        let view = turn.view();
        let province_tag = TableTag::of_table::<ProvinceTable>();
        let building = own_processes(turn, PROCESS_BUILD)?;
        let resting = own_resting(turn, RawRef::tagged(COOLDOWN_BUILD, province_tag))?;
        let (roll, _) = roll(turn, PURPOSE_BUILD);
        let under_way = whole(u64::try_from(building.len()).unwrap_or(u64::MAX));
        for province in view.owned_by(ProvinceTable::BY_OWNER, self.me)? {
            let raw = province.to_raw();
            // A month's growth is left over: the command is applied on a later
            // tick, when the province may have grown.
            if view.read(ProvinceTable::KIND, province)? != Some(KIND_LAND)
                || view
                    .read(ProvinceTable::DEVELOPMENT, province)?
                    .is_none_or(|level: Fx| {
                        level + BUILD_DEVELOPMENT_GAIN + GROWTH_PER_MONTH > MAX_DEVELOPMENT
                    })
                || building.contains(&raw)
                || resting.contains(&raw)
            {
                continue;
            }
            let offer = ActionOffer::new(BUILD)
                .at(TaggedRow::of(province))
                .exclusive(KEY_BUILD)
                .feature("roll", roll)
                .feature("building", under_way);
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }

    /// The workplaces an investment could go to: for every good made in a market
    /// the country has land in, the one in its most developed province that can
    /// take it. None for a treasury that cannot pay: the command would refuse.
    fn offer_investments(
        &mut self,
        turn: &Turn<'_>,
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        // Without a market no price or shortage says where to invest.
        if !MARKET || !offers.wants(INVEST) {
            return Ok(());
        }
        let view = turn.view();
        if view
            .read(CountryTable::TREASURY, self.me)?
            .is_none_or(|gold| gold < INVEST_COST)
        {
            return Ok(());
        }
        let workplace_tag = TableTag::of_table::<WorkplaceTable>();
        let investing = own_processes(turn, PROCESS_INVEST)?;
        let resting = own_resting(turn, RawRef::tagged(COOLDOWN_INVEST, workplace_tag))?;
        let runtime = view.resource::<Runtime>()?;
        let map = view.resource::<MarketMap>()?;
        // Its provinces market by market, the most developed first; the sort is
        // stable, so equal ones stay in the order of their rows.
        let mut sites = Vec::new();
        for province in view.owned_by(ProvinceTable::BY_OWNER, self.me)? {
            let market = map.market_of.get(province.index() as usize).copied();
            let (Some(market), Some(development)) = (
                market.filter(|market| *market != NO_MARKET),
                view.read(ProvinceTable::DEVELOPMENT, province)?,
            ) else {
                continue;
            };
            sites.push((market, Reverse(development), province));
        }
        sites.sort_by_key(|&(market, development, _)| (market, development));

        // The first workplace of each market and recipe that can take it. Once
        // a market has one of every recipe, the rest of it is not read.
        let mut best: BTreeMap<(u32, u32), (ProvinceId, WorkplaceId)> = BTreeMap::new();
        let (mut current, mut found) = (NO_MARKET, 0);
        'sites: for (market, Reverse(development), province) in sites {
            if market != current {
                (current, found) = (market, 0);
            }
            if found >= runtime.economy.recipes_count {
                continue;
            }
            for workplace in view.owned_by(WorkplaceTable::BY_PROVINCE, province)? {
                if !offers.budget().node(1) {
                    break 'sites;
                }
                let raw = workplace.to_raw();
                if investing.contains(&raw) || resting.contains(&raw) {
                    continue;
                }
                let Some(recipe) = view.read(WorkplaceTable::RECIPE, workplace)? else {
                    continue;
                };
                let Entry::Vacant(slot) = best.entry((market, recipe)) else {
                    continue;
                };
                if view
                    .read(WorkplaceTable::CAPACITY, workplace)?
                    .is_some_and(|capacity| grown_capacity(capacity, development).is_some())
                {
                    slot.insert((province, workplace));
                    found += 1;
                }
            }
        }

        let (roll, _) = roll(turn, PURPOSE_INVEST);
        let under_way = whole(u64::try_from(investing.len()).unwrap_or(u64::MAX));
        for ((market, recipe), (province, workplace)) in best {
            let Some(&good) = usize::try_from(recipe)
                .ok()
                .and_then(|recipe| runtime.economy.outputs.get(recipe))
            else {
                continue;
            };
            let Some((price, shortage)) = quote(turn, MarketId::new(market, 0), good)? else {
                continue;
            };
            let base = usize::try_from(good)
                .ok()
                .and_then(|good| runtime.economy.base_prices.get(good))
                .filter(|base| **base > Fx::ZERO);
            let Some(&base) = base else {
                continue;
            };
            let number = u64::try_from(self.workplaces.len()).unwrap_or(KEY_VALUE);
            self.workplaces.push(workplace);
            let offer = ActionOffer::new(INVEST)
                .at(TaggedRow::of(province))
                .exclusive(KEY_INVEST | number)
                .feature("roll", roll)
                .feature("price", price / base)
                .feature("shortage", shortage)
                .feature("investing", under_way);
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }
}

/// The price of `good` in `market` and the share of its demand that was not on
/// offer, as the country knows them.
fn quote(turn: &Turn<'_>, market: MarketId, good: u32) -> Result<Option<(Fx, Fx)>, SystemError> {
    let view = turn.view();
    for row in view.owned_by(MarketGoodTable::BY_MARKET, market)? {
        if view.read(MarketGoodTable::GOOD, row)? != Some(good) {
            continue;
        }
        let (Some(price), Some(supply), Some(demand)) = (
            view.read(MarketGoodTable::PRICE, row)?,
            view.read(MarketGoodTable::SUPPLY, row)?,
            view.read(MarketGoodTable::DEMAND, row)?,
        ) else {
            return Ok(None);
        };
        let shortage = if demand > supply {
            (demand - supply) / demand
        } else {
            Fx::ZERO
        };
        return Ok(Some((price, shortage)));
    }
    Ok(None)
}

impl Operator for Government {
    fn progress(
        &mut self,
        turn: &Turn<'_>,
        goal: &Goal,
        _: &mut Budget,
    ) -> Result<Progress, SystemError> {
        let view = turn.view();
        let at_war = view.read(CountryTable::AT_WAR, self.me)? == Some(true);
        let enemy: Option<CountryId> = view.read(CountryTable::ENEMY, self.me)?;
        let fought = at_war && enemy.map(TaggedRow::of) == goal.target;
        Ok(Progress::At(if fought {
            Stage::Execute
        } else {
            Stage::Prepare
        }))
    }

    fn actions(
        &mut self,
        turn: &Turn<'_>,
        goals: &[Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        self.offer_taxes(turn, offers)?;
        self.offer_wars(turn, goals, offers)?;
        self.offer_marches(turn, offers)?;
        // Before the constructions: these are a few, one per market and good,
        // and a large country has more provinces than a turn has candidates.
        self.offer_investments(turn, offers)?;
        self.offer_constructions(turn, offers)
    }

    fn order(
        &mut self,
        turn: &Turn<'_>,
        choice: &Choice,
        budget: &mut Budget,
        out: &mut EffectSink,
    ) -> Result<bool, SystemError> {
        let issuer = controller_issuer(self.me, true);
        let value = choice.exclusive.map(|key| key & KEY_VALUE);
        match (choice.action, choice.target) {
            (RAISE_TAX | LOWER_TAX, None) => {
                let current = turn.view().read(CountryTable::TAX_RATE, self.me)?;
                let (false, Some(current), Some(step)) = (self.taxed, current, value) else {
                    return Ok(false);
                };
                let step = Fx::from_raw(i64::try_from(step).unwrap_or(0));
                let rate = if choice.action == RAISE_TAX {
                    current + step
                } else {
                    current - step
                };
                self.taxed = true;
                out.command(
                    issuer,
                    SetTaxRate {
                        country: self.me,
                        rate,
                    },
                );
            }
            (DECLARE_WAR, Some(target)) => {
                out.command(
                    issuer,
                    DeclareWar {
                        aggressor: self.me,
                        target: country_of(target),
                    },
                );
            }
            (MARCH | RETURN_HOME, Some(target)) => {
                let army = value
                    .and_then(|number| usize::try_from(number).ok())
                    .and_then(|number| self.armies.get(number).copied());
                let Some(army) = army else {
                    return Ok(false);
                };
                let destination: ProvinceId = id_from_raw(target.raw);
                let location: Option<ProvinceId> = turn.view().read(ArmyTable::LOCATION, army)?;
                let Some(location) = location.filter(|location| *location != destination) else {
                    return Ok(false);
                };
                if !budget.route() {
                    return Ok(false);
                }
                let routes = turn.view().resource::<MapRoutes>()?;
                if routes
                    .next_hop(location.index(), destination.index())
                    .is_none()
                {
                    return Ok(false);
                }
                out.command(issuer, MoveArmy { army, destination });
            }
            (BUILD, Some(target)) => {
                out.command(
                    issuer,
                    Build {
                        province: id_from_raw(target.raw),
                    },
                );
            }
            (INVEST, Some(_)) => {
                let workplace = value
                    .and_then(|number| usize::try_from(number).ok())
                    .and_then(|number| self.workplaces.get(number).copied());
                let (false, Some(workplace)) = (self.invested, workplace) else {
                    return Ok(false);
                };
                self.invested = true;
                out.command(issuer, Invest { workplace });
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The turn a row system takes for the country of `row`, when the computer plays
/// it.
fn turn_of(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
    strategic: bool,
) -> Result<(), SystemError> {
    let countries = ctx.table::<CountryTable>()?;
    let id = CountryId::new(row, 0);
    let Some(country) = countries.get(id).filter(|country| country.ai) else {
        return Ok(());
    };
    let runtime = ctx.resource::<Runtime>()?;
    let profiles = ctx.resource::<Profiles>()?;
    let Some(profile) = runtime
        .profile_of(country.tag)
        .and_then(|index| profiles.get(index))
    else {
        return Ok(());
    };
    let adjacent =
        borders().ok_or_else(|| SystemError::Failed("the map does not decode".to_owned()))?;
    let books = Books {
        countries,
        provinces: ctx.table::<ProvinceTable>()?,
        armies: ctx.table::<ArmyTable>()?,
        opinions: ctx.table::<OpinionTable>()?,
        processes: ctx.table::<ProcessTable>()?,
        cooldowns: ctx.table::<CooldownTable>()?,
    };
    let knowledge = CountryKnowledge::new(id, adjacent, ctx.resource::<MapRoutes>()?, books)
        .with_economy(
            ctx.resource::<MarketMap>()?,
            ctx.table::<MarketGoodTable>()?,
            ctx.table::<WorkplaceTable>()?,
        );
    let view = ActorView::new(ctx, Observer::new::<CountryTable>(id), &knowledge);
    let truth = WorldData(ctx);
    let turn = Turn::new(ctx, &view, &truth, profile)?.with_limits(LIMITS);
    if strategic {
        let mut game = Ambition {
            me: id,
            neighbours: knowledge
                .neighbours()
                .map(|row| CountryId::new(row, 0))
                .collect(),
        };
        strategy(&turn, &mut game, work, out)?;
    } else {
        operation(&turn, &mut Government::new(id), work, out)?;
    }
    Ok(())
}

/// `ai.strategy`: the goals of one country.
pub fn plan(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, work, out, true)
}

/// `ai`: what one country does this month.
pub fn think(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, work, out, false)
}
