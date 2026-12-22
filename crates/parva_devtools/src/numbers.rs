//! A table column as one number per row: the feed of the map's debug mode.
//!
//! The map renderer paints every province with a `u32` (`ProvinceFacts::value`) in its debug
//! mode, and which column that number comes from is the developer's choice at run time. Reading a
//! column by name takes the simulation's reflection, which the presentation crates cannot call
//! (they do not depend on `parva_sim`), so the mapping lives here, in layer 4: this module turns
//! `(table, column)` into `(slot, number)` pairs, and the game maps slots to provinces.
//!
//! The number is meant to be coloured, not computed with:
//!
//! | Cell | Number |
//! |---|---|
//! | `bool` | `0` or `1` |
//! | unsigned integer | the value, at most `u32::MAX` |
//! | signed integer | the value, `0` when negative, at most `u32::MAX` |
//! | fixed point | the whole part, by the same two rules |
//! | row id | the slot it points at plus one, `0` for none |
//! | history ring | the number of its newest sample |

use parva_sim::{AnyTable, CellValue};

/// Why a column cannot be read as numbers.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NumbersError {
    /// The table has no such column.
    #[error("table `{table}` has no column `{column}`")]
    NoSuchColumn {
        /// The table.
        table: String,
        /// The column asked for.
        column: String,
    },
    /// The column's type has no number (a type reflection does not know by name).
    #[error("column `{column}` of `{table}` holds `{ty}` values, which have no number")]
    NotNumeric {
        /// The table.
        table: String,
        /// The column.
        column: String,
        /// The column's type name.
        ty: &'static str,
    },
}

/// The number a cell stands for (see the [module docs](self)).
pub fn number_of(value: &CellValue) -> u32 {
    match value {
        CellValue::Bool(value) => u32::from(*value),
        CellValue::Unsigned(value) => u32::try_from(*value).unwrap_or(u32::MAX),
        CellValue::Signed(value) => clamp_signed(*value),
        CellValue::Fx(value) => clamp_signed(value.to_int()),
        CellValue::Id(raw) => {
            let slot = raw & 0xffff_ffff;
            if slot == u64::from(u32::MAX) {
                0
            } else {
                u32::try_from(slot + 1).unwrap_or(u32::MAX)
            }
        }
        CellValue::Series(samples) => samples.last().map_or(0, number_of),
    }
}

fn clamp_signed(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

/// The live rows of `table` as `(slot, number)`, in slot order.
///
/// # Errors
///
/// [`NumbersError`] when the column does not exist or is not numeric.
pub fn column_numbers(table: &dyn AnyTable, column: &str) -> Result<Vec<(u32, u32)>, NumbersError> {
    let meta = table.meta();
    let declared = meta
        .column(column)
        .ok_or_else(|| NumbersError::NoSuchColumn {
            table: meta.name.to_owned(),
            column: column.to_owned(),
        })?;
    if parva_sim::ValueKind::of_column(declared).is_none() {
        return Err(NumbersError::NotNumeric {
            table: meta.name.to_owned(),
            column: column.to_owned(),
            ty: declared.ty,
        });
    }
    let data = table
        .column_by_name(column)
        .ok_or_else(|| NumbersError::NoSuchColumn {
            table: meta.name.to_owned(),
            column: column.to_owned(),
        })?;
    Ok(table
        .live_slot_list()
        .into_iter()
        .filter_map(|(slot, _)| {
            let row = usize::try_from(slot).ok()?;
            data.cell_value(row).map(|value| (slot, number_of(&value)))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use parva_sim::Fx;

    #[test]
    fn cells_become_numbers_to_colour_by() {
        assert_eq!(number_of(&CellValue::Bool(true)), 1);
        assert_eq!(number_of(&CellValue::Bool(false)), 0);
        assert_eq!(number_of(&CellValue::Unsigned(7)), 7);
        assert_eq!(number_of(&CellValue::Unsigned(u64::MAX)), u32::MAX);
        assert_eq!(number_of(&CellValue::Signed(-3)), 0);
        assert_eq!(number_of(&CellValue::Signed(9)), 9);
        assert_eq!(number_of(&CellValue::Signed(i64::MAX)), u32::MAX);
        assert_eq!(number_of(&CellValue::Fx(Fx::from_ratio(5, 2))), 2);
        assert_eq!(number_of(&CellValue::Fx(Fx::from_int(-4))), 0);
    }

    #[test]
    fn a_row_id_is_its_slot_plus_one_and_none_is_zero() {
        assert_eq!(number_of(&CellValue::Id(0)), 1);
        assert_eq!(number_of(&CellValue::Id((3u64 << 32) | 4)), 5);
        assert_eq!(number_of(&CellValue::Id(u64::from(u32::MAX))), 0);
    }

    #[test]
    fn a_series_is_its_newest_sample() {
        let series = CellValue::Series(vec![CellValue::Unsigned(1), CellValue::Unsigned(8)]);
        assert_eq!(number_of(&series), 8);
        assert_eq!(number_of(&CellValue::Series(Vec::new())), 0);
    }
}
