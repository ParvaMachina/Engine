//! Reflection: a table read through `AnyTable::visit_dyn` and its column metadata, with no knowledge
//! of the row type.

#![allow(dead_code, missing_docs)]

use parva_devtools::{decode_table, format_cell};
use parva_sim::{AnyTable, Fx, Table};

#[derive(Table)]
#[table(name = "farm", id = FarmId, kind = Static)]
pub struct Farm {
    pub acres: u32,
    pub yield_rate: Fx,
    pub debt: i64,
    pub tiny: u8,
    pub open: bool,
    #[relation]
    pub neighbour: FarmId,
}

fn table() -> FarmTable {
    let mut farms = FarmTable::new();
    let first = farms
        .insert(Farm {
            acres: 40,
            yield_rate: Fx::from_ratio(3, 2),
            debt: -250,
            tiny: 7,
            open: true,
            neighbour: FarmId::NONE,
        })
        .expect("a row");
    farms
        .insert(Farm {
            acres: 90,
            yield_rate: Fx::from_int(2),
            debt: 0,
            tiny: 255,
            open: false,
            neighbour: first,
        })
        .expect("a row");
    farms
}

#[test]
fn every_canonical_column_decodes_by_its_type() {
    let farms = table();
    let decoded = decode_table(&farms as &dyn AnyTable);
    assert_eq!(decoded.name, "farm");
    assert_eq!(decoded.rows, 2);
    assert!(decoded.columns.iter().all(|column| column.ok));

    let by_name = |name: &str| {
        decoded
            .columns
            .iter()
            .find(|column| column.name == name)
            .unwrap_or_else(|| panic!("column {name}"))
    };
    assert_eq!(format_cell(by_name("acres"), 0), "40");
    assert_eq!(format_cell(by_name("acres"), 1), "90");
    assert_eq!(format_cell(by_name("yield_rate"), 0), "1.5");
    assert_eq!(format_cell(by_name("yield_rate"), 1), "2");
    assert_eq!(format_cell(by_name("debt"), 0), "-250");
    assert_eq!(format_cell(by_name("tiny"), 1), "255");
    assert_eq!(format_cell(by_name("open"), 0), "true");
    assert_eq!(format_cell(by_name("open"), 1), "false");
    // A relation shows the slot it points at, or none.
    assert_eq!(by_name("neighbour").relation, Some("farm"));
    assert_eq!(format_cell(by_name("neighbour"), 0), "none");
    assert_eq!(format_cell(by_name("neighbour"), 1), "0");
}

#[test]
fn the_allocator_columns_come_with_the_table() {
    let decoded = decode_table(&table() as &dyn AnyTable);
    let names: Vec<&str> = decoded.columns.iter().map(|column| column.name).collect();
    assert!(names.contains(&"$generations"), "{names:?}");
    assert!(names.contains(&"$links"), "{names:?}");
}

#[test]
fn a_table_larger_than_one_chunk_decodes_across_chunks() {
    let mut farms = FarmTable::new();
    // More rows than the 1,024 of a chunk, so the decoder has to walk several.
    for n in 0..2_500u32 {
        farms
            .insert(Farm {
                acres: n,
                yield_rate: Fx::ZERO,
                debt: i64::from(n) * -3,
                tiny: (n % 256) as u8,
                open: n % 2 == 0,
                neighbour: FarmId::NONE,
            })
            .expect("a row");
    }
    let decoded = decode_table(&farms as &dyn AnyTable);
    assert_eq!(decoded.rows, 2_500);
    let acres = decoded
        .columns
        .iter()
        .find(|column| column.name == "acres")
        .expect("acres");
    assert!(acres.ok);
    assert_eq!(format_cell(acres, 0), "0");
    assert_eq!(format_cell(acres, 1_023), "1023");
    assert_eq!(format_cell(acres, 1_024), "1024");
    assert_eq!(format_cell(acres, 2_499), "2499");
    let debt = decoded
        .columns
        .iter()
        .find(|column| column.name == "debt")
        .expect("debt");
    assert_eq!(format_cell(debt, 2_499), (-7_497).to_string());
}

// --- history rings --------------------------------------------------------------------------

use parva_devtools::{format_series, series_floats};
use parva_sim::{CellValue, HistoryEvery, HistoryTable};

#[derive(Table)]
#[table(name = "nation", id = NationId, kind = Dynamic)]
pub struct Nation {
    #[history(len = 4, every = "monthly")]
    pub treasury: Fx,
    pub name_len: u32,
}

fn nations() -> NationTable {
    let mut table = NationTable::new();
    for (treasury, name_len) in [(1, 5), (2, 6)] {
        table
            .insert(Nation {
                treasury: Fx::from_int(treasury),
                name_len,
            })
            .expect("a row");
    }
    table
}

#[test]
fn a_history_ring_decodes_as_a_series_not_as_a_number() {
    let mut table = nations();
    for _ in 0..2 {
        table.sample_history(HistoryEvery::Monthly);
        let ids: Vec<NationId> = table.ids().collect();
        for id in ids {
            let now = table.get_treasury(id).expect("a value");
            table.set_treasury(id, now + Fx::ONE);
        }
    }
    let decoded = decode_table(&table as &dyn AnyTable);
    assert!(decoded.columns.iter().all(|column| column.ok));
    assert_eq!(decoded.rows, 2);
    let ring = decoded
        .columns
        .iter()
        .find(|column| column.name == "treasury_history")
        .expect("the ring column");
    assert_eq!(ring.ty, "Ring");
    assert_eq!(ring.series.len(), 2, "one series per row");
    // Row 0 sampled 1 and 2 (the ring has 4 slots, the older two are still the default).
    let newest: Vec<String> = ring.series[0]
        .iter()
        .rev()
        .take(2)
        .map(|sample| match sample {
            CellValue::Fx(value) => value.to_string(),
            other => panic!("not a fixed-point sample: {other:?}"),
        })
        .collect();
    assert_eq!(newest, ["2", "1"]);
    assert_eq!(ring.values[0], 4, "the count of samples the ring holds");
    assert_eq!(format_cell(ring, 0), "0 0 1 2 (4 samples)");
    assert_eq!(format_cell(ring, 1), "0 0 2 3 (4 samples)");
    assert_eq!(series_floats(&ring.series[1]), [0.0, 0.0, 2.0, 3.0]);
    assert_eq!(format_series(&ring.series[0][..0]), "empty");

    // The plain column next to it still decodes by its bytes.
    let plain = decoded
        .columns
        .iter()
        .find(|column| column.name == "name_len")
        .expect("name_len");
    assert_eq!(format_cell(plain, 1), "6");
}
