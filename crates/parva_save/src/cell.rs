//! The cell types a saved column can hold, and their canonical widths.
//!
//! A save stores each column as the canonical bytes of its cells back to back
//! (ADR-018). A reader that has no Rust type for the column (the JSON dump, the
//! migration document) still needs to cut those bytes into cells and read a
//! cell as a [`CellValue`]; this module is the one place that knows how.
//!
//! The type name of a column in a save is the table declaration's, with one
//! exception: a history ring is declared as `Ring` and saved as
//! `Ring<T,N>` (its sample type and length), because the width of the cell
//! depends on both and a save must be readable without the declaration.

use parva_det::Fx;
use parva_sim::{CellValue, MAX_HISTORY_LEN};

/// The scalar cell types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scalar {
    Bool,
    U8,
    U16,
    U32,
    U64,
    I32,
    I64,
    Fx,
    /// A row id of any table (a relation column), as its raw `u64`.
    Id,
}

impl Scalar {
    fn parse(ty: &str) -> Option<Scalar> {
        Some(match ty {
            "bool" => Scalar::Bool,
            "u8" => Scalar::U8,
            "u16" => Scalar::U16,
            "u32" => Scalar::U32,
            "u64" => Scalar::U64,
            "i32" => Scalar::I32,
            "i64" => Scalar::I64,
            "Fx" => Scalar::Fx,
            // `parva_sim::RawRef`: a packed row key with no table of its own,
            // saved exactly like an id (its default is the id of no row).
            "RawRef" => Scalar::Id,
            _ => return None,
        })
    }

    /// The scalar's `Default`: zero, `false`, or (for an id) the id that refers
    /// to no row (slot index `u32::MAX`, generation 0).
    fn zero(self) -> CellValue {
        match self {
            Scalar::Bool => CellValue::Bool(false),
            Scalar::I32 | Scalar::I64 => CellValue::Signed(0),
            Scalar::Fx => CellValue::Fx(Fx::ZERO),
            Scalar::Id => CellValue::Id(u64::from(u32::MAX)),
            Scalar::U8 | Scalar::U16 | Scalar::U32 | Scalar::U64 => CellValue::Unsigned(0),
        }
    }

    pub(crate) fn width(self) -> usize {
        match self {
            Scalar::Bool | Scalar::U8 => 1,
            Scalar::U16 => 2,
            Scalar::U32 | Scalar::I32 => 4,
            Scalar::U64 | Scalar::I64 | Scalar::Fx | Scalar::Id => 8,
        }
    }

    /// Reads one cell from exactly `width()` bytes.
    fn decode(self, cell: &[u8]) -> Result<CellValue, String> {
        let mut word = [0u8; 8];
        word[..cell.len()].copy_from_slice(cell);
        let unsigned = u64::from_le_bytes(word);
        Ok(match self {
            Scalar::Bool => match unsigned {
                0 => CellValue::Bool(false),
                1 => CellValue::Bool(true),
                other => return Err(format!("{other} is not a boolean")),
            },
            Scalar::U8 | Scalar::U16 | Scalar::U32 | Scalar::U64 => CellValue::Unsigned(unsigned),
            Scalar::I32 => CellValue::Signed(i64::from(i32::from_le_bytes([
                cell[0], cell[1], cell[2], cell[3],
            ]))),
            Scalar::I64 => CellValue::Signed(i64::from_le_bytes(word)),
            Scalar::Fx => CellValue::Fx(Fx::from_raw(i64::from_le_bytes(word))),
            Scalar::Id => CellValue::Id(unsigned),
        })
    }

    /// Appends the canonical bytes of `value`.
    fn encode(self, value: &CellValue, out: &mut Vec<u8>) -> Result<(), String> {
        let wrong = || format!("a {} cell cannot hold {value:?}", self.name());
        match (self, value) {
            (Scalar::Bool, CellValue::Bool(flag)) => out.push(u8::from(*flag)),
            (Scalar::U8, CellValue::Unsigned(n)) => {
                out.push(u8::try_from(*n).map_err(|_| format!("{n} does not fit a u8"))?);
            }
            (Scalar::U16, CellValue::Unsigned(n)) => out.extend_from_slice(
                &u16::try_from(*n)
                    .map_err(|_| format!("{n} does not fit a u16"))?
                    .to_le_bytes(),
            ),
            (Scalar::U32, CellValue::Unsigned(n)) => out.extend_from_slice(
                &u32::try_from(*n)
                    .map_err(|_| format!("{n} does not fit a u32"))?
                    .to_le_bytes(),
            ),
            (Scalar::U64, CellValue::Unsigned(n)) => out.extend_from_slice(&n.to_le_bytes()),
            (Scalar::I32, CellValue::Signed(n)) => out.extend_from_slice(
                &i32::try_from(*n)
                    .map_err(|_| format!("{n} does not fit an i32"))?
                    .to_le_bytes(),
            ),
            (Scalar::I64, CellValue::Signed(n)) => out.extend_from_slice(&n.to_le_bytes()),
            (Scalar::Fx, CellValue::Fx(fx)) => out.extend_from_slice(&fx.raw().to_le_bytes()),
            (Scalar::Id, CellValue::Id(raw)) => out.extend_from_slice(&raw.to_le_bytes()),
            _ => return Err(wrong()),
        }
        Ok(())
    }

    fn name(self) -> &'static str {
        match self {
            Scalar::Bool => "bool",
            Scalar::U8 => "u8",
            Scalar::U16 => "u16",
            Scalar::U32 => "u32",
            Scalar::U64 => "u64",
            Scalar::I32 => "i32",
            Scalar::I64 => "i64",
            Scalar::Fx => "Fx",
            Scalar::Id => "id",
        }
    }
}

/// The type of a saved column's cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellType {
    /// One scalar per cell.
    Scalar(Scalar),
    /// A history ring: `len` samples in storage order, then the head (`u16`).
    Ring { value: Scalar, len: u32 },
}

/// The saved type name of a history ring of `len` samples of type `value_ty`.
pub(crate) fn ring_type_name(value_ty: &str, len: u32) -> String {
    format!("Ring<{value_ty},{len}>")
}

impl CellType {
    /// The cell type named `ty` (as saved). A relation column holds ids
    /// whatever its id type is called.
    pub(crate) fn parse(ty: &str, is_relation: bool) -> Option<CellType> {
        if is_relation {
            return Some(CellType::Scalar(Scalar::Id));
        }
        if let Some(inner) = ty
            .strip_prefix("Ring<")
            .and_then(|rest| rest.strip_suffix('>'))
        {
            let (value, len) = inner.split_once(',')?;
            let len: u32 = len.parse().ok()?;
            if len == 0 || len as usize > MAX_HISTORY_LEN {
                return None;
            }
            return Some(CellType::Ring {
                value: Scalar::parse(value)?,
                len,
            });
        }
        Scalar::parse(ty).map(CellType::Scalar)
    }

    /// Bytes one cell takes.
    pub(crate) fn width(self) -> usize {
        match self {
            CellType::Scalar(scalar) => scalar.width(),
            CellType::Ring { value, len } => len as usize * value.width() + 2,
        }
    }

    /// Reads one cell from exactly `width()` bytes. A ring is
    /// `Series([slot_0 .. slot_N-1, Unsigned(head)])`: the storage order, not
    /// the oldest-first order [`parva_sim::Cell::to_value`] gives, so that the
    /// cell converts back to the same bytes.
    pub(crate) fn decode(self, cell: &[u8]) -> Result<CellValue, String> {
        match self {
            CellType::Scalar(scalar) => scalar.decode(cell),
            CellType::Ring { value, len } => {
                let sample = value.width();
                let slots = len as usize * sample;
                let head = u16::from_le_bytes([cell[slots], cell[slots + 1]]);
                if u32::from(head) >= len {
                    return Err(format!("ring head {head} is not below its length {len}"));
                }
                let mut values = Vec::with_capacity(len as usize + 1);
                for slot in cell[..slots].chunks_exact(sample) {
                    values.push(value.decode(slot)?);
                }
                values.push(CellValue::Unsigned(u64::from(head)));
                Ok(CellValue::Series(values))
            }
        }
    }

    /// The value a slot holds that no row occupies: what a table resets a
    /// removed row's cells to (`Default`; an id's default is the id that refers
    /// to no row, a ring's is a ring of default samples).
    pub(crate) fn default_value(self) -> CellValue {
        match self {
            CellType::Scalar(scalar) => scalar.zero(),
            CellType::Ring { .. } => CellValue::Series(Vec::new()),
        }
    }

    /// Appends the canonical bytes of `value`. A ring may also be given as the
    /// empty series, which stands for a ring of default samples with its head
    /// at slot 0 (what a freshly created ring holds).
    pub(crate) fn encode(self, value: &CellValue, out: &mut Vec<u8>) -> Result<(), String> {
        match (self, value) {
            (CellType::Scalar(scalar), value) => scalar.encode(value, out),
            (CellType::Ring { value: sample, len }, CellValue::Series(values)) => {
                if values.is_empty() {
                    let zero = sample.zero();
                    for _ in 0..len {
                        sample.encode(&zero, out)?;
                    }
                    out.extend_from_slice(&0u16.to_le_bytes());
                    return Ok(());
                }
                if values.len() != len as usize + 1 {
                    return Err(format!(
                        "a ring of {len} samples needs {} values (slots and head), got {}",
                        len + 1,
                        values.len()
                    ));
                }
                let (slots, head) = values.split_at(len as usize);
                for slot in slots {
                    sample.encode(slot, out)?;
                }
                let head = match head {
                    [CellValue::Unsigned(head)] => u16::try_from(*head)
                        .ok()
                        .filter(|head| u32::from(*head) < len)
                        .ok_or_else(|| format!("ring head {head} is not below its length {len}"))?,
                    _ => return Err("the last value of a ring is its head (unsigned)".into()),
                };
                out.extend_from_slice(&head.to_le_bytes());
                Ok(())
            }
            (CellType::Ring { .. }, other) => Err(format!("a ring cell cannot hold {other:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_round_trip_through_their_bytes() {
        for (ty, value) in [
            ("bool", CellValue::Bool(true)),
            ("u8", CellValue::Unsigned(200)),
            ("u16", CellValue::Unsigned(60_000)),
            ("u32", CellValue::Unsigned(4_000_000_000)),
            ("u64", CellValue::Unsigned(u64::MAX)),
            ("i32", CellValue::Signed(-7)),
            ("i64", CellValue::Signed(i64::MIN)),
            ("Fx", CellValue::Fx(Fx::from_int(-3))),
        ] {
            let kind = CellType::parse(ty, false).unwrap();
            let mut bytes = Vec::new();
            kind.encode(&value, &mut bytes).unwrap();
            assert_eq!(bytes.len(), kind.width(), "{ty}");
            assert_eq!(kind.decode(&bytes).unwrap(), value, "{ty}");
        }
        let id = CellType::parse("CountryId", true).unwrap();
        let mut bytes = Vec::new();
        id.encode(&CellValue::Id(0x0000_0002_0000_0005), &mut bytes)
            .unwrap();
        assert_eq!(
            id.decode(&bytes).unwrap(),
            CellValue::Id(0x0000_0002_0000_0005)
        );
    }

    #[test]
    fn a_value_that_does_not_fit_is_an_error_not_a_wrap() {
        let kind = CellType::parse("u8", false).unwrap();
        assert!(
            kind.encode(&CellValue::Unsigned(256), &mut Vec::new())
                .is_err()
        );
        assert!(kind.encode(&CellValue::Signed(1), &mut Vec::new()).is_err());
        let boolean = CellType::parse("bool", false).unwrap();
        assert!(boolean.decode(&[2]).is_err());
    }

    #[test]
    fn rings_keep_their_storage_order_and_head() {
        let ring = CellType::parse(&ring_type_name("u32", 3), false).unwrap();
        assert_eq!(ring.width(), 3 * 4 + 2);
        let value = CellValue::Series(vec![
            CellValue::Unsigned(7),
            CellValue::Unsigned(8),
            CellValue::Unsigned(9),
            CellValue::Unsigned(1),
        ]);
        let mut bytes = Vec::new();
        ring.encode(&value, &mut bytes).unwrap();
        assert_eq!(ring.decode(&bytes).unwrap(), value);
        let mut empty = Vec::new();
        ring.encode(&CellValue::Series(Vec::new()), &mut empty)
            .unwrap();
        assert_eq!(empty, vec![0; 14]);
        // A head past the ring is refused both ways.
        let mut bad = bytes.clone();
        bad[12] = 3;
        assert!(ring.decode(&bad).is_err());
        let too_far = CellValue::Series(vec![
            CellValue::Unsigned(0),
            CellValue::Unsigned(0),
            CellValue::Unsigned(0),
            CellValue::Unsigned(3),
        ]);
        assert!(ring.encode(&too_far, &mut Vec::new()).is_err());
    }

    #[test]
    fn unknown_and_malformed_type_names_are_refused() {
        assert!(CellType::parse("String", false).is_none());
        assert!(CellType::parse("Ring", false).is_none());
        assert!(CellType::parse("Ring<u32,0>", false).is_none());
        assert!(CellType::parse("Ring<u32,70000>", false).is_none());
        assert!(CellType::parse("Ring<String,3>", false).is_none());
    }
}
