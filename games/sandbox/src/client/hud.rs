//! The top bar: the date, the tick, the world hash, the speed control, the map modes and save
//! and load.
//!
//! The world hash is what the manual check compares across a save, a restart and a load, so it is
//! always on screen.

use parva_ui::style::{Visual, flex_row, gap};
use parva_ui::taffy::{AlignItems, FlexWrap, NodeId, Style};
use parva_ui::{
    ActionId, Button, ButtonSpec, Label, LabelSpec, Panel, PanelSpec, SpeedControl, SpeedLabels,
    SpeedState, Ui,
};

use super::map_modes::ModeKind;

/// Pause button, then the five speed levels: six consecutive ids.
pub const ACTION_SPEED: ActionId = ActionId(100);
/// Levels of the speed control.
pub const SPEED_LEVELS: u8 = 5;
/// Select the political map mode.
pub const ACTION_MODE_POLITICAL: ActionId = ActionId(10);
/// Select the development map mode.
pub const ACTION_MODE_DEVELOPMENT: ActionId = ActionId(11);
/// Save the game.
pub const ACTION_SAVE: ActionId = ActionId(12);
/// Load the saved game.
pub const ACTION_LOAD: ActionId = ActionId(13);

/// What the bar shows.
#[derive(Clone, Copy, Debug)]
pub struct HudInfo<'a> {
    /// The date, as text.
    pub date: &'a str,
    /// The tick of the snapshot.
    pub tick: u64,
    /// The world hash of the snapshot.
    pub hash: u64,
    /// The country the player plays.
    pub player: &'a str,
    /// The last thing that happened (a command, a save), or empty.
    pub status: &'a str,
}

/// The nodes of the bar.
pub struct Hud {
    panel: Panel,
    date: Label,
    tick: Label,
    hash: Label,
    player: Label,
    status: Label,
    /// The pause button and the level buttons.
    pub speed: SpeedControl,
    political: Button,
    development: Button,
    save: Button,
    load: Button,
}

impl Hud {
    /// Builds the bar at the end of `parent`.
    pub fn build(ui: &mut Ui, parent: NodeId) -> Hud {
        let scale = ui.scale();
        let tree = ui.tree_mut();
        let panel = Panel::build(
            tree,
            parent,
            &PanelSpec::new(Style {
                flex_shrink: 0.0,
                ..Style::default()
            }),
            scale,
        );
        let wrap_row = |tree: &mut parva_ui::Tree, parent: NodeId| {
            tree.add_box(
                parent,
                Style {
                    flex_wrap: FlexWrap::Wrap,
                    align_items: AlignItems::CENTER,
                    gap: gap(14.0 * scale, 6.0 * scale),
                    ..flex_row()
                },
                Visual::default(),
            )
        };
        let info_row = wrap_row(tree, panel.body());
        let date = Label::build(tree, info_row, &LabelSpec::new("").bold(), scale);
        let tick = Label::build(tree, info_row, &LabelSpec::new("").muted(), scale);
        let hash = Label::build(tree, info_row, &LabelSpec::new("").muted(), scale);
        let player = Label::build(tree, info_row, &LabelSpec::new(""), scale);
        let status = Label::build(tree, info_row, &LabelSpec::new("").muted(), scale);

        let controls = wrap_row(tree, panel.body());
        let speed = SpeedControl::build(
            tree,
            controls,
            SpeedLabels::default(),
            SPEED_LEVELS,
            ACTION_SPEED,
            scale,
        );
        let political = Button::build(
            tree,
            controls,
            &ButtonSpec::new(ModeKind::Political.label(), ACTION_MODE_POLITICAL),
            scale,
        );
        let development = Button::build(
            tree,
            controls,
            &ButtonSpec::new(ModeKind::Development.label(), ACTION_MODE_DEVELOPMENT),
            scale,
        );
        let save = Button::build(tree, controls, &ButtonSpec::new("Save", ACTION_SAVE), scale);
        let load = Button::build(tree, controls, &ButtonSpec::new("Load", ACTION_LOAD), scale);
        Hud {
            panel,
            date,
            tick,
            hash,
            player,
            status,
            speed,
            political,
            development,
            save,
            load,
        }
    }

    /// The bar's card.
    pub fn node(&self) -> NodeId {
        self.panel.node()
    }

    /// The node showing the world hash (the manual check reads it).
    pub fn hash_node(&self) -> NodeId {
        self.hash.node()
    }

    /// The node showing the last status line.
    pub fn status_node(&self) -> NodeId {
        self.status.node()
    }

    /// The save button.
    pub fn save_button(&self) -> &Button {
        &self.save
    }

    /// The load button.
    pub fn load_button(&self) -> &Button {
        &self.load
    }

    /// Shows `info`. Nodes whose text did not change are left alone.
    pub fn show(&self, ui: &mut Ui, info: &HudInfo<'_>) {
        let tree = ui.tree_mut();
        self.date.set_text(tree, &format!("Date {}", info.date));
        self.tick.set_text(tree, &format!("Tick {}", info.tick));
        self.hash
            .set_text(tree, &format!("Hash {:#018x}", info.hash));
        self.player
            .set_text(tree, &format!("Playing {}", info.player));
        self.status.set_text(tree, info.status);
    }

    /// Marks the button of the active map mode.
    pub fn show_mode(&mut self, ui: &mut Ui, mode: ModeKind) {
        let tree = ui.tree_mut();
        self.political
            .set_selected(tree, mode == ModeKind::Political);
        self.development
            .set_selected(tree, mode == ModeKind::Development);
    }

    /// Shows the speed the host runs at.
    pub fn show_speed(&mut self, ui: &mut Ui, state: SpeedState) {
        self.speed.set_state(ui.tree_mut(), state);
    }
}
