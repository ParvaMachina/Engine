//! `query`: the rows of a table that satisfy a rule-language condition.
//!
//! The condition (`--where`) is written in the rule language of ADR-016, with
//! the table as its scope: `--table country --where 'country.treasury < 100 and
//! country.capital.development > 3'`. It is compiled against the tables of the
//! world, so a mistake is reported at its position (`query.invalid_expression`),
//! and it is evaluated by the same evaluator rules run on. Without `--where` the
//! rows come straight from the storage layer's [`World::query`].
//!
//! `--table engine` reads the counters of the simulation a replay was played
//! in, as one row of what the engine counted; a save has no simulation and none.
//!
//! Rows are returned in slot order unless `--order-by` says otherwise; equal
//! keys keep slot order, so the answer never depends on the sort. `matched`
//! counts every row that satisfies the condition, `returned` the ones listed.

use std::cmp::Ordering;

use clap::Args;
use parva_rules::{Ctx, Moment, compile_condition};
use parva_sim::{
    AnyTable, DEFAULT_QUERY_LIMIT, Dir, MAX_QUERY_LIMIT, Query, QueryError, ValueKind, World,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::cells::{CellOut, WorldData, rule_schema};
use super::state::{Observers, State, StateArgs, StateInfo, needs_replay};
use crate::codes;
use crate::game::Game;
use crate::lab::engine;
use crate::output::{CliError, Done, Render};

/// Arguments of `query`.
#[derive(Args, Clone, Debug)]
pub struct QueryArgs {
    /// The state to query.
    #[command(flatten)]
    pub state: StateArgs,
    /// The table to read.
    #[arg(long, value_name = "NAME")]
    pub table: String,
    /// A rule-language condition a row must satisfy; the table is its scope.
    #[arg(long = "where", value_name = "EXPR")]
    pub filter: Option<String>,
    /// The columns to return, comma separated (default: every column).
    #[arg(long, value_delimiter = ',', value_name = "COLUMNS")]
    pub select: Vec<String>,
    /// Sort by a column: `COLUMN` or `COLUMN:desc` (`:asc` is the default).
    #[arg(long, value_name = "COLUMN[:desc]")]
    pub order_by: Option<String>,
    /// Most rows to return (at most 1000000).
    #[arg(
        long,
        default_value_t = DEFAULT_QUERY_LIMIT,
        value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_QUERY_LIMIT))
    )]
    pub limit: u32,
}

/// A row of the answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RowOut {
    /// Slot of the row.
    pub index: u32,
    /// Generation of the slot; `index:generation` is the row's id.
    pub generation: u32,
    /// The selected cells, in the order of `columns`.
    pub cells: Vec<CellOut>,
}

/// Result of `query`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct QueryOut {
    /// What was queried.
    pub state: StateInfo,
    /// The table.
    pub table: String,
    /// The condition, as given.
    pub filter: Option<String>,
    /// The returned columns.
    pub columns: Vec<String>,
    /// Rows that satisfy the condition (the rows listed may be fewer: the limit).
    pub matched: u64,
    /// Rows listed.
    pub returned: u64,
    /// The rows.
    pub rows: Vec<RowOut>,
}

impl Render for QueryOut {
    fn text(&self) -> String {
        let mut text = format!(
            "{}: {} of {} row(s) of {} at tick {}\nrow\t{}",
            self.state.file,
            self.returned,
            self.matched,
            self.table,
            self.state.tick,
            self.columns.join("\t")
        );
        for row in &self.rows {
            let cells: Vec<String> = row.cells.iter().map(CellOut::text).collect();
            text.push_str(&format!(
                "\n{}:{}\t{}",
                row.index,
                row.generation,
                cells.join("\t")
            ));
        }
        text
    }
}

/// `column` or `column:desc`.
fn parse_order(text: &str) -> Result<(String, Dir), CliError> {
    let (column, dir) = match text.rsplit_once(':') {
        Some((column, "desc")) => (column, Dir::Desc),
        Some((column, "asc")) => (column, Dir::Asc),
        _ => (text, Dir::Asc),
    };
    if column.is_empty() {
        return Err(CliError::new(
            codes::USAGE_INVALID,
            "--order-by names no column".to_owned(),
        ));
    }
    Ok((column.to_owned(), dir))
}

/// The error for a query the world refuses.
pub(crate) fn rejected(error: &QueryError) -> CliError {
    CliError::new(codes::QUERY_REJECTED, error.to_string())
}

/// The error for an expression the rule language refuses, with where it is.
pub(crate) fn expression_error(what: &str, source: &str, error: &parva_rules::Error) -> CliError {
    let (line, column) = error.position(source);
    CliError::new(
        codes::QUERY_EXPRESSION,
        format!("{what}: {}", error.render(source)),
    )
    .with_details(serde_json::json!({
        "rule_code": error.kind.code(),
        "message": error.message,
        "line": line,
        "column": column,
    }))
}

/// Runs `query`.
pub fn run(game: &dyn Game, args: &QueryArgs) -> Done<QueryOut> {
    match execute(game, args) {
        Ok(result) => Done::ok(result),
        Err(error) => Done::failed(error),
    }
}

fn execute(game: &dyn Game, args: &QueryArgs) -> Result<QueryOut, CliError> {
    let state = State::load(game, &args.state, Observers::default())?;
    let order = args.order_by.as_deref().map(parse_order).transpose()?;
    let counted;
    let world = if engine::is_meant(state.world(), &args.table) {
        let sim = state
            .sim()
            .ok_or_else(|| needs_replay(&state, "--table engine"))?;
        counted = engine::world(sim)?;
        &counted
    } else {
        state.world()
    };
    let table = world
        .any_table(&args.table)
        .ok_or_else(|| rejected(&QueryError::UnknownTable(args.table.clone())))?;

    let (columns, matched, rows) = match &args.filter {
        None => storage_query(world, args, order)?,
        Some(source) => filtered_query(world, state.moment(), table, source, args, order)?,
    };
    Ok(QueryOut {
        state: state.info(),
        table: args.table.clone(),
        filter: args.filter.clone(),
        columns,
        matched,
        returned: rows.len() as u64,
        rows,
    })
}

type Answer = (Vec<String>, u64, Vec<RowOut>);

/// The rows straight from [`World::query`].
fn storage_query(
    world: &World,
    args: &QueryArgs,
    order: Option<(String, Dir)>,
) -> Result<Answer, CliError> {
    let mut query = Query::new(args.table.clone())
        .select(args.select.clone())
        .limit(args.limit);
    if let Some((column, dir)) = order {
        query = query.order_by(column, dir);
    }
    let result = world.query(&query).map_err(|error| rejected(&error))?;
    Ok((
        result
            .columns
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        result.matched,
        result
            .rows
            .iter()
            .map(|row| RowOut {
                index: row.index,
                generation: row.generation,
                cells: row.cells.iter().map(CellOut::of).collect(),
            })
            .collect(),
    ))
}

/// The rows that satisfy a rule-language condition.
fn filtered_query(
    world: &World,
    moment: Moment,
    table: &dyn AnyTable,
    source: &str,
    args: &QueryArgs,
    order: Option<(String, Dir)>,
) -> Result<Answer, CliError> {
    let meta = table.meta();
    let schema = rule_schema(world, Some(&args.table))?;
    if schema.scope_index(&args.table) != Some(0) {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!(
                "table `{}` has a name the rule language cannot use as a scope, so it cannot be filtered with --where",
                args.table
            ),
        ));
    }
    let program = compile_condition(source, &schema)
        .map_err(|error| expression_error("--where", source, &error))?;

    let column_of = |name: &str| {
        let unknown = || {
            rejected(&QueryError::UnknownColumn {
                table: args.table.clone(),
                column: name.to_owned(),
            })
        };
        let column_meta = meta.column(name).ok_or_else(unknown)?;
        let cells = table.column_by_name(name).ok_or_else(unknown)?;
        Ok::<_, CliError>((column_meta, cells))
    };
    let selected = if args.select.is_empty() {
        meta.columns
            .iter()
            .map(|column| column_of(column.name))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        args.select
            .iter()
            .map(|name| column_of(name))
            .collect::<Result<Vec<_>, _>>()?
    };
    let order = match order {
        Some((name, dir)) => {
            let (column_meta, cells) = column_of(&name)?;
            if ValueKind::of_column(column_meta) == Some(ValueKind::Series) {
                return Err(rejected(&QueryError::NotComparable { column: name }));
            }
            Some((cells, dir))
        }
        None => None,
    };

    let data = WorldData::new(world, moment);
    let mut matches = Vec::new();
    for (slot, generation) in table.live_slot_list() {
        let scopes = [Some(slot)];
        if program.eval_bool(&Ctx::new(&data, &scopes)) {
            let key = order
                .as_ref()
                .and_then(|(cells, _)| cells.cell_value(slot as usize));
            matches.push((slot, generation, key));
        }
    }
    let matched = matches.len() as u64;
    if let Some((_, dir)) = &order {
        matches.sort_by(|a, b| {
            let ordering = match (&a.2, &b.2) {
                (Some(a), Some(b)) => a.compare(b).unwrap_or(Ordering::Equal),
                _ => Ordering::Equal,
            };
            let ordering = match dir {
                Dir::Asc => ordering,
                Dir::Desc => ordering.reverse(),
            };
            ordering.then(a.0.cmp(&b.0))
        });
    }
    let rows = matches
        .into_iter()
        .take(args.limit as usize)
        .map(|(slot, generation, _)| RowOut {
            index: slot,
            generation,
            cells: selected
                .iter()
                .filter_map(|(_, cells)| cells.cell_value(slot as usize))
                .map(|cell| CellOut::of(&cell))
                .collect(),
        })
        .collect();
    Ok((
        selected
            .iter()
            .map(|(meta, _)| meta.name.to_owned())
            .collect(),
        matched,
        rows,
    ))
}
