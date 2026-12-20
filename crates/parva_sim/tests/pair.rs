//! Pair relations: `kind = Pair` tables are unique by their two key columns,
//! look up by pair in O(log n), list by first key, and stay ordinary state
//! (hashed, saved, snapshotted).

mod common;

use parva_sim::{
    AnyTable, ColumnParts, Fx, PairError, Reflect, RowId, Table, TableKind, TableParts, World,
    canonical_bytes,
};

use common::parts_of;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    treasury: Fx,
}

#[derive(Table)]
#[table(name = "opinion", id = OpinionId, kind = Pair, key = (from, to))]
struct Opinion {
    #[relation]
    from: CountryId,
    #[relation]
    to: CountryId,
    value: Fx,
    #[relation]
    mediator: CountryId,
}

#[derive(Table)]
#[table(name = "border", id = BorderId, kind = Pair, key = (a, b), symmetric)]
struct Border {
    #[relation]
    a: CountryId,
    #[relation]
    b: CountryId,
    length: u32,
}

fn countries(count: u32) -> (CountryTable, Vec<CountryId>) {
    let mut table = CountryTable::new();
    let ids = (0..count)
        .map(|n| {
            table
                .insert(Country {
                    treasury: Fx::from_int(i64::from(n)),
                })
                .unwrap()
        })
        .collect();
    (table, ids)
}

fn opinion(from: CountryId, to: CountryId, value: i64) -> Opinion {
    Opinion {
        from,
        to,
        value: Fx::from_int(value),
        mediator: CountryId::NONE,
    }
}

fn border(a: CountryId, b: CountryId, length: u32) -> Border {
    Border { a, b, length }
}

#[test]
fn reflection_says_which_columns_key_the_pair() {
    let meta = OpinionTable::table_meta();
    assert_eq!(meta.kind, TableKind::Pair);
    let pair = meta.pair.unwrap();
    assert_eq!(
        (pair.first, pair.second, pair.symmetric),
        ("from", "to", false)
    );
    assert!(BorderTable::table_meta().pair.unwrap().symmetric);
    assert_eq!(CountryTable::table_meta().pair, None);
    assert!(meta.histories.is_empty());
}

#[test]
fn a_pair_is_found_by_its_two_keys_and_direction_matters() {
    let (_, c) = countries(4);
    let mut opinions = OpinionTable::new();
    let ab = opinions.upsert(opinion(c[0], c[1], 10)).unwrap();
    let ba = opinions.upsert(opinion(c[1], c[0], -5)).unwrap();
    let ac = opinions.upsert(opinion(c[0], c[2], 3)).unwrap();
    assert_ne!(ab, ba);

    assert_eq!(opinions.find(c[0], c[1]), Some(ab));
    assert_eq!(opinions.find(c[1], c[0]), Some(ba));
    assert_eq!(opinions.find(c[0], c[3]), None);
    assert_eq!(
        opinions.get_pair(c[1], c[0]).map(|row| row.value),
        Some(Fx::from_int(-5))
    );
    assert_eq!(opinions.len(), 3);

    // Everything the first country holds an opinion of, by second key.
    assert_eq!(opinions.iter_from(c[0]).collect::<Vec<_>>(), [ab, ac]);
    assert_eq!(opinions.iter_from(c[1]).collect::<Vec<_>>(), [ba]);
    assert_eq!(opinions.iter_from(c[3]).count(), 0);
}

#[test]
fn upserting_a_known_pair_overwrites_the_row_in_place() {
    let (_, c) = countries(3);
    let mut opinions = OpinionTable::new();
    let id = opinions.upsert(opinion(c[0], c[1], 10)).unwrap();

    let again = opinions
        .upsert(Opinion {
            from: c[0],
            to: c[1],
            value: Fx::from_int(99),
            mediator: c[2],
        })
        .unwrap();
    assert_eq!(again, id);
    assert_eq!(opinions.len(), 1);
    assert_eq!(opinions.get_value(id), Some(Fx::from_int(99)));
    // A relation column that is not part of the key keeps its reverse index.
    assert_eq!(opinions.by_mediator(c[2]), [id]);
}

#[test]
fn a_none_key_is_refused() {
    let (_, c) = countries(2);
    let mut opinions = OpinionTable::new();
    assert_eq!(
        opinions.upsert(opinion(CountryId::NONE, c[1], 1)),
        Err(PairError::NoneKey)
    );
    assert_eq!(
        opinions.upsert(opinion(c[0], CountryId::NONE, 1)),
        Err(PairError::NoneKey)
    );
    assert!(opinions.is_empty());
    assert_eq!(opinions.slot_count(), 0, "nothing was allocated");
}

#[test]
fn removing_a_pair_frees_the_slot_and_the_key() {
    let (_, c) = countries(3);
    let mut opinions = OpinionTable::new();
    let ab = opinions.upsert(opinion(c[0], c[1], 1)).unwrap();
    opinions.upsert(opinion(c[0], c[2], 2)).unwrap();

    let removed = opinions.remove_pair(c[0], c[1]).unwrap();
    assert_eq!(removed.value, Fx::from_int(1));
    assert_eq!(opinions.find(c[0], c[1]), None);
    assert!(!opinions.contains(ab));
    assert!(opinions.remove_pair(c[0], c[1]).is_none());
    assert_eq!(opinions.iter_from(c[0]).count(), 1);

    // Removing by id works the same way, and the slot is recycled.
    let ac = opinions.find(c[0], c[2]).unwrap();
    assert!(opinions.remove(ac).is_some());
    assert_eq!(opinions.iter_from(c[0]).count(), 0);
    let reused = opinions.upsert(opinion(c[1], c[2], 7)).unwrap();
    assert!(reused.index() < 2 && reused.generation() > 0);
    assert_eq!(opinions.find(c[1], c[2]), Some(reused));
}

#[test]
fn a_recycled_country_is_not_the_country_the_pair_was_about() {
    let (mut table, c) = countries(2);
    let mut opinions = OpinionTable::new();
    opinions.upsert(opinion(c[0], c[1], 4)).unwrap();

    // Country 1 dies and its slot is reused by a new country.
    table.remove(c[1]).unwrap();
    let newcomer = table.insert(Country { treasury: Fx::ZERO }).unwrap();
    assert_eq!(newcomer.index(), c[1].index());
    assert_ne!(newcomer, c[1]);
    assert_eq!(opinions.find(c[0], newcomer), None);
    assert!(opinions.find(c[0], c[1]).is_some());
}

#[test]
fn a_symmetric_pair_is_one_row_whichever_way_it_is_written() {
    let (_, c) = countries(4);
    let mut borders = BorderTable::new();
    let ab = borders.upsert(border(c[1], c[0], 10)).unwrap();
    let again = borders.upsert(border(c[0], c[1], 20)).unwrap();
    assert_eq!(again, ab);
    assert_eq!(borders.len(), 1);

    // Stored smaller id first, found from either side.
    let row = borders.get(ab).unwrap();
    assert_eq!((row.a, row.b, row.length), (c[0], c[1], 20));
    assert_eq!(borders.find(c[0], c[1]), Some(ab));
    assert_eq!(borders.find(c[1], c[0]), Some(ab));

    let ac = borders.upsert(border(c[2], c[0], 5)).unwrap();
    // Every partner of a country, from either column.
    assert_eq!(borders.iter_from(c[0]).collect::<Vec<_>>(), [ab, ac]);
    assert_eq!(borders.iter_from(c[1]).collect::<Vec<_>>(), [ab]);
    assert_eq!(borders.iter_from(c[2]).collect::<Vec<_>>(), [ac]);
    assert_eq!(borders.iter_from(c[3]).count(), 0);

    // A country can border itself (an exclave): one entry, not two.
    let own = borders.upsert(border(c[3], c[3], 1)).unwrap();
    assert_eq!(borders.iter_from(c[3]).collect::<Vec<_>>(), [own]);

    // Removing from the other side removes both orientations.
    assert!(borders.remove_pair(c[1], c[0]).is_some());
    assert_eq!(borders.find(c[0], c[1]), None);
    assert_eq!(borders.find(c[1], c[0]), None);
    assert_eq!(borders.iter_from(c[1]).count(), 0);
    assert_eq!(borders.iter_from(c[0]).collect::<Vec<_>>(), [ac]);
}

#[test]
fn a_pair_table_hashes_and_snapshots_like_any_table() {
    let (_, c) = countries(3);
    let mut opinions = OpinionTable::new();
    opinions.upsert(opinion(c[0], c[1], 1)).unwrap();
    let mut world = World::new();
    world.insert(opinions).unwrap();
    let before = world.snapshot();
    let before_hash = world.hash();

    let table = world.table_mut::<OpinionTable>().unwrap();
    table.upsert(opinion(c[1], c[2], 2)).unwrap();
    table.remove_pair(c[0], c[1]).unwrap();

    assert_ne!(world.hash(), before_hash);
    assert_eq!(world.hash(), world.hash_from_scratch());
    // The snapshot still answers with the pair index of its moment.
    let old = before.table::<OpinionTable>().unwrap();
    assert!(old.find(c[0], c[1]).is_some());
    assert_eq!(old.find(c[1], c[2]), None);
    assert_eq!(before.hash(), before_hash);
}

#[test]
fn the_index_is_derived_data_and_does_not_enter_the_hash() {
    let (_, c) = countries(3);
    let mut a = OpinionTable::new();
    a.upsert(opinion(c[0], c[1], 1)).unwrap();
    a.upsert(opinion(c[1], c[2], 2)).unwrap();
    let mut b = a.clone();
    b.rebuild_indexes();
    assert_eq!(canonical_bytes(&a), canonical_bytes(&b));
    assert_eq!(a.state_hash(false), b.state_hash(false));
    assert_eq!(b.find(c[1], c[2]), a.find(c[1], c[2]));
}

#[test]
fn a_restored_pair_table_answers_like_the_original() {
    let (_, c) = countries(5);
    let mut opinions = OpinionTable::new();
    for from in 0..5usize {
        for to in 0..5usize {
            if from != to && (from + to) % 2 == 0 {
                opinions
                    .upsert(opinion(c[from], c[to], (from * 10 + to) as i64))
                    .unwrap();
            }
        }
    }
    opinions.remove_pair(c[0], c[2]).unwrap();

    let restored = OpinionTable::restore(&parts_of(&opinions)).unwrap();
    assert_eq!(canonical_bytes(&restored), canonical_bytes(&opinions));
    for from in &c {
        for to in &c {
            assert_eq!(restored.find(*from, *to), opinions.find(*from, *to));
        }
        assert_eq!(
            restored.iter_from(*from).collect::<Vec<_>>(),
            opinions.iter_from(*from).collect::<Vec<_>>()
        );
    }

    let mut borders = BorderTable::new();
    borders.upsert(border(c[3], c[1], 4)).unwrap();
    borders.upsert(border(c[0], c[0], 4)).unwrap();
    let restored = BorderTable::restore(&parts_of(&borders)).unwrap();
    assert_eq!(restored.find(c[1], c[3]), borders.find(c[3], c[1]));
    assert_eq!(restored.iter_from(c[3]).count(), 1);
}

/// `parts` with the cells of column `name` replaced by `edit`'s result.
fn with_column(parts: &TableParts, name: &str, edit: impl Fn(&mut Vec<u8>)) -> TableParts {
    let mut parts = parts.clone();
    let column: &mut ColumnParts = parts
        .columns
        .iter_mut()
        .find(|column| column.name == name)
        .unwrap();
    edit(&mut column.cells);
    parts
}

#[test]
fn a_save_that_breaks_the_pair_contract_is_refused() {
    let (_, c) = countries(3);
    let mut opinions = OpinionTable::new();
    opinions.upsert(opinion(c[0], c[1], 1)).unwrap();
    opinions.upsert(opinion(c[0], c[2], 2)).unwrap();
    let parts = parts_of(&opinions);

    // Row 1 made a copy of row 0's second key: the same pair twice.
    let duplicated = with_column(&parts, "to", |cells| {
        let first: Vec<u8> = cells[..8].to_vec();
        cells[8..16].copy_from_slice(&first);
    });
    let error = OpinionTable::restore(&duplicated).unwrap_err();
    assert!(error.0.contains("duplicate pair"), "{error}");

    // A NONE key.
    let none = with_column(&parts, "from", |cells| {
        cells[..8].copy_from_slice(&CountryId::NONE.to_raw().to_le_bytes());
    });
    let error = OpinionTable::restore(&none).unwrap_err();
    assert!(error.0.contains("NONE"), "{error}");

    // A symmetric pair stored larger id first.
    let mut borders = BorderTable::new();
    borders.upsert(border(c[0], c[1], 1)).unwrap();
    let unordered = with_column(&parts_of(&borders), "a", |cells| {
        cells[..8].copy_from_slice(&c[2].to_raw().to_le_bytes());
    });
    let error = BorderTable::restore(&unordered).unwrap_err();
    assert!(error.0.contains("smaller id first"), "{error}");
}

#[test]
fn key_columns_are_read_only() {
    let (_, c) = countries(2);
    let mut opinions = OpinionTable::new();
    let id = opinions.upsert(opinion(c[0], c[1], 1)).unwrap();
    // Reading is fine; writing a key would desynchronize the index, so the
    // generated table has no setter for it (see tests/ui/pair_key_setter.rs).
    assert_eq!(opinions.get_from(id), Some(c[0]));
    assert_eq!(opinions.get_to(id), Some(c[1]));
    assert_eq!(opinions.from_column().len(), 1);
}
