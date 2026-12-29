//! The metrics of an experiment compiled against a world, and their values at a
//! tick boundary.
//!
//! An expression is compiled by the compiler `query --where` uses, with the
//! metric's table as its scope, and evaluated by the same evaluator. The table
//! is one of the game's world or the [`engine`] table of the counters.

use parva_det::Fx;
use parva_rules::{Ctx, Moment, Program, Ty, compile_as, compile_condition};
use parva_sim::{Sim, World};

use super::engine;
use super::experiment::{Document, Fold};
use crate::cmd::cells::{WorldData, rule_schema};
use crate::output::CliError;

struct Compiled {
    id: String,
    table: String,
    /// Whether the table is the [`engine`] table.
    of_engine: bool,
    fold: Fold,
    filter: Option<Program>,
    value: Option<Program>,
}

/// The compiled metrics of an experiment.
pub(crate) struct Sampler {
    metrics: Vec<Compiled>,
}

/// The value of one metric at one moment.
pub(crate) struct Sample<'a> {
    /// The metric.
    pub(crate) id: &'a str,
    /// Its value; `None` when `mean`, `min` or `max` had no row.
    pub(crate) value: Option<Fx>,
    /// Whether the sum did not fit and was saturated.
    pub(crate) saturated: bool,
}

impl Sampler {
    /// Compiles the metrics of `document` against the tables of the world of
    /// `sim` and the [`engine`] table.
    pub(crate) fn compile(document: &Document, sim: &Sim) -> Result<Sampler, CliError> {
        let game = sim.world();
        let counted = engine::world(sim)?;
        let metrics = document
            .experiment
            .metrics
            .iter()
            .zip(&document.places)
            .map(|(metric, place)| {
                let of_engine = engine::is_meant(game, &metric.table);
                let world = if of_engine { &counted } else { game };
                if world.any_table(&metric.table).is_none() {
                    let mut tables: Vec<&str> = game.table_names().collect();
                    if game.any_table(engine::TABLE).is_none() {
                        tables.push(engine::TABLE);
                    }
                    return Err(document.error(
                        place.table,
                        &format!(
                            "the game has no table `{}`; its tables are {}",
                            metric.table,
                            tables.join(", ")
                        ),
                    ));
                }
                let schema = rule_schema(world, Some(&metric.table))?;
                if schema.scope_index(&metric.table) != Some(0) {
                    return Err(document.error(
                        place.table,
                        &format!(
                            "table `{}` has a name the rule language cannot use as a scope",
                            metric.table
                        ),
                    ));
                }
                let filter = match (&metric.filter, place.filter) {
                    (Some(source), Some(at)) => Some(
                        compile_condition(source, &schema)
                            .map_err(|error| document.expression_error(at, source, &error))?,
                    ),
                    _ => None,
                };
                let value = match (&metric.value, place.value) {
                    (Some(source), Some(at)) => Some(
                        compile_as(source, &schema, Ty::Fx)
                            .map_err(|error| document.expression_error(at, source, &error))?,
                    ),
                    _ => None,
                };
                Ok(Compiled {
                    id: metric.id.clone(),
                    table: metric.table.clone(),
                    of_engine,
                    fold: metric.fold,
                    filter,
                    value,
                })
            })
            .collect::<Result<Vec<_>, CliError>>()?;
        Ok(Sampler { metrics })
    }

    /// The ids of the metrics.
    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.metrics.iter().map(|metric| metric.id.as_str())
    }

    /// The value of every metric in the state of `sim`.
    ///
    /// # Errors
    ///
    /// `internal` when the [`engine`] table cannot be made.
    pub(crate) fn sample<'a>(&'a self, sim: &Sim) -> Result<Vec<Sample<'a>>, CliError> {
        let world = sim.world();
        let tick = world.tick();
        let moment = sim.date().map_or_else(
            |_| Moment {
                tick,
                ..Moment::default()
            },
            |date| Moment {
                tick,
                year: date.year,
                month: date.month,
                day: date.day,
            },
        );
        let data = WorldData::new(world, moment);
        let counted = self
            .metrics
            .iter()
            .any(|metric| metric.of_engine)
            .then(|| engine::world(sim))
            .transpose()?;
        let counters = counted
            .as_ref()
            .map(|world| (world, WorldData::new(world, moment)));
        Ok(self
            .metrics
            .iter()
            .map(|metric| match &counters {
                Some((world, data)) if metric.of_engine => metric.fold_rows(world, data),
                _ => metric.fold_rows(world, &data),
            })
            .collect())
    }
}

impl Compiled {
    fn fold_rows(&self, world: &World, data: &WorldData<'_>) -> Sample<'_> {
        let slots = world
            .any_table(&self.table)
            .map(|table| table.live_slot_list())
            .unwrap_or_default();
        let mut count = 0i64;
        // Wide enough for any number of rows of any values.
        let mut sum = 0i128;
        let mut least: Option<Fx> = None;
        let mut greatest: Option<Fx> = None;
        for (slot, _) in slots {
            let scopes = [Some(slot)];
            let ctx = Ctx::new(data, &scopes);
            if self
                .filter
                .as_ref()
                .is_some_and(|filter| !filter.eval_bool(&ctx))
            {
                continue;
            }
            count += 1;
            if let Some(program) = &self.value {
                let value = program.eval_fx(&ctx);
                sum += i128::from(value.raw());
                least = Some(least.map_or(value, |least| least.min(value)));
                greatest = Some(greatest.map_or(value, |greatest| greatest.max(value)));
            }
        }
        let fitted = i64::try_from(sum).ok();
        let (value, saturated) = match self.fold {
            Fold::Count => (Some(Fx::from_int(count)), false),
            Fold::Sum => (
                Some(Fx::from_raw(fitted.unwrap_or(if sum < 0 {
                    i64::MIN
                } else {
                    i64::MAX
                }))),
                fitted.is_none(),
            ),
            // The mean of values that fit fits, however large their sum.
            Fold::Mean => (
                (count > 0)
                    .then(|| i64::try_from(sum / i128::from(count)).ok())
                    .flatten()
                    .map(Fx::from_raw),
                false,
            ),
            Fold::Min => (least, false),
            Fold::Max => (greatest, false),
        };
        Sample {
            id: &self.id,
            value,
            saturated,
        }
    }
}
