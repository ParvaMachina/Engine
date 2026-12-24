//! The game-speed control: a pause button and a row of speed levels.
//!
//! The widget shows a [`SpeedState`] and turns clicks into [`UiEvent::Action`](crate::UiEvent)s
//! with consecutive action ids; [`SpeedControl::decode`] maps an id back to a
//! [`SpeedRequest`]. Changing the speed is the host's decision: the application turns a request
//! into a command and later feeds the resulting state back through
//! [`SpeedControl::set_state`].

use taffy::{AlignItems, NodeId};

use crate::input::ActionId;
use crate::style::{Visual, flex_row, gap};
use crate::tree::Tree;
use crate::widgets::button::{Button, ButtonSpec};

/// The speed the simulation runs at, as the UI shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeedState {
    /// The simulation is paused.
    pub paused: bool,
    /// The speed level, `1..=levels`.
    pub level: u8,
}

/// What a click on the control asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedRequest {
    /// Pause when running, resume when paused.
    TogglePause,
    /// Run at this level (and resume when paused).
    SetLevel(u8),
}

/// The words on the pause button.
#[derive(Clone, Debug)]
pub struct SpeedLabels {
    /// Shown while the simulation runs; clicking pauses it.
    pub pause: String,
    /// Shown while it is paused; clicking resumes it.
    pub resume: String,
}

impl Default for SpeedLabels {
    fn default() -> Self {
        Self {
            pause: "Pause".to_owned(),
            resume: "Resume".to_owned(),
        }
    }
}

/// The pause button and the level buttons.
#[derive(Clone, Debug)]
pub struct SpeedControl {
    root: NodeId,
    pause: Button,
    levels: Vec<Button>,
    labels: SpeedLabels,
    state: SpeedState,
}

impl SpeedControl {
    /// Adds the control at the end of `parent`. The pause button gets `first_action`, level `n`
    /// gets `first_action + n`; `levels` is clamped to `1..=9` and, near `u32::MAX`, to the ids
    /// that still fit.
    pub fn build(
        tree: &mut Tree,
        parent: NodeId,
        labels: SpeedLabels,
        levels: u8,
        first_action: ActionId,
        scale: f32,
    ) -> Self {
        // Level `n` uses `first_action + n`: keep every id representable.
        let room = u8::try_from(u32::MAX - first_action.0).unwrap_or(u8::MAX);
        let levels = levels.clamp(1, 9).min(room);
        let root = tree.add_box(
            parent,
            taffy::Style {
                align_items: AlignItems::CENTER,
                gap: gap(6.0 * scale, 0.0),
                flex_shrink: 0.0,
                ..flex_row()
            },
            Visual::default(),
        );
        let pause = Button::build(
            tree,
            root,
            &ButtonSpec::new(labels.pause.clone(), first_action).with_width(88.0),
            scale,
        );
        let level_buttons = (1..=levels)
            .map(|level| {
                let action = ActionId(first_action.0 + u32::from(level));
                Button::build(
                    tree,
                    root,
                    &ButtonSpec::new(level.to_string(), action).with_width(36.0),
                    scale,
                )
            })
            .collect();
        let mut control = Self {
            root,
            pause,
            levels: level_buttons,
            labels,
            state: SpeedState {
                paused: false,
                level: 1,
            },
        };
        control.apply(tree);
        control
    }

    /// The row node.
    pub fn node(&self) -> NodeId {
        self.root
    }

    /// The pause button.
    pub fn pause_button(&self) -> &Button {
        &self.pause
    }

    /// The level buttons, slowest first.
    pub fn level_buttons(&self) -> &[Button] {
        &self.levels
    }

    /// The state shown.
    pub fn state(&self) -> SpeedState {
        self.state
    }

    /// Shows `state`. Levels outside `1..=levels` leave every level button unselected.
    pub fn set_state(&mut self, tree: &mut Tree, state: SpeedState) {
        if state != self.state {
            self.state = state;
            self.apply(tree);
        }
    }

    /// Replaces the words on the pause button (a translation after a locale change).
    pub fn set_labels(&mut self, tree: &mut Tree, labels: SpeedLabels) {
        self.labels = labels;
        self.apply(tree);
    }

    /// What the action id of a clicked button asks for, if it belongs to this control.
    pub fn decode(&self, action: ActionId) -> Option<SpeedRequest> {
        if action == self.pause.action() {
            return Some(SpeedRequest::TogglePause);
        }
        self.levels
            .iter()
            .position(|button| button.action() == action)
            .and_then(|index| u8::try_from(index + 1).ok())
            .map(SpeedRequest::SetLevel)
    }

    fn apply(&mut self, tree: &mut Tree) {
        let label = if self.state.paused {
            &self.labels.resume
        } else {
            &self.labels.pause
        };
        self.pause.set_label(tree, label);
        self.pause.set_selected(tree, self.state.paused);
        for (index, button) in self.levels.iter_mut().enumerate() {
            let selected = !self.state.paused && usize::from(self.state.level) == index + 1;
            button.set_selected(tree, selected);
        }
    }
}
