//! The widget kinds the engine registers: what `panel`, `label`, `rich_label`, `button`,
//! `icon`, `list`, `table`, `speed_control`, `event_window` and `notification_list` mean in a
//! definition.
//!
//! Each kind builds the same widgets a program builds by hand, so a tree made from a
//! definition has the layout of one built in code.

use std::collections::BTreeMap;

use crate::Ui;
use crate::def::TextDef;
use crate::def::number;
use crate::input::{ActionId, TableId};
use crate::localize::{TextSrc, parse_markup};
use crate::registry::{Built, Driver, NodeState, WidgetBuilder, WidgetCx};
use crate::resolve::{SourceKind, SourceRef};
use crate::rich::RichSpec;
use crate::style::{Visual, flex_column, pal};
use crate::widgets::{
    Button, ButtonSpec, Label, LabelSpec, Panel, PanelSpec, SpeedControl, SpeedLabels, Table,
    TableColumn, TableSpec, event_window, notifications,
};
use parva_l10n::Localization;
use serde::Deserialize;

/// Registers the engine's kinds.
pub(crate) fn register(registry: &mut BTreeMap<String, WidgetBuilder>) {
    let kinds: [(&str, WidgetBuilder); 10] = [
        ("panel", panel),
        ("label", label),
        ("rich_label", rich_label),
        ("button", button),
        ("icon", icon),
        ("list", list),
        ("table", table),
        ("speed_control", speed_control),
        ("event_window", event_window::build),
        ("notification_list", notifications::build),
    ];
    for (name, builder) in kinds {
        registry.insert(name.to_owned(), builder);
    }
}

fn panel(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let scale = cx.scale();
    let mut spec = PanelSpec::new(cx.placement.clone());
    // A localised title starts empty; the first update fills it in.
    spec.title = cx.text.is_some().then(|| cx.initial_text());
    let panel = Panel::build(cx.ui.tree_mut(), cx.parent, &spec, scale);
    Ok(Built {
        body: Some(panel.body()),
        text: panel.title_node(),
        ..Built::leaf(panel.node())
    })
}

fn label(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let scale = cx.scale();
    let spec = LabelSpec::new(cx.initial_text());
    let label = Label::build(cx.ui.tree_mut(), cx.parent, &spec, scale);
    Ok(Built {
        text: Some(label.node()),
        ..Built::leaf(label.node())
    })
}

fn rich_label(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let scale = cx.scale();
    // A literal is markup as written; a localised text is formatted and parsed by the update.
    let marked = parse_markup(&cx.initial_text());
    let spec = RichSpec::from_marked(&marked, cx.theme, 14.0 * scale, pal::TEXT);
    let placement = cx.placement.clone();
    let node = cx
        .ui
        .tree_mut()
        .add_rich(cx.parent, placement, Visual::default(), spec);
    Ok(Built {
        text: Some(node),
        ..Built::leaf(node)
    })
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
struct ButtonProps {
    width: Option<f32>,
}

fn button(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: ButtonProps = cx.props()?;
    let scale = cx.scale();
    let mut spec = ButtonSpec::new(cx.initial_text(), ActionId(0));
    spec.width = props.width;
    let button = Button::build(cx.ui.tree_mut(), cx.parent, &spec, scale);
    let node = button.node();
    Ok(Built {
        text: Some(button.label_node()),
        button: Some(button),
        ..Built::leaf(node)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IconProps {
    name: String,
    size: Option<f32>,
}

fn icon(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: IconProps = cx.props()?;
    if let Some(size) = props.size {
        number("size", size, 1.0)?;
    }
    let scale = cx.scale();
    let Some(color) = cx.theme.icon_color(&props.name) else {
        return Err(format!("the theme has no icon `{}`", props.name));
    };
    let side = props.size.unwrap_or(16.0) * scale;
    let mut style = cx.placement.clone();
    style.size = crate::style::size(side, side);
    style.flex_shrink = 0.0;
    let visual = Visual {
        bg: Some(color),
        radius: 3.0 * scale,
        ..Visual::default()
    };
    let node = cx.ui.tree_mut().add_box(cx.parent, style, visual);
    Ok(Built::leaf(node))
}

fn list(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let mut style = cx.placement.clone();
    if cx.style.direction.is_none() {
        style.flex_direction = flex_column().flex_direction;
    }
    let node = cx
        .ui
        .tree_mut()
        .add_box(cx.parent, style, Visual::default());
    Ok(Built {
        body: Some(node),
        ..Built::leaf(node)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ColumnProps {
    title: TextDef,
    width: f32,
    sortable: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableProps {
    columns: Vec<ColumnProps>,
    source: String,
    row_height: Option<f32>,
    header_height: Option<f32>,
    text_size: Option<f32>,
}

fn table(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: TableProps = cx.props()?;
    for (name, value) in [
        ("row_height", props.row_height),
        ("header_height", props.header_height),
        ("text_size", props.text_size),
    ] {
        if let Some(value) = value {
            number(name, value, 1.0)?;
        }
    }
    for column in &props.columns {
        number("width", column.width, 1.0)?;
    }
    if cx.lookup.source_kind(&props.source) != Some(SourceKind::Rows) {
        return Err(format!("unknown row source `{}`", props.source));
    }
    let mut titles = Vec::new();
    let mut columns = Vec::new();
    for column in &props.columns {
        let (title, text) = match &column.title {
            TextDef::Literal(text) => (TextSrc::Literal(text.clone()), text.clone()),
            TextDef::Message(message) if message.args.is_empty() => {
                (TextSrc::Key(message.key.clone()), String::new())
            }
            TextDef::Message(_) => return Err("a column title takes no arguments".to_owned()),
        };
        titles.push(title);
        let mut spec = TableColumn::new(text, column.width);
        if column.sortable == Some(false) {
            spec = spec.unsortable();
        }
        columns.push(spec);
    }
    let mut spec = TableSpec::new(columns);
    if let Some(height) = props.row_height {
        spec.row_height = height;
    }
    if let Some(height) = props.header_height {
        spec.header_height = height;
    }
    if let Some(size) = props.text_size {
        spec.text_size = size;
    }
    let placement = cx.placement.clone();
    let id = cx.ui.add_table(cx.parent, placement, &spec);
    let node = cx
        .ui
        .table(id)
        .map(|table| table.node())
        .ok_or_else(|| "the table was not created".to_owned())?;
    Ok(Built {
        driver: Some(Box::new(TableDriver {
            id,
            titles,
            source: props.source,
            seen: None,
        })),
        ..Built::leaf(node)
    })
}

struct TableDriver {
    id: TableId,
    titles: Vec<TextSrc>,
    source: String,
    seen: Option<u64>,
}

impl Driver for TableDriver {
    fn source(&self) -> Option<(SourceKind, &str)> {
        Some((SourceKind::Rows, &self.source))
    }

    fn drive(&mut self, ui: &mut Ui, source: SourceRef<'_>, l10n: &Localization) {
        if self.seen != Some(l10n.version()) {
            self.seen = Some(l10n.version());
            for (column, title) in self.titles.iter().enumerate() {
                let text = match title {
                    TextSrc::Literal(text) => text.clone(),
                    TextSrc::Key(key) => l10n.format(key, &[]),
                };
                ui.set_table_title(self.id, column, &text);
            }
        }
        if let SourceRef::Rows(rows) = source {
            ui.update_table(self.id, rows);
        }
    }

    fn save(&self, ui: &Ui) -> NodeState {
        let table = ui.table(self.id);
        NodeState {
            sort: table.and_then(|table| table.sort()),
            scroll: table.map(|table| table.scroll()),
            ..NodeState::default()
        }
    }

    fn restore(&mut self, ui: &mut Ui, state: &NodeState) {
        // The new definition may have fewer columns than the old one: a sort order on a column
        // that is gone is dropped, not carried.
        let columns = ui.table(self.id).map_or(0, Table::column_count);
        if let Some(sort) = state.sort.filter(|(column, _)| *column < columns) {
            ui.set_table_sort(self.id, Some(sort));
        }
        if let Some(scroll) = state.scroll {
            ui.scroll_table_to(self.id, scroll);
        }
    }

    fn teardown(&mut self, ui: &mut Ui) {
        ui.remove_table(self.id);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpeedProps {
    first_action: u32,
    levels: Option<u8>,
    pause: Option<String>,
    resume: Option<String>,
}

fn speed_control(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let props: SpeedProps = cx.props()?;
    let Some(id) = cx.id else {
        return Err(
            "a speed control needs an `id`, the application reaches it by that name".to_owned(),
        );
    };
    let defaults = SpeedLabels::default();
    let labels = SpeedLabels {
        pause: props.pause.unwrap_or(defaults.pause),
        resume: props.resume.unwrap_or(defaults.resume),
    };
    let scale = cx.scale();
    let control = SpeedControl::build(
        cx.ui.tree_mut(),
        cx.parent,
        labels,
        props.levels.unwrap_or(3),
        ActionId(props.first_action),
        scale,
    );
    let node = control.node();
    Ok(Built {
        driver: Some(Box::new(SpeedDriver {
            id: id.to_owned(),
            node,
            control: Some(control),
        })),
        ..Built::leaf(node)
    })
}

struct SpeedDriver {
    id: String,
    node: taffy::NodeId,
    /// Held until the definition goes live, then handed to the UI under `id`.
    control: Option<SpeedControl>,
}

impl Driver for SpeedDriver {
    fn commit(&mut self, ui: &mut Ui) {
        if let Some(control) = self.control.take() {
            ui.speeds.insert(self.id.clone(), control);
        }
    }

    fn save(&self, ui: &Ui) -> NodeState {
        NodeState {
            speed: ui.speeds.get(&self.id).map(SpeedControl::state),
            ..NodeState::default()
        }
    }

    fn restore(&mut self, ui: &mut Ui, state: &NodeState) {
        if let Some(speed) = state.speed {
            ui.set_speed_state(&self.id, speed);
        }
    }

    fn teardown(&mut self, ui: &mut Ui) {
        if ui
            .speeds
            .get(&self.id)
            .is_some_and(|control| control.node() == self.node)
        {
            ui.speeds.remove(&self.id);
        }
    }
}
