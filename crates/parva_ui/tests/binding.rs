//! Acceptance 4: a bound panel is not rebuilt while the columns it reads are clean. The data
//! layer is exercised on its own first, without any widget.

mod common;

use std::collections::BTreeMap;

use common::settle;
use parva_ui::style::flex_column;
use parva_ui::taffy::Style;
use parva_ui::{
    Binding, BoundPanel, ColumnKey, ColumnVersion, Label, LabelSpec, Panel, PanelSpec, Snapshot, Ui,
};

const NAME: ColumnKey = ColumnKey(1);
const OWNER: ColumnKey = ColumnKey(2);
const TREASURY: ColumnKey = ColumnKey(3);

/// A snapshot of a few columns: values plus a version that moves on every write.
#[derive(Default)]
struct World {
    versions: BTreeMap<ColumnKey, ColumnVersion>,
    values: BTreeMap<ColumnKey, String>,
}

impl World {
    fn new() -> Self {
        let mut world = Self::default();
        world.write(NAME, "Roma");
        world.write(OWNER, "Senate");
        world.write(TREASURY, "120");
        world
    }

    fn write(&mut self, column: ColumnKey, value: &str) {
        *self.versions.entry(column).or_insert(0) += 1;
        self.values.insert(column, value.to_owned());
    }

    fn get(&self, column: ColumnKey) -> &str {
        &self.values[&column]
    }
}

impl Snapshot for World {
    fn column_version(&self, column: ColumnKey) -> ColumnVersion {
        self.versions.get(&column).copied().unwrap_or(0)
    }
}

#[test]
fn a_binding_runs_its_query_only_when_a_column_it_reads_changed() {
    let mut world = World::new();
    let mut binding = Binding::<String>::new(vec![NAME, OWNER]);
    assert!(binding.is_stale(&world), "never ran");
    assert!(binding.value().is_none());

    let value = binding.refresh(&world, |w| format!("{} / {}", w.get(NAME), w.get(OWNER)));
    assert_eq!(value.map(String::as_str), Some("Roma / Senate"));
    assert_eq!(binding.runs(), 1);

    // Nothing changed: the query does not run, whatever the caller passes.
    assert!(!binding.is_stale(&world));
    assert!(
        binding
            .refresh(&world, |_| unreachable!("query must not run"))
            .is_none()
    );

    // A column it does not read changed: still clean.
    world.write(TREASURY, "300");
    assert!(!binding.is_stale(&world));
    assert!(
        binding
            .refresh(&world, |_| unreachable!("query must not run"))
            .is_none()
    );
    assert_eq!(binding.runs(), 1);

    // A column it reads changed: the query runs once, then the binding is clean again.
    world.write(OWNER, "Carthage");
    assert!(binding.is_stale(&world));
    let value = binding.refresh(&world, |w| format!("{} / {}", w.get(NAME), w.get(OWNER)));
    assert_eq!(value.map(String::as_str), Some("Roma / Carthage"));
    assert_eq!(binding.runs(), 2);
    assert!(!binding.is_stale(&world));

    // Invalidating forces a run.
    binding.invalidate();
    assert!(binding.is_stale(&world));
}

fn build_panel(ui: &mut Ui) -> (BoundPanel<(String, String)>, parva_ui::taffy::NodeId) {
    let root = ui.root();
    let panel = Panel::build(
        ui.tree_mut(),
        root,
        &PanelSpec::new(Style {
            flex_grow: 1.0,
            ..flex_column()
        })
        .titled("Province"),
        1.0,
    );
    let body = panel.body();
    (BoundPanel::new(panel, vec![NAME, OWNER]), body)
}

fn refresh(
    ui: &mut Ui,
    panel: &mut BoundPanel<(String, String)>,
    world: &World,
    builds: &mut u32,
) -> bool {
    panel.update(
        ui.tree_mut(),
        world,
        |w| (w.get(NAME).to_owned(), w.get(OWNER).to_owned()),
        |tree, body, (name, owner)| {
            *builds += 1;
            Label::build(tree, body, &LabelSpec::new(format!("Name: {name}")), 1.0);
            Label::build(tree, body, &LabelSpec::new(format!("Owner: {owner}")), 1.0);
        },
    )
}

fn body_texts(ui: &Ui, body: parva_ui::taffy::NodeId) -> Vec<String> {
    (0..ui.tree().child_count(body))
        .filter_map(|i| ui.tree().child_at(body, i))
        .filter_map(|n| ui.tree().text(n).map(str::to_owned))
        .collect()
}

#[test]
fn the_panel_is_not_rebuilt_while_the_column_it_reads_is_clean() {
    let mut world = World::new();
    let mut ui = Ui::new(400.0, 300.0, 1.0);
    let (mut panel, body) = build_panel(&mut ui);
    let mut builds = 0;

    assert!(refresh(&mut ui, &mut panel, &world, &mut builds));
    settle(&mut ui, |_| {});
    assert_eq!(body_texts(&ui, body), vec!["Name: Roma", "Owner: Senate"]);
    assert_eq!(
        (builds, panel.rebuilds(), panel.binding().runs()),
        (1, 1, 1)
    );
    let nodes = ui.tree().node_count();

    // Ten frames in which only an unrelated column is written: no query, no rebuild.
    for tick in 0..10 {
        world.write(TREASURY, &format!("{}", 300 + tick));
        assert!(!refresh(&mut ui, &mut panel, &world, &mut builds));
    }
    assert_eq!(
        (builds, panel.rebuilds(), panel.binding().runs()),
        (1, 1, 1)
    );
    assert_eq!(ui.tree().node_count(), nodes);

    // The column it reads is written: exactly one rebuild, showing the new value.
    world.write(OWNER, "Carthage");
    assert!(refresh(&mut ui, &mut panel, &world, &mut builds));
    assert!(!refresh(&mut ui, &mut panel, &world, &mut builds));
    assert_eq!(body_texts(&ui, body), vec!["Name: Roma", "Owner: Carthage"]);
    assert_eq!(
        (builds, panel.rebuilds(), panel.binding().runs()),
        (2, 2, 2)
    );
    // The old content was removed, not piled up.
    assert_eq!(ui.tree().node_count(), nodes);
}
