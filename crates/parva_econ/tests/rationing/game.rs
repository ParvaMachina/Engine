//! The rules of the rationing game: a world without money, where every head
//! holds a ration card for a fixed quota and a central plan moves the supplies.
//!
//! Four districts hang on a railway and a canal. Nothing is bought or sold: the
//! works run as far as their crews and inputs allow, the plan ships what a
//! district has beyond its needs to those that lack it, over several stops, and
//! each district hands out what it holds in proportion to the cards. Hunger
//! raises deaths and sends people to better supplied districts.
//!
//! The game keeps the state in its own tables, computes with `parva_econ` and
//! `parva_map::flow`, and books every change in the ledger of `parva_sim`.

use std::fmt::Display;

use parva_econ::basket::Basket;
use parva_econ::population::{change, employ, migrate};
use parva_econ::recipe::Recipe;
use parva_econ::share::{fill, meet, portions_at};
use parva_econ::{Fx, GoodAmount};
use parva_map::{FlowBudget, FlowEdge, FlowNetwork, Shipment, allocate};
use parva_sim::ledger::{self, access, post, post_batch};
use parva_sim::{
    Access, ApplyCtx, Batch, Ledger, Party, Reason, Schedule, Sim, SimBuilder, SystemError,
    SystemSpec, Table, UniformCalendar, Unit, World,
};
use std::sync::Arc;

pub const DAYS_PER_MONTH: u64 = 30;
pub const MONTHS_PER_YEAR: u64 = 12;

pub const BREAD: usize = 0;
pub const COAL: usize = 1;
pub const GRAIN: usize = 2;
pub const GOODS: usize = 3;

pub const FARM: usize = 0;
pub const COLLIERY: usize = 1;
pub const MILL: usize = 2;
pub const DISTRICTS: usize = 4;

pub const DEPENDENT: usize = 0;
pub const WORKER: usize = 1;
pub const CLASSES: usize = 2;

/// Heads at the start, by district and class.
const HEADS: [[i64; CLASSES]; DISTRICTS] = [[100, 200], [50, 100], [100, 150], [200, 200]];

/// The node of each district. The other nodes are stops on the way: a junction
/// (2), a depot (3) and a canal lock (6).
const NODE: [u32; DISTRICTS] = [0, 1, 4, 5];
const NODES: u32 = 7;

/// Lines usable both ways: ends, capacity per month and cost. The rail between
/// the junction and the mill is too narrow for all that the mill needs; the rest
/// takes the dearer canal.
const LINES: [(u32, u32, i64, u64); 7] = [
    (0, 2, 1500, 1),
    (1, 2, 600, 1),
    (2, 3, 900, 1),
    (3, 4, 900, 1),
    (2, 6, 500, 2),
    (6, 4, 500, 2),
    (4, 5, 700, 1),
];

pub const MADE: Reason = Reason::new("made");
pub const USED: Reason = Reason::new("used");
pub const SHIPPED: Reason = Reason::new("shipped");
pub const RATIONED: Reason = Reason::new("rationed");
pub const SPOILED: Reason = Reason::new("spoiled");
pub const BORN: Reason = Reason::new("born");
pub const DIED: Reason = Reason::new("died");
pub const MOVED: Reason = Reason::new("moved");

/// What a district holds of one good.
#[derive(Table)]
#[table(name = "store", id = StoreId, kind = Static)]
pub struct Store {
    pub good: u32,
    #[balance(unit_by = "good", lines)]
    pub held: Fx,
}

/// The people of one class in one district.
#[derive(Table)]
#[table(name = "household", id = HouseholdId, kind = Static)]
pub struct Household {
    #[balance(unit = "person", lines)]
    pub heads: Fx,
    /// The share of its card that was handed out last month.
    pub met: Fx,
}

/// What the plan has shipped, in one row.
#[derive(Table)]
#[table(name = "dispatch", id = DispatchId, kind = Static)]
pub struct Dispatch {
    /// What the routes of this month carry.
    pub carried: Fx,
    /// What this month's lines could not carry.
    pub unmet: Fx,
    /// Carried over routes of at least two lines, since the start.
    pub multi_stop: Fx,
    /// Lines of the longest route used.
    pub longest: u32,
    /// Shipments that had to take more than one route.
    pub split: u32,
}

pub fn store_id(district: usize, good: usize) -> StoreId {
    StoreId::new(u32::try_from(district * GOODS + good).unwrap(), 0)
}

pub fn household_id(district: usize, class: usize) -> HouseholdId {
    HouseholdId::new(u32::try_from(district * CLASSES + class).unwrap(), 0)
}

pub fn dispatch_id() -> DispatchId {
    DispatchId::new(0, 0)
}

pub fn good_unit(good: usize) -> Unit {
    Unit::member("good", u32::try_from(good).unwrap())
}

fn item(good: usize, amount: Fx) -> GoodAmount {
    GoodAmount { good, amount }
}

/// The monthly card of one head of a class. A game without money has no prices:
/// the basket is what a head is entitled to.
pub fn card(class: usize) -> Basket {
    let (bread, coal) = match class {
        DEPENDENT => (Fx::from_ratio(8, 10), Fx::from_ratio(2, 10)),
        _ => (Fx::from_ratio(12, 10), Fx::from_ratio(3, 10)),
    };
    Basket::new(vec![item(BREAD, bread), item(COAL, coal)]).unwrap()
}

/// The one works of a district: what it does, how often a month with a full crew
/// and how large that crew is. The capital has none.
fn works(district: usize) -> Option<(Recipe, Fx, Fx)> {
    let (inputs, outputs, capacity, crew) = match district {
        FARM => (vec![], vec![item(GRAIN, Fx::from_int(10))], 125, 150),
        COLLIERY => (vec![], vec![item(COAL, Fx::from_int(5))], 90, 80),
        MILL => (
            vec![item(GRAIN, Fx::from_int(10)), item(COAL, Fx::ONE)],
            vec![item(BREAD, Fx::from_int(11))],
            120,
            120,
        ),
        _ => return None,
    };
    Some((
        Recipe::new(inputs, outputs).unwrap(),
        Fx::from_int(capacity),
        Fx::from_int(crew),
    ))
}

/// What a district is to hold after shipping: the cards of its people and the
/// inputs of its works at full capacity.
fn needs(district: usize, heads: &[Fx; CLASSES]) -> Result<[Fx; GOODS], SystemError> {
    let mut needs = [Fx::ZERO; GOODS];
    for (class, heads) in heads.iter().enumerate() {
        card(class).add_demand(*heads, &mut needs).map_err(failed)?;
    }
    if let Some((recipe, capacity, _)) = works(district) {
        for input in recipe.inputs() {
            needs[input.good] += input.amount * capacity;
        }
    }
    Ok(needs)
}

fn network() -> Result<FlowNetwork, SystemError> {
    let edges = LINES
        .iter()
        .flat_map(|&(a, b, capacity, cost)| {
            [(a, b), (b, a)].map(|(from, to)| FlowEdge {
                from,
                to,
                capacity: Fx::from_int(capacity),
                cost,
            })
        })
        .collect();
    FlowNetwork::new(NODES, edges).map_err(failed)
}

fn failed(error: impl Display) -> SystemError {
    SystemError::Failed(error.to_string())
}

fn store_party(district: usize, good: usize) -> Party {
    Party::Cell(StoreTable::held_cell(store_id(district, good)))
}

fn stocks(ctx: &ApplyCtx<'_>, district: usize) -> Result<[Fx; GOODS], SystemError> {
    let table = ctx.table::<StoreTable>()?;
    Ok(std::array::from_fn(|good| {
        table.get_held(store_id(district, good)).unwrap()
    }))
}

fn heads(ctx: &ApplyCtx<'_>, district: usize) -> Result<[Fx; CLASSES], SystemError> {
    let table = ctx.table::<HouseholdTable>()?;
    Ok(std::array::from_fn(|class| {
        table.get_heads(household_id(district, class)).unwrap()
    }))
}

/// The crews are filled from the workers of the district, and the works run as
/// far as the crew and the stock allow.
fn produce(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    for district in 0..DISTRICTS {
        let Some((recipe, capacity, crew)) = works(district) else {
            continue;
        };
        let workers = heads(ctx, district)?[WORKER];
        let staffed = employ(&[workers], &[crew]).map_err(failed)?.filled[0];
        let stock = stocks(ctx, district)?;
        let run = recipe
            .run(capacity * staffed / crew, &stock)
            .map_err(failed)?;
        let mut batch = Batch::new();
        for used in run.used() {
            let cell = StoreTable::held_cell(store_id(district, used.good));
            batch.take(cell, used.amount, USED);
            batch.give_external(good_unit(used.good), used.amount, USED);
        }
        for made in run.made() {
            let cell = StoreTable::held_cell(store_id(district, made.good));
            batch.take_external(good_unit(made.good), made.amount, MADE);
            batch.give(cell, made.amount, MADE);
        }
        post_batch(ctx, &batch)?;
    }
    Ok(())
}

/// The plan: what a district holds beyond its needs goes to those short of it,
/// bread first, then coal, then grain, as far as the lines carry.
fn ship(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let mut stock = [[Fx::ZERO; GOODS]; DISTRICTS];
    let mut need = [[Fx::ZERO; GOODS]; DISTRICTS];
    for district in 0..DISTRICTS {
        stock[district] = stocks(ctx, district)?;
        need[district] = needs(district, &heads(ctx, district)?)?;
    }
    let mut shipments = Vec::new();
    // Sender, receiver and good of each shipment.
    let mut cargo = Vec::new();
    for good in [BREAD, COAL, GRAIN] {
        let spare: Vec<Fx> = (0..DISTRICTS)
            .map(|d| (stock[d][good] - need[d][good]).max(Fx::ZERO))
            .collect();
        let short: Vec<Fx> = (0..DISTRICTS)
            .map(|d| (need[d][good] - stock[d][good]).max(Fx::ZERO))
            .collect();
        let matched = meet(&spare, &short).map_err(failed)?;
        // Both sides add up to the same: pair them in district order.
        let (mut send, mut receive) = (matched.first, matched.second);
        let (mut from, mut to) = (0, 0);
        while from < DISTRICTS && to < DISTRICTS {
            let amount = send[from].min(receive[to]);
            if amount > Fx::ZERO {
                shipments.push(Shipment::new(NODE[from], NODE[to], amount));
                cargo.push((from, to, good));
            }
            send[from] -= amount;
            receive[to] -= amount;
            if send[from] == Fx::ZERO {
                from += 1;
            } else {
                to += 1;
            }
        }
    }

    let plan = allocate(&network()?, &shipments, FlowBudget::UNLIMITED).map_err(failed)?;
    for ((shipment, unmet), &(from, to, good)) in shipments.iter().zip(&plan.unmet).zip(&cargo) {
        post(
            ctx,
            store_party(from, good),
            store_party(to, good),
            shipment.amount - *unmet,
            SHIPPED,
        )?;
    }

    let carried: Fx = plan.routes.iter().map(|route| route.amount).sum();
    let unmet: Fx = plan.unmet.iter().sum();
    let record = ctx.table_mut::<DispatchTable>()?;
    let id = dispatch_id();
    let mut multi_stop = record.get_multi_stop(id).unwrap();
    let mut longest = record.get_longest(id).unwrap();
    for route in &plan.routes {
        if route.edges.len() >= 2 {
            multi_stop += route.amount;
        }
        longest = longest.max(u32::try_from(route.edges.len()).unwrap());
    }
    // The routes of one shipment follow each other.
    let split = plan
        .routes
        .chunk_by(|a, b| a.shipment == b.shipment)
        .filter(|routes| routes.len() > 1)
        .count();
    let split = record.get_split(id).unwrap() + u32::try_from(split).unwrap();
    record.set_carried(id, carried);
    record.set_unmet(id, unmet);
    record.set_multi_stop(id, multi_stop);
    record.set_longest(id, longest);
    record.set_split(id, split);
    Ok(())
}

/// Each district hands out what it holds against the cards, the same share of
/// every card when there is not enough.
fn ration(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    for district in 0..DISTRICTS {
        let heads = heads(ctx, district)?;
        let stock = stocks(ctx, district)?;
        let mut claims = [[Fx::ZERO; GOODS]; CLASSES];
        for class in 0..CLASSES {
            card(class)
                .add_demand(heads[class], &mut claims[class])
                .map_err(failed)?;
        }
        // The share of each claim that is served.
        let mut served = [[Fx::ONE; GOODS]; CLASSES];
        for good in 0..GOODS {
            let of_good: [Fx; CLASSES] = std::array::from_fn(|class| claims[class][good]);
            let handed = fill(stock[good], &of_good).map_err(failed)?;
            for class in 0..CLASSES {
                if of_good[class] > Fx::ZERO {
                    served[class][good] = handed.parts[class] / of_good[class];
                }
            }
            post(
                ctx,
                store_party(district, good),
                Party::External,
                handed.total,
                RATIONED,
            )?;
        }
        for (class, served) in served.iter().enumerate() {
            // No prices: every good of the card weighs by its amount.
            let delivery = card(class)
                .delivered(&[Fx::ONE; GOODS], served)
                .map_err(failed)?;
            ctx.table_mut::<HouseholdTable>()?
                .set_met(household_id(district, class), delivery.met);
        }
    }
    Ok(())
}

/// A part of what is left in every store is lost.
fn spoil(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let rates = [
        (BREAD, Fx::from_ratio(1, 10)),
        (GRAIN, Fx::from_ratio(2, 100)),
    ];
    for (good, rate) in rates {
        let mut held = [Fx::ZERO; DISTRICTS];
        for (district, held) in held.iter_mut().enumerate() {
            *held = stocks(ctx, district)?[good];
        }
        let lost = portions_at(&held, rate).map_err(failed)?;
        for (district, part) in lost.parts.into_iter().enumerate() {
            post(
                ctx,
                store_party(district, good),
                Party::External,
                part,
                SPOILED,
            )?;
        }
    }
    Ok(())
}

/// Births and deaths by how well each household was served, then the hungry
/// move, class by class, towards the better served.
fn people(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let rows: Vec<(usize, usize)> = (0..DISTRICTS)
        .flat_map(|district| (0..CLASSES).map(move |class| (district, class)))
        .collect();
    let cell = |(district, class): (usize, usize)| {
        HouseholdTable::heads_cell(household_id(district, class))
    };
    let table = ctx.table::<HouseholdTable>()?;
    let mut sizes = Vec::with_capacity(rows.len());
    let mut met = Vec::with_capacity(rows.len());
    for &(district, class) in &rows {
        sizes.push(table.get_heads(household_id(district, class)).unwrap());
        met.push(table.get_met(household_id(district, class)).unwrap());
    }
    let births: Vec<Fx> = met
        .iter()
        .map(|met| Fx::from_ratio(4, 1000) * *met)
        .collect();
    let deaths: Vec<Fx> = met
        .iter()
        .map(|met| Fx::from_ratio(2, 1000) + (Fx::ONE - *met) * Fx::from_ratio(3, 100))
        .collect();
    let step = change(&sizes, &births, &deaths).map_err(failed)?;
    let person = Unit::named("person");
    let mut batch = Batch::new();
    for (at, &row) in rows.iter().enumerate() {
        batch.take_external(person, step.born[at], BORN);
        batch.give(cell(row), step.born[at], BORN);
        batch.take(cell(row), step.died[at], DIED);
        batch.give_external(person, step.died[at], DIED);
    }
    post_batch(ctx, &batch)?;

    for class in 0..CLASSES {
        let table = ctx.table::<HouseholdTable>()?;
        let ids: [_; DISTRICTS] = std::array::from_fn(|district| household_id(district, class));
        let sizes = ids.map(|id| table.get_heads(id).unwrap());
        let pulls = ids.map(|id| table.get_met(id).unwrap());
        let leaving = pulls.map(|met| (Fx::ONE - met) * Fx::from_ratio(5, 100));
        let moves = migrate(&sizes, &leaving, &pulls).map_err(failed)?;
        let mut batch = Batch::new();
        for (district, id) in ids.into_iter().enumerate() {
            batch.take(HouseholdTable::heads_cell(id), moves.left[district], MOVED);
            batch.give(
                HouseholdTable::heads_cell(id),
                moves.arrived[district],
                MOVED,
            );
        }
        post_batch(ctx, &batch)?;
    }
    Ok(())
}

fn month(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    produce(ctx)?;
    ship(ctx)?;
    ration(ctx)?;
    spoil(ctx)?;
    people(ctx)
}

pub fn books() -> Ledger {
    Ledger::new()
        .table::<StoreTable>()
        .table::<HouseholdTable>()
}

/// Every district starts with one month of its needs in store.
fn world() -> World {
    let mut households = HouseholdTable::new();
    let mut stores = StoreTable::new();
    for (district, heads) in HEADS.iter().enumerate() {
        let heads = heads.map(Fx::from_int);
        for heads in heads {
            households
                .insert(Household {
                    heads,
                    met: Fx::ONE,
                })
                .unwrap();
        }
        let needs = needs(district, &heads).unwrap();
        for (good, held) in needs.into_iter().enumerate() {
            stores
                .insert(Store {
                    good: u32::try_from(good).unwrap(),
                    held,
                })
                .unwrap();
        }
    }
    let mut dispatch = DispatchTable::new();
    dispatch
        .insert(Dispatch {
            carried: Fx::ZERO,
            unmet: Fx::ZERO,
            multi_stop: Fx::ZERO,
            longest: 0,
            split: 0,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(households).unwrap();
    world.insert(stores).unwrap();
    world.insert(dispatch).unwrap();
    ledger::add_tables(&mut world).unwrap();
    books().open(&mut world).unwrap();
    world
}

pub fn sim() -> Sim {
    let calendar = UniformCalendar::new(
        u8::try_from(MONTHS_PER_YEAR).unwrap(),
        u8::try_from(DAYS_PER_MONTH).unwrap(),
    )
    .unwrap();
    let mut builder = SimBuilder::new(Arc::new(calendar));
    let writes = Access::new()
        .write::<StoreTable>()
        .write::<HouseholdTable>()
        .write::<DispatchTable>();
    builder
        .add_system(SystemSpec::exclusive(
            "rationing",
            Schedule::monthly(),
            access(writes),
            month,
        ))
        .unwrap();
    builder.add_ledger(books());
    builder.build(world()).unwrap()
}
