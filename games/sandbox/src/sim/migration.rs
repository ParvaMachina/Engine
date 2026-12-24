//! The save migration of the sandbox (ADR-018): a save of M1 (save schema 1)
//! loads into M2 (save schema 2).
//!
//! What the step does to the saved state:
//!
//! - drops the `setup` table, which nothing read;
//! - gives `country` its treasury history, starting empty;
//! - adds the empty `opinion` table, the event tables and the engine's framework
//!   tables;
//! - accepts the content and map fingerprints of M1. The province keys and ids of
//!   the map are those of M1, so province rows and row references need no
//!   rewriting.
//!
//! Every other column is carried as it is. Events that were waiting in the queue
//! stay: the payloads of [`EVENT_PEACE`](super::events::EVENT_PEACE),
//! [`EVENT_M1_CONTENT`](super::events::EVENT_M1_CONTENT) and of the commands the
//! AI had asked for hold only row ids the step does not move.
//!
//! An M1 save has no id tables, so [`m1_content_ids`] gives them to the
//! registries that follow content ids.
//!
//! A migrated world does not go on as M1 would have: the rules changed.

use parva_save::{DocTable, EventMapContext, MigrationOp, MigrationStep, SaveError, SavedEvent};
use parva_sim::{
    CellValue, CooldownTable, EventHistoryTable, EventKind, GroupMemberTable, GroupTable,
    PendingChoiceTable, ProcessTable, Table, TemplateOriginTable,
};

use super::content::KIND_EVENT;
use super::events::M1_EVENT_IDS;
use super::tables::OpinionTable;

/// The save schema of M2.
pub const SAVE_SCHEMA: u32 = 2;

/// The fingerprint of the base content of M1.
pub const M1_CONTENT_FINGERPRINT: [u8; 32] =
    fingerprint("cdc57798dabf0c56ef94f0a45e1a91a68cbd473f2aad95421388d61ef50e24f6");

/// The fingerprint of the map of M1.
pub const M1_MAP_FINGERPRINT: [u8; 32] =
    fingerprint("c59c5afc65939dde0d03959485ab08d1f7b504ad7573caee59fdcb14de95fc87");

/// The bytes of a fingerprint written as 64 lowercase hexadecimal digits.
const fn fingerprint(hex: &str) -> [u8; 32] {
    const fn digit(byte: u8) -> u8 {
        match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            _ => panic!("not a lowercase hexadecimal digit"),
        }
    }
    let bytes = hex.as_bytes();
    assert!(bytes.len() == 64, "a fingerprint has 64 digits");
    let mut out = [0u8; 32];
    let mut index = 0;
    while index < 32 {
        out[index] = digit(bytes[index * 2]) << 4 | digit(bytes[index * 2 + 1]);
        index += 1;
    }
    out
}

/// A queued command of M1 means the same in M2.
fn keep(event: SavedEvent, _context: &EventMapContext<'_>) -> Result<SavedEvent, String> {
    Ok(event)
}

fn add<T: Table>(table: &T) -> Result<MigrationOp, SaveError> {
    Ok(MigrationOp::AddTable {
        table: DocTable::from_table(table)?,
    })
}

/// What an M1 save cannot say itself: the ids of the content kinds it has no
/// table of. Its queued content events name their event by
/// [`M1_EVENT_IDS`], and it holds no group or template. Only a registry that
/// declares those kinds takes these ops
/// ([`Game::content_registry`](parva_cli::Game::content_registry)).
pub fn m1_content_ids() -> [MigrationOp; 3] {
    let provide = |kind: &str, ids: &[&str]| MigrationOp::ProvideContentIds {
        kind: kind.to_owned(),
        ids: ids.iter().map(|id| (*id).to_owned()).collect(),
    };
    [
        provide(KIND_EVENT, &M1_EVENT_IDS),
        provide("group", &[]),
        provide("template", &[]),
    ]
}

/// The step from the saves of M1 to those of M2.
///
/// # Errors
///
/// Fails only if an empty table cannot be written down (a bug in the engine).
pub fn m1_to_m2() -> Result<MigrationStep, SaveError> {
    Ok(MigrationStep {
        from: 1,
        to: SAVE_SCHEMA,
        ops: vec![
            MigrationOp::DropTable {
                table: "setup".to_owned(),
            },
            MigrationOp::AddColumn {
                table: "country".to_owned(),
                column: "treasury_history".to_owned(),
                default: CellValue::Series(Vec::new()),
            },
            add(&OpinionTable::new())?,
            add(&EventHistoryTable::new())?,
            add(&PendingChoiceTable::new())?,
            add(&ProcessTable::new())?,
            add(&CooldownTable::new())?,
            add(&GroupTable::new())?,
            add(&GroupMemberTable::new())?,
            add(&TemplateOriginTable::new())?,
            MigrationOp::AcceptFingerprints {
                content: vec![M1_CONTENT_FINGERPRINT],
                map: vec![M1_MAP_FINGERPRINT],
            },
            MigrationOp::MapEvents {
                kind: EventKind::INTERNAL_COMMAND.0,
                f: keep,
            },
        ],
    })
}
