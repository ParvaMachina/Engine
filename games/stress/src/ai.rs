//! The `ai` load: every actor is played by [`parva_ai`]. It models nothing; it exists to make
//! the framework do, for every actor, what a game would have it do.
//!
//! - `ai.strategy`, every 90 days and spread over the actors: the goals are contesting the
//!   actors that hold land next to its own.
//! - `ai`, monthly and spread over the actors: it offers developing its own provinces and
//!   claiming the ones next to them, scored by the `ai_profile` of the content, and gives up
//!   to five orders. Both systems start a day late, so that neither runs on the first of a
//!   month, the heaviest tick.
//!
//! With the `knowledge` load an actor reads what it holds as it is and everything else as old
//! news (`Realm`); without it, it reads the world as it is (`Omniscient`).

use std::collections::BTreeSet;

use parva_ai::{
    ActionKind, ActionOffer, ActionOffers, Budget, Choice, Confirm, FeatureTable, Goal, GoalKind,
    GoalOffer, GoalOffers, Operator, Profiles, Strategist, Turn, Vocabulary, access, operation,
    strategy,
};
use parva_cli::BoxError;
use parva_det::Fx;
use parva_det::rng::RngStream;
use parva_map::{MapGraph, TravelMatrix};
use parva_rules::{ColumnRef, DataSource, Moment, Value};
use parva_sim::{
    Access, ActorView, DecideCtx, EffectSink, KnowledgePolicy, Observer, Reflect, RowId, Schedule,
    SimBuilder, SystemError, SystemSpec, TaggedRow, WorkBudget,
};

use crate::commands::{ClaimProvince, DevelopProvince, issuer_of};
use crate::map::Atlas;
use crate::tables::{
    ActorFrameTable, ActorId, ActorTable, CensusFrameTable, MarketGoodFrameTable,
    ProvinceFrameTable, ProvinceId, ProvinceTable,
};

/// The numbers the game works out for a candidate, read as `sense.<name>`. It is in the rule
/// schema and never in the world.
#[derive(parva_sim::Table)]
#[table(name = "sense", id = SenseId, kind = Static)]
pub struct Sense {
    /// A throw of `0..=99` of the candidate.
    pub noise: Fx,
    /// `1` when the province is held, as far as the actor knows, by an actor it contests.
    pub contested: Fx,
}

/// Index of the goal `contest`.
pub const CONTEST: u32 = 0;
/// Index of the action `develop`.
pub const DEVELOP: u32 = 0;
/// Index of the action `claim`.
pub const CLAIM: u32 = 1;

/// What an actor can pursue and do.
pub const VOCABULARY: Vocabulary = Vocabulary {
    actor_scope: "actor",
    features: Some(FeatureTable {
        scope: "sense",
        table: SenseTable::table_meta,
    }),
    goals: &[GoalKind {
        name: "contest",
        target: Some("rival"),
    }],
    actions: &[
        ActionKind {
            name: "develop",
            target: Some("site"),
            confirm: Confirm::ByCommand,
        },
        ActionKind {
            name: "claim",
            target: Some("site"),
            confirm: Confirm::ByCommand,
        },
    ],
    notes: &[],
};

/// Own provinces offered at most, so that a large realm still looks across its borders
/// within the candidates of a turn.
const DEVELOP_CHOICES: usize = 32;

const PURPOSE_STRATEGY: u32 = 6;
const PURPOSE_OPERATION: u32 = 7;

/// Adds the two systems of the load. With `informed`, actors know the world through the
/// frames of the `knowledge` load, which has to be on.
pub(crate) fn add_systems(
    builder: &mut SimBuilder,
    informed: bool,
    economy: bool,
) -> Result<(), BoxError> {
    let reads = || {
        let base = Access::new()
            .resource::<Atlas>()
            .resource::<Profiles>()
            .read::<ProvinceTable>()
            .read::<ActorTable>();
        let base = if informed {
            base.read::<ProvinceFrameTable>().read::<ActorFrameTable>()
        } else {
            base
        };
        // A view asks for the frames of every observed table of the world.
        access(if informed && economy {
            base.read::<CensusFrameTable>()
                .read::<MarketGoodFrameTable>()
        } else {
            base
        })
    };
    builder
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "ai.strategy",
            Schedule::every(90).staggered().starting_after(1),
            reads(),
            0,
            if informed {
                strategy_row::<true>
            } else {
                strategy_row::<false>
            },
        ))?
        .add_system(SystemSpec::decide_each::<ActorTable>(
            "ai",
            Schedule::monthly().staggered().starting_after(1),
            reads(),
            0,
            if informed {
                operation_row::<true>
            } else {
                operation_row::<false>
            },
        ))?;
    Ok(())
}

/// What an actor knows under the `knowledge` load: its own row and the provinces it holds as
/// they are, capitals and the kinds of provinces because everybody does, and everything else
/// as news that is as old as the way to its capital.
struct Realm<'a> {
    provinces: &'a ProvinceTable,
    actors: &'a ActorTable,
    graph: &'a MapGraph,
    news: &'a TravelMatrix,
}

impl Realm<'_> {
    fn capital(&self, actor: u32) -> Option<u32> {
        self.actors
            .get_capital(ActorId::new(actor, 0))
            .map(RowId::index)
    }
}

impl KnowledgePolicy for Realm<'_> {
    fn owns(&self, observer: Observer, table: &str, row: u32) -> bool {
        table == "province"
            && self
                .provinces
                .get_owner(ProvinceId::new(row, 0))
                .is_some_and(|owner| owner.index() == observer.row)
    }

    fn public(&self, table: &str, column: &str) -> bool {
        matches!((table, column), ("actor", "capital") | ("province", "kind"))
    }

    fn delay(&self, observer: Observer, table: &str, row: u32) -> Option<u32> {
        let home = self.capital(observer.row)?;
        let about = match table {
            "province" => row,
            "actor" => self.capital(row)?,
            _ => return None,
        };
        let provinces = self.graph.provinces();
        let home = provinces.get(usize::try_from(home).ok()?)?.id;
        let about = provinces.get(usize::try_from(about).ok()?)?.id;
        self.news.between(home, about).map(u32::from)
    }
}

/// Without the `knowledge` load: every row is read as it is.
struct Omniscient;

impl KnowledgePolicy for Omniscient {
    fn owns(&self, _: Observer, _: &str, _: u32) -> bool {
        true
    }

    fn delay(&self, _: Observer, _: &str, _: u32) -> Option<u32> {
        Some(0)
    }
}

/// A row id as the rule language sees it: the slot, or no row.
fn row_of<I: RowId>(id: I) -> Value {
    Value::Row((!id.is_none()).then(|| id.index()))
}

/// An unsigned number as a rule value, saturating.
fn number(value: u64) -> Value {
    Value::Fx(whole(value))
}

fn whole(value: u64) -> Fx {
    Fx::from_int(i64::try_from(value).unwrap_or(i64::MAX))
}

/// The state, as the rule language reads it.
struct Truth<'a>(&'a DecideCtx<'a>);

impl DataSource for Truth<'_> {
    fn read(&self, column: ColumnRef, row: u32) -> Option<Value> {
        match column.table {
            "province" => {
                let table = self.0.table::<ProvinceTable>().ok()?;
                let id = ProvinceId::new(row, 0);
                match column.column {
                    "owner" => table.get_owner(id).map(row_of),
                    "kind" => table.get_kind(id).map(|kind| number(u64::from(kind))),
                    "development" => table.get_development(id).map(Value::Fx),
                    "pulses" => table.get_pulses(id).map(|count| number(u64::from(count))),
                    _ => None,
                }
            }
            "actor" => {
                let table = self.0.table::<ActorTable>().ok()?;
                let id = ActorId::new(row, 0);
                match column.column {
                    "capital" => table.get_capital(id).map(row_of),
                    "focus" => table.get_focus(id).map(row_of),
                    "orders" => table.get_orders(id).map(|count| number(u64::from(count))),
                    "route_cost" => table.get_route_cost(id).map(number),
                    "routes_missing" => table
                        .get_routes_missing(id)
                        .map(|count| number(u64::from(count))),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn moment(&self) -> Moment {
        Moment {
            tick: self.0.tick(),
            ..Moment::default()
        }
    }
}

/// A throw of `0..=99`.
fn throw(dice: &mut RngStream) -> Fx {
    whole(dice.next_below(100))
}

/// Offers contesting the actors that hold land next to the actor's.
struct Rivals {
    me: ActorId,
}

impl Strategist for Rivals {
    fn goals(&mut self, turn: &Turn<'_>, offers: &mut GoalOffers<'_>) -> Result<(), SystemError> {
        if !offers.wants(CONTEST) {
            return Ok(());
        }
        let view = turn.view();
        let map = view.resource::<Atlas>()?.map();
        let mut rivals = BTreeSet::new();
        'walk: for province in view.owned_by(ProvinceTable::BY_OWNER, self.me)? {
            for next in map.neighbours(province.index()) {
                if !offers.budget().node(1) {
                    break 'walk;
                }
                let known = view.known(ProvinceTable::OWNER, ProvinceId::new(*next, 0))?;
                if let Some(owner) = known.value()
                    && !owner.is_none()
                    && owner != self.me
                {
                    rivals.insert(owner.index());
                }
            }
        }
        let mut dice = turn.rng(PURPOSE_STRATEGY);
        for rival in rivals {
            let offer = GoalOffer::new(CONTEST)
                .at(TaggedRow::of(ActorId::new(rival, 0)))
                .feature("noise", throw(&mut dice));
            if !offers.offer(offer)? {
                break;
            }
        }
        Ok(())
    }
}

/// Offers what an actor could do this month, and turns the chosen into commands.
struct Steward {
    me: ActorId,
}

impl Operator for Steward {
    fn actions(
        &mut self,
        turn: &Turn<'_>,
        goals: &[Goal],
        offers: &mut ActionOffers<'_>,
    ) -> Result<(), SystemError> {
        let view = turn.view();
        let map = view.resource::<Atlas>()?.map();
        let rivals: BTreeSet<u32> = goals
            .iter()
            .filter_map(|goal| goal.target)
            .filter_map(|target| u32::try_from(target.raw & u64::from(u32::MAX)).ok())
            .collect();
        let own = view.owned_by(ProvinceTable::BY_OWNER, self.me)?;
        let mut dice = turn.rng(PURPOSE_OPERATION);
        for province in own.iter().take(DEVELOP_CHOICES) {
            let offer = ActionOffer::new(DEVELOP)
                .at(TaggedRow::of(*province))
                .feature("noise", throw(&mut dice));
            if !offers.offer(offer)? {
                return Ok(());
            }
        }
        let mut seen = BTreeSet::new();
        for province in &own {
            for next in map.neighbours(province.index()) {
                if !offers.budget().node(1) {
                    return Ok(());
                }
                if !seen.insert(*next) {
                    continue;
                }
                let site = ProvinceId::new(*next, 0);
                let Some(owner) = view.known(ProvinceTable::OWNER, site)?.value() else {
                    continue;
                };
                if owner == self.me {
                    continue;
                }
                let contested = rivals.contains(&owner.index());
                let offer = ActionOffer::new(CLAIM)
                    .at(TaggedRow::of(site))
                    .feature("noise", throw(&mut dice))
                    .feature("contested", whole(u64::from(contested)));
                if !offers.offer(offer)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn order(
        &mut self,
        _: &Turn<'_>,
        choice: &Choice,
        _: &mut Budget,
        out: &mut EffectSink,
    ) -> Result<bool, SystemError> {
        let Some(target) = choice.target else {
            return Ok(false);
        };
        let province = ProvinceId::new(
            (target.raw & u64::from(u32::MAX)) as u32,
            (target.raw >> 32) as u32,
        );
        let actor = self.me;
        match choice.action {
            DEVELOP => out.command(issuer_of(actor), DevelopProvince { actor, province }),
            CLAIM => out.command(issuer_of(actor), ClaimProvince { actor, province }),
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The turn a row system takes for the actor of `row`.
fn turn_of(
    ctx: &DecideCtx<'_>,
    row: u32,
    informed: bool,
    work: &mut WorkBudget,
    out: &mut EffectSink,
    strategic: bool,
) -> Result<(), SystemError> {
    let id = ActorId::new(row, 0);
    let actors = ctx.table::<ActorTable>()?;
    let profiles = ctx.resource::<Profiles>()?;
    let count = u32::try_from(profiles.len()).unwrap_or(u32::MAX);
    let Some(profile) = row.checked_rem(count).and_then(|index| profiles.get(index)) else {
        return Ok(());
    };
    let realm;
    let policy: &dyn KnowledgePolicy = if informed {
        let map = ctx.resource::<Atlas>()?.map();
        realm = Realm {
            provinces: ctx.table::<ProvinceTable>()?,
            actors,
            graph: map.graph(),
            news: map
                .news()
                .ok_or_else(|| SystemError::Failed("the map has no news matrix".to_owned()))?,
        };
        &realm
    } else {
        &Omniscient
    };
    let view = ActorView::new(ctx, Observer::new::<ActorTable>(id), policy);
    let truth = Truth(ctx);
    let turn = Turn::new(ctx, &view, &truth, profile)?;
    if strategic {
        strategy(&turn, &mut Rivals { me: id }, work, out)?;
    } else {
        operation(&turn, &mut Steward { me: id }, work, out)?;
    }
    Ok(())
}

fn strategy_row<const INFORMED: bool>(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, INFORMED, work, out, true)
}

fn operation_row<const INFORMED: bool>(
    ctx: &DecideCtx<'_>,
    row: u32,
    work: &mut WorkBudget,
    out: &mut EffectSink,
) -> Result<(), SystemError> {
    turn_of(ctx, row, INFORMED, work, out, false)
}
