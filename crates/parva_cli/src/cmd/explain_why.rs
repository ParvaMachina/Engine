//! `explain --why` and `explain --postings`: the derivation of a cell, and the
//! ledger entries of a balance.
//!
//! - `--why` asks the game ([`Game::derivation`]) how the value of a cell comes
//!   about. It works on a replay and on a save: a save is loaded with the
//!   content, so that the resources the derivation reads are bound.
//! - `--postings` lists what came into and left one balance in the month of the
//!   state. Postings are not state, so it needs a replay: the month is played
//!   with the causality log on, and the log is read and emptied after every
//!   tick, which keeps a long month within its ring.

use std::collections::BTreeMap;

use parva_save::{Expect, Limits, SaveError, load_save};
use parva_sim::{
    BalanceCell, Fx, MAX_CAUSALITY_CAPACITY, Party, PostingRecord, Sim, Snapshot, Unit, World,
};
use schemars::JsonSchema;
use serde::Serialize;

use super::cells::{CellOut, split_id};
use super::explain::{ExplainOut, Explanation, WriterOut, decided_tick, writer_out};
use super::playback::Player;
use super::query::rejected;
use super::state::{State, StateArgs, needs_replay};
use super::{load_content, read_file, save_error};
use crate::codes;
use crate::game::{Game, SimStart};
use crate::output::CliError;

/// The most entries `--postings` lists; the totals cover every one.
const MAX_ENTRIES: usize = 10_000;
/// The most other sides `--postings` lists for one entry.
const MAX_COUNTERPARTIES: usize = 16;

/// A cell as the command line names it, `TABLE:ROW:COLUMN`.
#[derive(Clone, Debug)]
pub(super) struct CellSpec {
    pub(super) table: String,
    pub(super) row: u32,
    pub(super) column: String,
}

impl CellSpec {
    /// Reads the value of `flag`.
    pub(super) fn parse(flag: &str, text: &str) -> Result<CellSpec, CliError> {
        let usage = || {
            CliError::new(
                codes::USAGE_INVALID,
                format!("{flag} `{text}` is not TABLE:ROW:COLUMN"),
            )
        };
        let mut parts = text.splitn(3, ':');
        let (table, row, column) = match (parts.next(), parts.next(), parts.next()) {
            (Some(table), Some(row), Some(column)) if !column.is_empty() => (table, row, column),
            _ => return Err(usage()),
        };
        Ok(CellSpec {
            table: table.to_owned(),
            row: row.parse().map_err(|_| usage())?,
            column: column.to_owned(),
        })
    }
}

/// A cell that is there.
pub(super) struct FoundCell {
    /// The column's name, as the table declares it.
    pub(super) column: &'static str,
    /// The column's value type.
    pub(super) ty: &'static str,
    /// Generation of the row's slot.
    pub(super) generation: u32,
    /// The value.
    pub(super) value: CellOut,
}

/// Looks `spec` up in `world`.
///
/// # Errors
///
/// `query.rejected` for a table, column or row that is not there.
pub(super) fn find_cell(world: &World, spec: &CellSpec) -> Result<FoundCell, CliError> {
    let (table_name, column, row) = (spec.table.as_str(), spec.column.as_str(), spec.row);
    let table = world
        .any_table(table_name)
        .ok_or_else(|| rejected(&parva_sim::QueryError::UnknownTable(table_name.to_owned())))?;
    let column_meta = table.meta().column(column).ok_or_else(|| {
        rejected(&parva_sim::QueryError::UnknownColumn {
            table: table_name.to_owned(),
            column: column.to_owned(),
        })
    })?;
    let (generation, live) = table.slot_info(row).unwrap_or((0, false));
    if !live {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!("row {row} of `{table_name}` is not a live row"),
        ));
    }
    let value = table
        .column_by_name(column)
        .and_then(|cells| cells.cell_value(row as usize))
        .ok_or_else(|| {
            CliError::new(
                codes::QUERY_REJECTED,
                format!("column `{column}` of `{table_name}` has no cell at row {row}"),
            )
        })?;
    Ok(FoundCell {
        column: column_meta.name,
        ty: column_meta.ty,
        generation,
        value: CellOut::of(&value),
    })
}

/// The derivation of a cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct WhyOut {
    /// The table.
    pub table: String,
    /// Slot of the row.
    pub row: u32,
    /// Generation of the slot.
    pub generation: u32,
    /// The column.
    pub column: String,
    /// The cell's value.
    pub value: CellOut,
    /// How the value comes about, item by item, as the game explains it. Its
    /// root is the value worked out again.
    pub tree: ExplainOut,
}

impl WhyOut {
    pub(super) fn text(&self, tick: u64) -> String {
        let value = self.value.text();
        let mut text = format!(
            "{}[{}].{} = {value} at tick {tick}\n",
            self.table, self.row, self.column
        );
        self.tree.render(0, &mut text);
        if self.tree.value != value {
            text.push_str(&format!(
                "note: the derivation gives {}, not the value of the cell",
                self.tree.value
            ));
        }
        text.trim_end().to_owned()
    }
}

/// A balance of a row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct AccountOut {
    /// The table.
    pub table: String,
    /// Slot of the row.
    pub row: u32,
    /// Generation of the slot.
    pub generation: u32,
    /// The column.
    pub column: String,
}

impl AccountOut {
    fn of(cell: BalanceCell) -> AccountOut {
        let (row, generation) = split_id(cell.row());
        AccountOut {
            table: cell.table().to_owned(),
            row,
            generation,
            column: cell.column().to_owned(),
        }
    }
}

/// Another side of a posting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct CounterpartyOut {
    /// The account; absent for the outside world (production, consumption,
    /// births, deaths, events).
    pub account: Option<AccountOut>,
    /// What that side gained; negative for what left it.
    pub delta: String,
    /// Its reason.
    pub reason: String,
}

/// One entry of a balance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PostingOut {
    /// The game's date of the tick; absent when the calendar has none.
    pub date: Option<String>,
    /// What the balance gained; negative for what left it.
    pub delta: String,
    /// Why.
    pub reason: String,
    /// The tick, and the command, system or event that posted it.
    pub by: WriterOut,
    /// The other side: the legs of the same posting that move the same unit the
    /// other way. A posting of two legs has one; a batch may have many.
    pub counterparties: Vec<CounterpartyOut>,
    /// Other sides left out of `counterparties`.
    pub counterparties_omitted: u64,
}

/// The entries of one balance in one month.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PostingsOut {
    /// The table.
    pub table: String,
    /// Slot of the row.
    pub row: u32,
    /// Generation of the slot.
    pub generation: u32,
    /// The column.
    pub column: String,
    /// The balance at the tick of the state.
    pub value: CellOut,
    /// What the balance counts; absent without an entry, which is also what a
    /// number column that is no balance gives.
    pub unit: Option<String>,
    /// The first tick listed.
    pub since: u64,
    /// The last tick listed, the last one played.
    pub through: u64,
    /// Whether `since` is the first tick of the month: `false` when the replay
    /// starts within the month, so that its earlier entries are not known.
    pub complete: bool,
    /// The sum of what came in.
    pub received: String,
    /// The sum of what left.
    pub paid: String,
    /// The entries, oldest first. Empty for a balance nothing moved, and for a
    /// number column that is no `#[balance]`: the two cannot be told apart.
    pub entries: Vec<PostingOut>,
    /// Entries left out of `entries`; `received` and `paid` count them.
    pub omitted: u64,
    /// Legs of any account that one tick had too many of to keep. Above `0`,
    /// entries may be missing.
    pub dropped: u64,
}

impl PostingsOut {
    pub(super) fn text(&self, tick: u64) -> String {
        let unit = self
            .unit
            .as_ref()
            .map_or(String::new(), |unit| format!(" ({unit})"));
        let mut text = format!(
            "{}[{}].{} = {} at tick {tick}\n{} entry(ies) in ticks {}..={}: received {}, paid {}{unit}",
            self.table,
            self.row,
            self.column,
            self.value.text(),
            self.entries.len(),
            self.since,
            self.through,
            self.received,
            self.paid,
        );
        if !self.complete {
            text.push_str(
                "\nthe replay starts within the month: its earlier entries are not listed",
            );
        }
        if self.entries.is_empty() {
            text.push_str(
                "\nnote: no entry in these ticks; a column that is not a `#[balance]` never has one",
            );
        }
        for entry in &self.entries {
            let inward = !entry.delta.starts_with('-');
            let sign = if inward { "+" } else { "" };
            let way = if inward { "from" } else { "to" };
            let mut others: Vec<String> = entry
                .counterparties
                .iter()
                .map(|other| match &other.account {
                    Some(account) => {
                        format!("{}[{}].{}", account.table, account.row, account.column)
                    }
                    None => "outside".to_owned(),
                })
                .collect();
            if entry.counterparties_omitted > 0 {
                others.push(format!("{} more", entry.counterparties_omitted));
            }
            let by = &entry.by;
            let name = by.system.as_ref().or(by.command.as_ref());
            text.push_str(&format!(
                "\ntick {}: {sign}{} {} {way} {} ({}{})",
                by.tick,
                entry.delta,
                entry.reason,
                others.join(", "),
                by.kind,
                name.map_or(String::new(), |name| format!(" `{name}`")),
            ));
        }
        if self.omitted > 0 {
            text.push_str(&format!("\n{} entry(ies) more not listed", self.omitted));
        }
        if self.dropped > 0 {
            text.push_str(&format!(
                "\n{} leg(s) were not kept: entries may be missing",
                self.dropped
            ));
        }
        text
    }
}

/// The entries of one row of the asked column.
#[derive(Default)]
struct Account {
    unit: Option<Unit>,
    received: i128,
    paid: i128,
    entries: Vec<PostingOut>,
    omitted: u64,
}

/// The entries of one balance, gathered tick by tick while a replay is played.
pub(crate) struct Journal {
    spec: CellSpec,
    since: u64,
    complete: bool,
    /// By the generation of the row, so that a slot used again during the month
    /// does not mix two accounts.
    accounts: BTreeMap<u32, Account>,
    dropped: u64,
}

impl Journal {
    /// Plays `player`, which is at the start of its replay, to the tick
    /// `target`, and gathers the entries of `spec` in the month of the last
    /// tick played.
    pub(super) fn play(
        player: &mut Player<'_>,
        spec: CellSpec,
        target: u64,
    ) -> Result<Journal, CliError> {
        let start = player.sim.tick();
        let last = target.saturating_sub(1).max(start);
        let date =
            player.sim.clock().date_at(last).map_err(|error| {
                CliError::new(codes::SIM_FAILED, format!("tick {last}: {error}"))
            })?;
        // A tick is a day.
        let first = last.saturating_sub(u64::from(date.day.saturating_sub(1)));
        let mut journal = Journal {
            spec,
            since: first.max(start),
            complete: first >= start,
            accounts: BTreeMap::new(),
            dropped: 0,
        };
        while player.sim.tick() < journal.since.min(target) {
            player.step()?;
        }
        while player.sim.tick() < target {
            player.sim.set_causality(Some(MAX_CAUSALITY_CAPACITY));
            player.step()?;
            journal.gather(&player.sim);
            player.sim.set_causality(None);
        }
        Ok(journal)
    }

    /// Takes the entries of the tick just played out of its log.
    fn gather(&mut self, sim: &Sim) {
        let Some(log) = sim.causality() else {
            return;
        };
        self.dropped = self.dropped.saturating_add(log.postings_dropped());
        let records: Vec<&PostingRecord> = log.postings().collect();
        for legs in records.chunk_by(|a, b| a.id == b.id) {
            // The other sides of an entry, by its unit and direction: worked
            // out once for a posting, which may be a batch of many legs.
            let mut sides = BTreeMap::new();
            for leg in legs {
                let Party::Cell(cell) = leg.party else {
                    continue;
                };
                let (row, generation) = split_id(cell.row());
                if row != self.spec.row
                    || cell.table() != self.spec.table
                    || cell.column() != self.spec.column
                {
                    continue;
                }
                let account = self.accounts.entry(generation).or_default();
                account.unit = Some(leg.unit);
                let raw = i128::from(leg.delta.raw());
                if raw < 0 {
                    account.paid -= raw;
                } else {
                    account.received += raw;
                }
                if account.entries.len() >= MAX_ENTRIES {
                    account.omitted += 1;
                    continue;
                }
                let inward = leg.delta > Fx::ZERO;
                let (counterparties, counterparties_omitted) = sides
                    .entry((leg.unit, inward))
                    .or_insert_with(|| other_sides(legs, leg.unit, inward))
                    .clone();
                account.entries.push(PostingOut {
                    date: sim
                        .clock()
                        .date_at(leg.tick)
                        .ok()
                        .map(|date| date.to_string()),
                    delta: leg.delta.to_string(),
                    reason: leg.reason.name().to_owned(),
                    by: writer_out(sim, leg.tick, &leg.source),
                    counterparties,
                    counterparties_omitted,
                });
            }
        }
    }
}

/// The legs of a posting that move `unit` against an entry that is `inward`:
/// those listed, and how many more there are.
fn other_sides(legs: &[&PostingRecord], unit: Unit, inward: bool) -> (Vec<CounterpartyOut>, u64) {
    let mut others = legs
        .iter()
        .filter(|other| other.unit == unit && (other.delta > Fx::ZERO) != inward);
    let listed = others
        .by_ref()
        .take(MAX_COUNTERPARTIES)
        .map(|other| CounterpartyOut {
            account: match other.party {
                Party::Cell(cell) => Some(AccountOut::of(cell)),
                Party::External => None,
            },
            delta: other.delta.to_string(),
            reason: other.reason.name().to_owned(),
        })
        .collect();
    (listed, others.count() as u64)
}

/// A total of the entries as a number, at the bounds of one when it does not fit.
fn total(raw: i128) -> String {
    Fx::from_raw(i64::try_from(raw).unwrap_or(i64::MAX)).to_string()
}

/// `--postings`: the entries gathered while the state was played.
pub(super) fn postings(state: &State) -> Result<Explanation, CliError> {
    let (Some(sim), Some(journal)) = (state.sim(), state.journal()) else {
        return Err(needs_replay(state, "--postings"));
    };
    let through = decided_tick(state, sim)?;
    let world = state.world();
    let spec = &journal.spec;
    let cell = find_cell(world, spec)?;
    if world.any_table("ledger_external").is_none() {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            "the game keeps no ledger, so nothing has postings".to_owned(),
        ));
    }
    // Every balance is a fixed-point number.
    if cell.ty != "Fx" {
        return Err(CliError::new(
            codes::QUERY_REJECTED,
            format!(
                "column `{}` of `{}` is a `{}`, not a balance",
                cell.column, spec.table, cell.ty
            ),
        ));
    }
    let account = journal.accounts.get(&cell.generation);
    Ok(Explanation::Postings(Box::new(PostingsOut {
        table: spec.table.clone(),
        row: spec.row,
        generation: cell.generation,
        column: spec.column.clone(),
        value: cell.value,
        unit: account
            .and_then(|account| account.unit)
            .map(|unit| unit.to_string()),
        since: journal.since,
        through,
        complete: journal.complete,
        received: total(account.map_or(0, |account| account.received)),
        paid: total(account.map_or(0, |account| account.paid)),
        entries: account.map_or_else(Vec::new, |account| account.entries.clone()),
        omitted: account.map_or(0, |account| account.omitted),
        dropped: journal.dropped,
    })))
}

/// `--why`: what the game says the cell's value is made of.
pub(super) fn why(
    game: &dyn Game,
    args: &StateArgs,
    state: &State,
    spec: &CellSpec,
) -> Result<Explanation, CliError> {
    let snapshot = match state.sim() {
        Some(sim) => sim.snapshot(),
        None => save_snapshot(game, args)?,
    };
    let cell = find_cell(snapshot.as_world(), spec)?;
    let tree = game
        .derivation(&snapshot, &spec.table, cell.column, spec.row)
        .ok_or_else(|| {
            CliError::new(
                codes::QUERY_NO_DERIVATION,
                format!(
                    "{}[{}].{}: the game explains no derivation of this cell",
                    spec.table, spec.row, spec.column
                ),
            )
            .with_details(serde_json::json!({
                "table": spec.table,
                "row": spec.row,
                "column": spec.column,
            }))
        })?;
    Ok(Explanation::Why(Box::new(WhyOut {
        table: spec.table.clone(),
        row: spec.row,
        generation: cell.generation,
        column: spec.column.clone(),
        value: cell.value,
        tree: ExplainOut::of(&tree),
    })))
}

/// The world of a save as the game would run it: loaded with the content's ids,
/// with the content's resources bound. It refuses other content or another map
/// than the save's, as a replay does.
fn save_snapshot(game: &dyn Game, args: &StateArgs) -> Result<Snapshot, CliError> {
    let db = load_content(game, &args.content)?.db;
    let registry = game
        .content_registry(&db)
        .map_err(|error| CliError::new(codes::GAME_SETUP, format!("save registry: {error}")))?;
    let limits = Limits::default();
    let bytes = read_file(&args.file, limits.max_file_len)?;
    // As `replay` loads the save it starts from: with `--ignore-identity` no
    // fingerprint is expected. The content ids of the save are followed either way.
    let expect = Expect {
        game_id: Some(game.id().to_owned()),
        content_fingerprint: (!args.ignore_identity).then(|| *db.fingerprint().as_bytes()),
        map_fingerprint: (!args.ignore_identity).then(|| game.map_fingerprint()),
    };
    let other_content = || {
        CliError::new(
            codes::IDENTITY_MISMATCH,
            format!(
                "{}: saved with other content than the one running; pass --ignore-identity to explain with this content",
                args.file.display()
            ),
        )
    };
    let save = load_save(bytes, &registry, &expect, &limits).map_err(|error| match error {
        SaveError::ContentMismatch => other_content(),
        error => save_error(&args.file, error),
    })?;
    // A save that can follow its content ids loads under other content, and
    // the derivation would then not be the one of its values.
    if save
        .migration
        .as_ref()
        .is_some_and(|report| report.content_fingerprint_accepted)
    {
        return Err(other_content());
    }
    let mut sim = game
        .build_sim(
            &db,
            save.resume.seed,
            SimStart::Loaded { world: save.world },
        )
        .map_err(|error| match error.downcast::<SaveError>() {
            Ok(error) => save_error(&args.file, *error),
            Err(error) => CliError::new(
                codes::GAME_SETUP,
                format!("building the simulation: {error}"),
            ),
        })?;
    save.resume.apply_to(&mut sim);
    Ok(sim.snapshot())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parva_sim::ledger::{self, post};
    use parva_sim::{
        Access, ApplyCtx, DayCalendar, Ledger, Reason, Schedule, SimBuilder, SystemError,
        SystemSpec, Table,
    };

    use super::*;

    #[derive(Table)]
    #[table(name = "purse", id = PurseId, kind = Static)]
    struct Purse {
        #[balance(unit = "coin")]
        money: Fx,
    }

    fn pay(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
        let purse = PurseTable::money_cell(PurseId::new(0, 0));
        post(
            ctx,
            Party::External,
            Party::Cell(purse),
            Fx::from_int(1),
            Reason::new("pay"),
        )?;
        Ok(())
    }

    /// The ring of the command holds more legs than a test can post in a tick,
    /// so the log here is one that does not hold a posting of two.
    #[test]
    fn legs_the_log_cannot_hold_are_counted_and_said() {
        let mut purses = PurseTable::new();
        purses.insert(Purse { money: Fx::ZERO }).unwrap();
        let mut world = World::new();
        world.insert(purses).unwrap();
        ledger::add_tables(&mut world).unwrap();
        let mut builder = SimBuilder::new(Arc::new(DayCalendar));
        builder
            .add_system(SystemSpec::exclusive(
                "pay",
                Schedule::daily(),
                ledger::access(Access::new().write::<PurseTable>()),
                pay,
            ))
            .unwrap();
        builder.add_ledger(Ledger::new().table::<PurseTable>());
        let mut sim = builder.build(world).unwrap();
        sim.set_causality(Some(1));
        sim.step().unwrap();

        let mut journal = Journal {
            spec: CellSpec::parse("--postings", "purse:0:money").unwrap(),
            since: 0,
            complete: true,
            accounts: BTreeMap::new(),
            dropped: 0,
        };
        journal.gather(&sim);
        assert_eq!(journal.dropped, 2);
        assert!(journal.accounts.is_empty());

        let out = PostingsOut {
            table: "purse".to_owned(),
            row: 0,
            generation: 0,
            column: "money".to_owned(),
            value: CellOut::Fx("1".to_owned()),
            unit: None,
            since: 0,
            through: 0,
            complete: true,
            received: total(0),
            paid: total(0),
            entries: Vec::new(),
            omitted: 0,
            dropped: journal.dropped,
        };
        assert!(out.text(1).contains("2 leg(s) were not kept"));
    }
}
