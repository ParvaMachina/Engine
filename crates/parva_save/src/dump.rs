//! JSON dump of a save or a replay, for people and tools.
//!
//! The dump is self-describing: it needs no table registry, because every
//! table's `meta` section carries its columns' names and types. Values are the
//! canonical cells: integers as numbers, `bool` as booleans, `Fx` as its raw
//! `i64` (scale 10 000, noted per column), relation ids as raw `u64`
//! (`generation << 32 | index`), a history ring as `{ "slots": [..], "head": n }`
//! (the slots in storage order). Nothing here is sim state: it is a read-only
//! view built from the same bytes the loader reads.

use serde_json::{Map, Value, json};

use crate::cell::{CellType, Scalar};
use crate::container::{Container, Count, VALUES_PER_COLUMN, VALUES_PER_EVENT, VALUES_PER_REFUSAL};
use crate::doc::{count_content_ids, read_content_ids};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::lanes::ReplayOutcomeRef;
use crate::limits::Limits;
use crate::replay::{ReplayStart, decode_replay_with};
use crate::scope::{count_scope_tables, read_scope_columns};
use crate::section::names;
use crate::state::{TableMetaPayload, check_shape, declared_events, read_events, read_sim_state};

const FX_SCALE: i64 = 10_000;

/// Dumps the container in `bytes` (a save or a replay) as JSON.
pub fn dump_json(bytes: Vec<u8>, limits: &Limits) -> Result<Value, SaveError> {
    let kind = match bytes.get(..4) {
        Some(b"PRVR") => ContainerKind::Replay,
        _ => ContainerKind::Save,
    };
    let container = Container::parse(bytes, kind, limits)?;
    match kind {
        ContainerKind::Save => dump_save(&container),
        ContainerKind::Replay => dump_replay(&container),
    }
}

fn dump_header(header: &Header) -> Value {
    json!({
        "kind": match header.kind { ContainerKind::Save => "save", ContainerKind::Replay => "replay" },
        "format_version": header.format_version,
        "save_schema": header.save_schema,
        "game_id": header.game_id,
        "game_version": header.game_version,
        "content_fingerprint": hex(&header.content_fingerprint),
        "map_fingerprint": hex(&header.map_fingerprint),
        "tick": header.tick,
        "seed": header.seed,
        "world_hash": format!("{:#018x}", header.world_hash),
        "sections": header.sections.iter().map(|entry| json!({
            "name": entry.name,
            "schema_version": entry.schema_version,
            "codec": format!("{:?}", entry.codec).to_lowercase(),
            "stored_len": entry.stored_len,
            "raw_len": entry.raw_len,
            "crc32": format!("{:#010x}", entry.crc32),
        })).collect::<Vec<_>>(),
    })
}

fn dump_save(container: &Container) -> Result<Value, SaveError> {
    let header = container.header();
    let mut tables = Map::new();
    let reader = container.dump_reader();
    let mut table_names: Vec<&str> = header
        .sections
        .iter()
        .filter_map(|entry| names::table_of_meta(&entry.name))
        .collect();
    table_names.sort_unstable();
    for table in table_names {
        let meta_name = names::table_meta(table);
        let meta: TableMetaPayload = reader.postcard(
            &meta_name,
            container.limits().max_meta_len,
            Some(Count {
                max: u64::from(container.limits().max_sections),
                dump_values_each: VALUES_PER_COLUMN,
            }),
        )?;
        // Everything the file claims is checked against the limits before any
        // section is inflated or any JSON value is built. A table has two
        // scalars; a file that lists more pays for them, table after table.
        reader.charge((meta.scalars.len() as u64).saturating_sub(2))?;
        let mut slot_count = None;
        for column in &meta.columns {
            check_shape(table, column, &mut slot_count, container.limits())?;
            // A ring becomes an object with one value per slot, plus its head.
            let per_cell = match CellType::parse(&column.ty, column.relation.is_some()) {
                Some(CellType::Ring { len, .. }) => u64::from(len) + 2,
                _ => 1,
            };
            reader.charge(column.rows.saturating_mul(per_cell))?;
        }
        let mut columns = Vec::with_capacity(meta.columns.len());
        for column in &meta.columns {
            let width = CellType::parse(&column.ty, column.relation.is_some())
                .map(CellType::width)
                .ok_or_else(|| SaveError::ColumnMismatch {
                    table: table.to_owned(),
                    column: column.name.clone(),
                    reason: format!("cell type `{}` cannot be dumped", column.ty),
                })?;
            let cells = reader.exact_bytes(
                &names::table_column(table, &column.name),
                column.rows.saturating_mul(width as u64),
            )?;
            let mut entry = json!({
                "name": column.name,
                "ty": column.ty,
                "relation": column.relation,
                "rows": column.rows,
                "chunk_rows": column.chunk_rows,
                "values": cell_values(table, column, &cells)?,
            });
            if column.ty == "Fx" {
                entry["fx_scale"] = json!(FX_SCALE);
            }
            columns.push(entry);
        }
        tables.insert(
            table.to_owned(),
            json!({
                "scalars": meta.scalars.iter().map(|(name, value)| (name.clone(), Value::from(*value))).collect::<Map<String, Value>>(),
                "columns": columns,
            }),
        );
    }

    let mut out = json!({
        "header": dump_header(header),
        "tables": tables,
    });
    if reader.has(names::EVENTS) {
        // The events are charged by the number the section declares, before it
        // is read.
        if let Some(count) = declared_events(&reader, container.limits())? {
            reader.charge(count.saturating_mul(VALUES_PER_EVENT))?;
        }
        let events = read_events(&reader, container.limits())?;
        reader.charge_bytes(events.iter().map(|e| e.payload.len() as u64).sum())?;
        out["events"] = json!({
            "next_seq": events.next_seq(),
            "queue": events.iter().map(|event| json!({
                "tick": event.tick,
                "order_key": event.order_key,
                "seq": event.seq,
                "kind": event.kind,
                "payload": hex(event.payload),
            })).collect::<Vec<_>>(),
        });
    }
    let kinds: Vec<(&str, &str)> = header
        .sections
        .iter()
        .filter_map(|entry| {
            names::content_kind_of(&entry.name).map(|kind| (kind, entry.name.as_str()))
        })
        .collect();
    if !kinds.is_empty() {
        let mut content_ids = Map::new();
        let mut listed = 0;
        for (kind, section) in kinds {
            let ids = read_content_ids(&reader, section, container.limits())?;
            count_content_ids(&mut listed, ids.len(), container.limits())?;
            reader.charge_bytes(ids.iter().map(|id| id.len() as u64).sum())?;
            content_ids.insert(kind.to_owned(), json!(ids));
        }
        out["content_ids"] = Value::Object(content_ids);
    }
    let scopes: Vec<(&str, &str)> = header
        .sections
        .iter()
        .filter_map(|entry| {
            names::scope_kind_of(&entry.name).map(|kind| (kind, entry.name.as_str()))
        })
        .collect();
    if !scopes.is_empty() {
        let mut scope_tables = Map::new();
        let mut listed = 0;
        for (kind, section) in scopes {
            let columns = read_scope_columns(&reader, section, container.limits())?;
            count_scope_tables(&mut listed, &columns, container.limits())?;
            reader.charge(
                columns
                    .iter()
                    .map(|column| 1 + column.tables.len() as u64)
                    .sum(),
            )?;
            scope_tables.insert(
                kind.to_owned(),
                json!(
                    columns
                        .iter()
                        .map(|column| json!({ "label": column.label, "tables": column.tables }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        out["scope_tables"] = Value::Object(scope_tables);
    }
    if reader.has(names::SIM_STATE) {
        let applied = read_sim_state(&reader, container.limits())?;
        out["applied_seqs"] = Value::Array(
            applied
                .iter()
                .map(|(issuer, seq)| json!({ "issuer": issuer.0, "seq": seq }))
                .collect(),
        );
    }
    Ok(out)
}

fn cell_values(
    table: &str,
    column: &crate::state::ColumnMetaPayload,
    cells: &[u8],
) -> Result<Value, SaveError> {
    let kind = CellType::parse(&column.ty, column.relation.is_some()).ok_or_else(|| {
        SaveError::ColumnMismatch {
            table: table.to_owned(),
            column: column.name.clone(),
            reason: format!("cell type `{}` cannot be dumped", column.ty),
        }
    })?;
    let width = kind.width();
    if column.rows.checked_mul(width as u64) != Some(cells.len() as u64) {
        return Err(SaveError::ColumnMismatch {
            table: table.to_owned(),
            column: column.name.clone(),
            reason: "the byte length does not match the row count".into(),
        });
    }
    let values = cells.chunks_exact(width).map(|cell| match kind {
        CellType::Scalar(scalar) => scalar_value(scalar, cell),
        CellType::Ring { value, len } => {
            let sample = value.width();
            let slots = len as usize * sample;
            json!({
                "slots": cell[..slots]
                    .chunks_exact(sample)
                    .map(|slot| scalar_value(value, slot))
                    .collect::<Vec<_>>(),
                "head": u16::from_le_bytes([cell[slots], cell[slots + 1]]),
            })
        }
    });
    Ok(Value::Array(values.collect()))
}

fn scalar_value(scalar: Scalar, cell: &[u8]) -> Value {
    let width = cell.len();
    let mut word = [0u8; 8];
    word[..width].copy_from_slice(cell);
    let unsigned = u64::from_le_bytes(word);
    match scalar {
        Scalar::Bool => Value::Bool(unsigned != 0),
        Scalar::I32 | Scalar::I64 | Scalar::Fx => {
            let shift = 64 - 8 * width as u32;
            // Sign-extend the little-endian cell to an `i64`.
            Value::from(((unsigned << shift) as i64) >> shift)
        }
        Scalar::U8 | Scalar::U16 | Scalar::U32 | Scalar::U64 | Scalar::Id => Value::from(unsigned),
    }
}

fn dump_replay(container: &Container) -> Result<Value, SaveError> {
    let reader = container.dump_reader();
    let replay = decode_replay_with(container, &reader)?;
    let refused = replay
        .commands
        .iter()
        .filter(|command| matches!(command.outcome, ReplayOutcomeRef::Rejected(_)))
        .count();
    reader.charge((refused as u64).saturating_mul(VALUES_PER_REFUSAL))?;
    reader.charge_bytes(replay.commands.iter().map(|c| c.payload.len() as u64).sum())?;
    let start = match &replay.start {
        ReplayStart::Save(bytes) => json!({ "save_bytes": bytes.len() }),
        ReplayStart::Scenario { id } => json!({ "scenario": id }),
    };
    Ok(json!({
        "header": dump_header(container.header()),
        "start": start,
        "start_tick": replay.start_tick,
        "end_tick": replay.end_tick,
        "commands": replay.commands.iter().map(|command| json!({
            "tick": command.tick,
            "issuer": command.issuer,
            "seq": command.seq,
            "kind": command.kind,
            "payload": hex(command.payload),
            "outcome": match command.outcome {
                ReplayOutcomeRef::Applied => json!("applied"),
                ReplayOutcomeRef::Rejected(key) => json!({ "rejected": key }),
            },
        })).collect::<Vec<_>>(),
        "tick_hashes": replay.tick_hashes.iter().map(|(tick, hash)| json!({
            "tick": tick,
            "hash": format!("{hash:#018x}"),
        })).collect::<Vec<_>>(),
    }))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
