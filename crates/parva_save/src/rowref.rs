//! Row references that name their table by a tag, rewritten when rows move.
//!
//! The engine's process, cooldown, group and template tables point at rows of
//! *any* table: the table is a `TableTag` in another cell of the row, not a
//! relation the save could follow. `parva_sim` declares where each reference and
//! its tag are (`RowRefColumn`, the framework's through
//! `parva_sim::framework::row_ref_columns`) and how to rewrite one
//! (`RowRefColumn::remap_row`); this module applies that to the raw document:
//!
//! 1. for every live row, read the value of the column **as the save wrote it**
//!    and the tag the row names, from the cells of the document as it stands once
//!    the steps ran (a relation the tag is read through is already rewritten,
//!    and so is the table it points at);
//! 2. write the value `remap_row` gives back (the slot moves, the generation
//!    stays);
//! 3. a pair key needs no rebuild of its own: the contract of `RowRefColumn` asks
//!    for `Table::rebuild_indexes` after the rewrite, and `Table::restore` (what
//!    loads the rewritten document) rebuilds the pair index with the same check
//!    (`__rebuild_pairs`, the code `rebuild_indexes` runs): two rows that now
//!    hold the same pair are refused.
//!
//! The value a step wrote into such a column (`MapColumn`, `AddColumn`) is read
//! as the save's numbering, like any value of the save, and is rewritten along
//! with the rest after the steps ran, `RemapRows` included.
//!
//! A reference to no row is left alone; one to a row the reordering does not
//! know, or to a table no tag names, is an error, never a silent keep.

use parva_sim::{CellValue, RefMapper, RowRefColumn, TagReader, TagSource};

use crate::doc::SaveDoc;
use crate::error::SaveError;
use crate::migrate::ManifestEntry;
use crate::registry::TableRegistry;

/// Index half of a raw id.
const INDEX_MASK: u64 = 0xFFFF_FFFF;

/// The cells a [`RowRefColumn`] reads its tags from, for every row of its table.
enum TagCells {
    /// A column of the row itself.
    Own {
        column: String,
        values: Vec<CellValue>,
    },
    /// A relation of the row, and the tags of the table it points at.
    Related {
        relation: String,
        table: String,
        column: String,
        relations: Vec<CellValue>,
        tags: Vec<CellValue>,
    },
}

impl TagCells {
    fn read(doc: &SaveDoc, declared: &RowRefColumn) -> Result<TagCells, SaveError> {
        let table = doc
            .tables
            .get(declared.table)
            .ok_or_else(|| SaveError::MissingSection(format!("table/{}/meta", declared.table)))?;
        Ok(match declared.source {
            TagSource::Column(column) | TagSource::KeyGeneration(column) => TagCells::Own {
                column: column.to_owned(),
                values: table.values(column)?,
            },
            TagSource::Related {
                relation,
                table: other,
                column,
            } => {
                let tags = doc
                    .tables
                    .get(other)
                    .ok_or_else(|| SaveError::MissingSection(format!("table/{other}/meta")))?
                    .values(column)?;
                TagCells::Related {
                    relation: relation.to_owned(),
                    table: other.to_owned(),
                    column: column.to_owned(),
                    relations: table.values(relation)?,
                    tags,
                }
            }
        })
    }
}

/// One row of the table being rewritten, as a [`TagReader`].
struct RowView<'a> {
    cells: &'a TagCells,
    row: usize,
}

impl TagReader for RowView<'_> {
    fn own(&self, column: &str) -> Option<CellValue> {
        match self.cells {
            TagCells::Own {
                column: held,
                values,
            } if held == column => values.get(self.row).cloned(),
            _ => None,
        }
    }

    fn related(&self, relation: &str, table: &str, column: &str) -> Option<CellValue> {
        let TagCells::Related {
            relation: held_relation,
            table: held_table,
            column: held_column,
            relations,
            tags,
        } = self.cells
        else {
            return None;
        };
        if held_relation != relation || held_table != table || held_column != column {
            return None;
        }
        let (CellValue::Id(raw) | CellValue::Unsigned(raw)) = relations.get(self.row)? else {
            return None;
        };
        let index = usize::try_from(raw & INDEX_MASK).ok()?;
        tags.get(index).cloned()
    }
}

/// Rewrites every row reference of every declared column, through `mapper`
/// (where the rows of a reordered table went). Call it with the document as it
/// stands after the steps ran. Names the columns it changed in `manifest`.
pub(crate) fn remap_row_refs(
    doc: &mut SaveDoc,
    registry: &TableRegistry,
    mapper: &mut dyn RefMapper,
    manifest: &mut Vec<ManifestEntry>,
) -> Result<(), SaveError> {
    let tables: Vec<&'static str> = registry.names().collect();
    for declared in registry.row_refs() {
        let Some(table) = doc.tables.get(declared.table) else {
            continue;
        };
        let Some(column) = table.column(declared.column) else {
            continue;
        };
        let fail = |reason: String| SaveError::MigrationFailed {
            step: "row references".to_owned(),
            reason,
        };
        if column.cell_type(declared.table)?.width() != 8 {
            return Err(fail(format!(
                "`{}.{}` is not a packed row id (8 bytes a cell)",
                declared.table, declared.column
            )));
        }
        let live = table.live_flags()?;
        let cells = TagCells::read(doc, &declared)?;
        let mut updates = Vec::new();
        for (row, cell) in column.cells().as_chunks::<8>().0.iter().enumerate() {
            // A free slot holds defaults, not a reference.
            if !live.get(row).copied().unwrap_or(false) {
                continue;
            }
            let old = u64::from_le_bytes(*cell);
            let view = RowView { cells: &cells, row };
            let new = declared
                .remap_row(&view, old, &tables, mapper)
                .map_err(|error| {
                    fail(format!(
                        "`{}.{}` row {row}: {error}",
                        declared.table, declared.column
                    ))
                })?;
            if new != old {
                updates.push((row, new));
            }
        }
        if updates.is_empty() {
            continue;
        }
        let target = doc
            .tables
            .get_mut(declared.table)
            .and_then(|table| table.column_mut(declared.column))
            .ok_or_else(|| fail(format!("`{}.{}` vanished", declared.table, declared.column)))?;
        let cells = target.cells_mut().as_chunks_mut::<8>().0;
        for (row, new) in updates {
            cells[row] = new.to_le_bytes();
        }
        manifest.push(ManifestEntry::ColumnMapped {
            table: declared.table.to_owned(),
            column: declared.column.to_owned(),
        });
    }
    Ok(())
}
