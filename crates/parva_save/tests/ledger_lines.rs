//! The rows of `ledger_line` name their accounts by a packed number, which a
//! damaged save can set to anything. A save whose lines are of no account is
//! refused as it loads, before a tick sizes anything by them.

mod common;

use std::sync::Arc;

use common::{identity, options};
use parva_det::Fx;
use parva_save::{Expect, Limits, SaveError, TableRegistry, encode_sim, load_save};
use parva_sim::ledger::{self, LedgerExternalTable, LedgerLine, LedgerLineTable};
use parva_sim::{DayCalendar, RawRef, RowId, SimBuilder, Table, TableTag, World};

/// An account whose balance has lines.
#[derive(Table)]
#[table(name = "purse", id = PurseId, kind = Dynamic)]
pub struct Purse {
    /// What it holds.
    #[balance(unit = "coin", lines)]
    pub coins: Fx,
}

fn registry() -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<PurseTable>()
        .unwrap()
        .register::<LedgerExternalTable>()
        .unwrap()
        .register::<LedgerLineTable>()
        .unwrap();
    registry
}

/// A world of two purses, the second removed, with a line of each and the
/// `damaged` lines, as `(owner, entry, table)`.
fn save_with(damaged: &[(RawRef, RawRef, u32)]) -> Vec<u8> {
    let mut purses = PurseTable::new();
    let first = purses.insert(Purse { coins: Fx::ZERO }).unwrap();
    let second = purses.insert(Purse { coins: Fx::ZERO }).unwrap();
    purses.remove(second).unwrap();
    let mut world = World::new();
    world.insert(purses).unwrap();
    ledger::add_tables(&mut world).unwrap();

    let table = TableTag::of("purse").0;
    let coins = TableTag(ledger::column_key("purse", "coins"));
    let valid = [first, second].map(|id| {
        let owner = RawRef::from_raw(id.to_raw());
        (owner, RawRef::tagged(0, coins), table)
    });
    let lines = world.table_mut::<LedgerLineTable>().unwrap();
    for &(owner, entry, table) in valid.iter().chain(damaged) {
        lines
            .upsert(LedgerLine {
                owner,
                entry,
                table,
                current: Fx::ZERO,
                previous: Fx::ZERO,
            })
            .unwrap();
    }
    let sim = SimBuilder::new(Arc::new(DayCalendar)).build(world).unwrap();
    encode_sim(&sim, &identity(), &registry(), &options()).unwrap()
}

fn load(bytes: Vec<u8>, registry: &TableRegistry) -> Result<parva_save::LoadedSave, SaveError> {
    load_save(bytes, registry, &Expect::default(), &Limits::default())
}

/// A slot far past the two the table has.
const FAR_SLOT: u32 = (1 << 20) - 1;

#[test]
fn lines_of_live_and_removed_rows_load() {
    let loaded = load(save_with(&[]), &registry()).unwrap();
    assert_eq!(loaded.world.table::<LedgerLineTable>().unwrap().len(), 2);
}

#[test]
fn a_line_of_a_slot_its_table_does_not_have_is_refused() {
    let entry = RawRef::tagged(0, TableTag(ledger::column_key("purse", "coins")));
    let bytes = save_with(&[(RawRef::new(FAR_SLOT, 0), entry, TableTag::of("purse").0)]);
    let error = load(bytes, &registry()).unwrap_err();
    assert!(
        matches!(
            &error,
            SaveError::IdOutOfRange { table, column, row: 2, index: FAR_SLOT, target, slots: 2 }
                if table == "ledger_line" && column == "owner" && target == "purse"
        ),
        "{error}"
    );
}

#[test]
fn lines_of_columns_no_table_has_are_refused() {
    let table = TableTag::of("purse").0;
    let damaged: Vec<(RawRef, RawRef, u32)> = (1..=100)
        .map(|column| {
            (
                RawRef::new(0, 0),
                RawRef::tagged(0, TableTag(column)),
                table,
            )
        })
        .collect();
    let error = load(save_with(&damaged), &registry()).unwrap_err();
    assert!(
        matches!(
            &error,
            SaveError::ColumnMismatch { table, column, .. }
                if table == "ledger_line" && column == "entry"
        ),
        "{error}"
    );
}

#[test]
fn a_line_of_a_table_the_game_does_not_have_is_refused() {
    let entry = RawRef::tagged(0, TableTag(ledger::column_key("purse", "coins")));
    let bytes = save_with(&[(RawRef::new(0, 0), entry, TableTag::of("wallet").0)]);
    let error = load(bytes, &registry()).unwrap_err();
    assert!(
        matches!(
            &error,
            SaveError::ColumnMismatch { table, column, .. }
                if table == "ledger_line" && column == "table"
        ),
        "{error}"
    );
}

#[test]
fn a_damaged_save_can_still_be_looked_at() {
    let table = TableTag::of("purse").0;
    let bytes = save_with(&[(
        RawRef::new(FAR_SLOT, 0),
        RawRef::tagged(0, TableTag(1)),
        table,
    )]);
    let loaded = load(bytes, &registry().for_inspection()).unwrap();
    assert_eq!(loaded.world.table::<LedgerLineTable>().unwrap().len(), 3);
}
