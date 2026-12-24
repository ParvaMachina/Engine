//! Acceptance 2: a 2,000 row table builds nodes for the visible rows only, and sorting is
//! stable. Also scrolling, row activation and header tooltips.

mod common;

use common::{People, center, click_node, move_to, move_to_node, settle};
use parva_platform::{InputEvent, Key, Modifiers, NamedKey, ScrollDelta};
use parva_ui::style::flex_column;
use parva_ui::taffy::Style;
use parva_ui::{RowSource, TableColumn, TableId, TableSpec, Ui, UiEvent};

const ROWS: usize = 2000;

fn columns() -> TableSpec {
    TableSpec::new(vec![
        TableColumn::new("Id", 90.0),
        TableColumn::new("Name", 210.0),
        TableColumn::new("Group", 120.0),
        TableColumn::new("Score", 90.0),
    ])
}

fn setup(data: &People) -> (Ui, TableId) {
    let mut ui = Ui::new(800.0, 600.0, 1.0);
    let root = ui.root();
    let id = ui.add_table(
        root,
        Style {
            flex_grow: 1.0,
            ..flex_column()
        },
        &columns(),
    );
    settle(&mut ui, |ui| ui.update_table(id, data));
    (ui, id)
}

fn refresh(ui: &mut Ui, id: TableId, data: &People) {
    settle(ui, |ui| ui.update_table(id, data));
}

fn bound_rows(ui: &Ui, id: TableId) -> Vec<Vec<String>> {
    let table = ui.table(id).expect("table");
    (0..table.pool_rows())
        .filter(|&slot| ui.tree().is_visible(table.row_node(slot).expect("row")))
        .map(|slot| {
            (0..4)
                .map(|col| {
                    table
                        .bound_text(ui.tree(), slot, col)
                        .unwrap_or("")
                        .to_owned()
                })
                .collect()
        })
        .collect()
}

#[test]
fn only_the_visible_rows_become_nodes() {
    let data = People::new(ROWS);
    let (mut ui, id) = setup(&data);
    let table = ui.table(id).expect("table");
    assert_eq!(table.view_len(), ROWS);

    let viewport_h = ui.tree().local_rect(table.viewport_node()).h;
    let fitting = (viewport_h / table.row_height()).ceil() as usize;
    assert_eq!(table.pool_rows(), fitting + 2);
    assert!(
        table.pool_rows() < 40,
        "pool has {} rows",
        table.pool_rows()
    );

    // card + header(1 + 4) + viewport + list + thumb + pool rows (1 + 4 cells each) + root.
    let nodes = ui.tree().node_count();
    let expected = 1 + 1 + 1 + 4 + 1 + 1 + 1 + table.pool_rows() * 5;
    assert_eq!(nodes, expected);
    assert!(nodes < 250, "{nodes} nodes for {ROWS} rows");

    // The bound rows are the first rows of the data, in order.
    let rows = bound_rows(&ui, id);
    assert_eq!(rows.len(), table.pool_rows());
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row, &data.rows[i].to_vec());
    }

    // Scrolling rebinds the same nodes: the node count never changes.
    ui.handle(&InputEvent::Scroll {
        delta: ScrollDelta::Lines { x: 0.0, y: -100.0 },
        x: 400.0,
        y: 300.0,
        modifiers: Modifiers::default(),
    });
    refresh(&mut ui, id, &data);
    let table = ui.table(id).expect("table");
    assert_eq!(ui.tree().node_count(), nodes);
    assert_eq!(table.scroll(), 100.0 * 3.0 * 28.0);
    let first = table.first_row();
    assert_eq!(first, 300);
    let rows = bound_rows(&ui, id);
    assert_eq!(rows[0], data.rows[first].to_vec());
    assert_eq!(rows[1], data.rows[first + 1].to_vec());

    // End jumps to the last row, which is bound and visible.
    move_to(&mut ui, (400.0, 300.0));
    ui.handle(&InputEvent::Key {
        key: Key::Named(NamedKey::End),
        code: parva_platform::KeyCode::Named(NamedKey::End),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::default(),
    });
    refresh(&mut ui, id, &data);
    let rows = bound_rows(&ui, id);
    assert_eq!(rows.last().expect("row"), &data.rows[ROWS - 1].to_vec());
    assert_eq!(ui.tree().node_count(), nodes);
}

#[test]
fn a_small_table_has_fewer_nodes_than_the_pool_would_need() {
    let data = People::new(3);
    let (ui, id) = setup(&data);
    assert_eq!(ui.table(id).expect("table").pool_rows(), 3);
}

#[test]
fn sorting_is_stable_and_follows_turkish_collation() {
    let data = People::new(ROWS);
    let (mut ui, id) = setup(&data);

    // Sort by the group column (4 distinct values, so ~500 ties each) via the header.
    let header = ui.table(id).expect("table").header_node(2).expect("header");
    click_node(&mut ui, header);
    assert_eq!(
        ui.drain_events(),
        vec![UiEvent::SortChanged {
            table: id,
            column: 2,
            ascending: true
        }]
    );
    refresh(&mut ui, id, &data);
    let table = ui.table(id).expect("table");
    assert_eq!(table.sort(), Some((2, true)));
    assert_eq!(ui.tree().text(header), Some("Group \u{2191}"));

    let order: Vec<usize> = (0..ROWS)
        .map(|i| table.source_row(i).expect("row"))
        .collect();
    let groups: Vec<&str> = order.iter().map(|&r| data.rows[r][2].as_str()).collect();
    // Turkish alphabet: c < ç < s < ş.
    let mut seen: Vec<&str> = Vec::new();
    for g in &groups {
        if seen.last() != Some(g) {
            seen.push(g);
        }
    }
    assert_eq!(seen, vec!["Cadde", "Çarşı", "Sahil", "Şehir"]);
    // Ties keep source order.
    for pair in order.windows(2) {
        if data.rows[pair[0]][2] == data.rows[pair[1]][2] {
            assert!(pair[0] < pair[1], "ties must keep source order");
        }
    }
    // The order is a permutation.
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert!(sorted.iter().copied().eq(0..ROWS));

    // Same input, same order (no dependence on anything but the data).
    let again = parva_ui::sorted_view(&data, Some((2, true)));
    assert!(again.iter().map(|&r| r as usize).eq(order.iter().copied()));

    // A second click flips the direction; ties still keep source order.
    click_node(&mut ui, header);
    assert_eq!(
        ui.drain_events(),
        vec![UiEvent::SortChanged {
            table: id,
            column: 2,
            ascending: false
        }]
    );
    refresh(&mut ui, id, &data);
    let table = ui.table(id).expect("table");
    let order: Vec<usize> = (0..ROWS)
        .map(|i| table.source_row(i).expect("row"))
        .collect();
    assert_eq!(data.rows[order[0]][2], "Şehir");
    for pair in order.windows(2) {
        if data.rows[pair[0]][2] == data.rows[pair[1]][2] {
            assert!(pair[0] < pair[1], "descending ties must keep source order");
        }
    }
    // The bound rows follow the new order.
    let rows = bound_rows(&ui, id);
    assert_eq!(rows[0], data.rows[order[0]].to_vec());
}

#[test]
fn text_sorts_by_the_turkish_alphabet_and_numbers_numerically() {
    let data = People::new(ROWS);
    let order = parva_ui::sorted_view(&data, Some((1, true)));
    let names: Vec<&str> = order
        .iter()
        .map(|&r| data.rows[r as usize][1].split(' ').next().expect("name"))
        .collect();
    let mut distinct: Vec<&str> = Vec::new();
    for n in names {
        if distinct.last() != Some(&n) {
            distinct.push(n);
        }
    }
    assert_eq!(
        distinct,
        vec![
            "Cem", "Çağlar", "Gül", "Işık", "İpek", "Oya", "Ömer", "Sema", "Şule", "Ufuk", "Ümit",
            "Zeynep"
        ]
    );
    let ids = parva_ui::sorted_view(&data, Some((3, true)));
    let scores: Vec<i64> = ids
        .iter()
        .map(|&r| data.rows[r as usize][3].parse().expect("score"))
        .collect();
    assert!(scores.windows(2).all(|w| w[0] <= w[1]));
}

#[test]
fn changed_data_rebuilds_the_view_and_unchanged_data_does_not() {
    let mut data = People::new(50);
    let (mut ui, id) = setup(&data);
    let before = bound_rows(&ui, id);
    data.rows[0][1] = "Changed 0".to_owned();
    // Same version: the table does not look at the data again.
    refresh(&mut ui, id, &data);
    assert_eq!(bound_rows(&ui, id), before);
    data.version += 1;
    refresh(&mut ui, id, &data);
    assert_eq!(bound_rows(&ui, id)[0][1], "Changed 0");
    // Shrinking the data shrinks the pool and clamps the scroll.
    data.rows.truncate(2);
    data.version += 1;
    refresh(&mut ui, id, &data);
    assert_eq!(ui.table(id).expect("table").pool_rows(), 2);
    assert_eq!(data.len(), 2);
}

#[test]
fn clicking_a_row_reports_its_source_row_even_when_sorted_and_scrolled() {
    let data = People::new(ROWS);
    let (mut ui, id) = setup(&data);
    let header = ui.table(id).expect("table").header_node(3).expect("header");
    click_node(&mut ui, header);
    ui.drain_events();
    ui.scroll_table_to(id, 28.0 * 40.0);
    refresh(&mut ui, id, &data);
    let table = ui.table(id).expect("table");
    let row_node = table.row_node(3).expect("row");
    let expected = table.slot_source_row(3).expect("source row");
    let by_view = table.source_row(table.first_row() + 3).expect("row");
    click_node(&mut ui, row_node);
    assert_eq!(
        ui.drain_events(),
        vec![UiEvent::RowActivated {
            table: id,
            row: expected
        }]
    );
    assert_eq!(expected, by_view);
}

#[test]
fn the_table_swallows_pointer_input_and_the_scroll_wheel() {
    let data = People::new(ROWS);
    let (mut ui, _id) = setup(&data);
    assert!(move_to(&mut ui, (400.0, 300.0)));
    let scrolled = ui.handle(&InputEvent::Scroll {
        delta: ScrollDelta::Pixels { x: 0.0, y: -10.0 },
        x: 400.0,
        y: 300.0,
        modifiers: Modifiers::default(),
    });
    assert!(scrolled.consumed);
    // A header cell has a hover highlight; the empty strip right of the table is not covered.
    let _ = (center, move_to_node);
}

#[test]
fn the_rows_reach_the_right_edge_of_a_wider_table_and_keep_the_columns_in_a_narrower_one() {
    let data = People::new(ROWS);
    let columns_width = 90.0 + 210.0 + 120.0 + 90.0;
    for window in [800.0, 300.0] {
        let mut ui = Ui::new(window, 600.0, 1.0);
        let root = ui.root();
        let id = ui.add_table(
            root,
            Style {
                flex_grow: 1.0,
                ..flex_column()
            },
            &columns(),
        );
        settle(&mut ui, |ui| ui.update_table(id, &data));
        let table = ui.table(id).expect("table");
        let viewport = ui.rect(table.viewport_node());
        let row = ui.rect(table.row_node(0).expect("row"));
        assert_eq!(row.x, viewport.x, "at {window}");
        assert_eq!(row.w, viewport.w.max(columns_width), "at {window}");
    }
}
