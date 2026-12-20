//! The province panel: what the selected province is, who owns it, and the owner's tax with the
//! commands to change it.
//!
//! The panel is bound to the simulation's columns: its query runs only when a column it reads
//! changed (or the selection or the country played did), and the body is rebuilt only when the
//! query's answer differs from what is shown. A column changes whenever *any* country or province
//! in it does, so without the second test the panel would be rebuilt on nearly every tick and
//! would close the tooltip the player is reading. Its tax buttons come from the same
//! pre-validation the host uses on submission, so a button the rules would refuse is disabled and
//! its tooltip says why (ADR-011). The tax efficiency line carries the explanation of the number.

use std::sync::Arc;

use parva_det::Fx;
use parva_ui::style::{Visual, flex_row, gap, pal, px};
use parva_ui::taffy::style_helpers::auto;
use parva_ui::taffy::{AlignItems, AlignSelf, NodeId, Style};
use parva_ui::{
    ActionId, Binding, Button, ButtonSpec, DenialView, Interact, Label, LabelSpec, NodeData, Panel,
    PanelSpec, TooltipContent, Tree, Ui,
};

use super::commands::{SandboxLocalizer, TaxGate};
use super::names::{fx_fixed, percent, signed_percent};
use super::world::{
    COL_COUNTRY_STABILITY, COL_COUNTRY_TAX, COL_COUNTRY_TREASURY, COL_COUNTRY_WAR, COL_PLAYER,
    COL_PROVINCE_BESIEGER, COL_PROVINCE_DEVELOPMENT, COL_PROVINCE_OWNER, COL_PROVINCE_POPULATION,
    COL_SELECTION,
};

/// Lower the owner's tax rate by one step.
pub const ACTION_TAX_DOWN: ActionId = ActionId(20);
/// Raise the owner's tax rate by one step.
pub const ACTION_TAX_UP: ActionId = ActionId(21);
/// Play the owner of the selected province.
pub const ACTION_PLAY_AS: ActionId = ActionId(22);

/// Width of the panel in logical pixels.
pub const WIDTH: f32 = 310.0;

/// The country that owns the selected province, as the panel shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerView {
    /// Its short name.
    pub name: String,
    /// Gold in the treasury.
    pub treasury: Fx,
    /// Tax rate.
    pub tax_rate: Fx,
    /// Stability.
    pub stability: Fx,
    /// Whether it is at war.
    pub at_war: bool,
    /// Whether it is the country the player plays.
    pub is_player: bool,
    /// Can the player lower its tax, and why not.
    pub down: TaxGate,
    /// Can the player raise its tax, and why not.
    pub up: TaxGate,
    /// The total tax efficiency and its explanation.
    pub efficiency: Option<(Fx, TooltipContent)>,
}

/// The selected province.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvinceDetails {
    /// `Roma (ITA)`.
    pub title: String,
    /// `Land`, `Water` or `Impassable`.
    pub kind: &'static str,
    /// Development.
    pub development: Fx,
    /// Population in thousands.
    pub population: Fx,
    /// The country besieging it, if any.
    pub besieger: Option<String>,
    /// The owner, if any.
    pub owner: Option<OwnerView>,
}

/// What the panel shows: a province, or the hint to pick one.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvinceView {
    /// The selected province, if any.
    pub selected: Option<ProvinceDetails>,
}

/// Nodes of the last build the checks look at.
#[derive(Clone, Copy, Debug, Default)]
pub struct Landmarks {
    /// The tax rate line.
    pub tax_rate: Option<NodeId>,
    /// The tax efficiency line (it carries the tooltip).
    pub efficiency: Option<NodeId>,
}

/// The panel and its bookkeeping.
pub struct ProvincePanel {
    panel: Panel,
    binding: Binding<ProvinceView>,
    shown: Option<ProvinceView>,
    landmarks: Landmarks,
    rebuilds: u64,
}

impl ProvincePanel {
    /// Builds the panel at the end of `parent`.
    pub fn build(ui: &mut Ui, parent: NodeId) -> ProvincePanel {
        let scale = ui.scale();
        let panel = Panel::build(
            ui.tree_mut(),
            parent,
            &PanelSpec::new(Style {
                size: parva_ui::taffy::Size {
                    width: px(WIDTH * scale),
                    height: auto(),
                },
                flex_shrink: 0.0,
                align_self: Some(AlignSelf::FLEX_START),
                ..Style::default()
            })
            .titled("Province"),
            scale,
        );
        ProvincePanel {
            panel,
            binding: Binding::new(vec![
                COL_PROVINCE_OWNER,
                COL_PROVINCE_DEVELOPMENT,
                COL_PROVINCE_POPULATION,
                COL_PROVINCE_BESIEGER,
                COL_COUNTRY_TREASURY,
                COL_COUNTRY_TAX,
                COL_COUNTRY_STABILITY,
                COL_COUNTRY_WAR,
                COL_SELECTION,
                COL_PLAYER,
            ]),
            shown: None,
            landmarks: Landmarks::default(),
            rebuilds: 0,
        }
    }

    /// The card.
    pub fn node(&self) -> NodeId {
        self.panel.node()
    }

    /// The last build's landmarks.
    pub fn landmarks(&self) -> Landmarks {
        self.landmarks
    }

    /// How many times the body was rebuilt.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    /// Re-runs `query` when a column the panel reads changed and rebuilds the body when the answer
    /// differs from what is shown. Returns whether it rebuilt.
    pub fn update<S: parva_ui::Snapshot + ?Sized>(
        &mut self,
        ui: &mut Ui,
        snapshot: &S,
        query: impl FnOnce(&S) -> ProvinceView,
    ) -> bool {
        let Some(view) = self.binding.refresh(snapshot, query) else {
            return false;
        };
        if self.shown.as_ref() == Some(view) {
            return false;
        }
        let scale = ui.scale();
        let tree = ui.tree_mut();
        self.panel.clear_body(tree);
        self.landmarks = build_body(tree, self.panel.body(), view, scale);
        self.shown = Some(view.clone());
        self.rebuilds += 1;
        true
    }

    /// Every text of the body, top to bottom, joined with newlines (what a check reads).
    pub fn text(&self, ui: &Ui) -> String {
        let mut out = String::new();
        collect_text(ui.tree(), self.panel.body(), &mut out);
        out
    }
}

/// Appends the texts of `node` and its descendants.
pub fn collect_text(tree: &Tree, node: NodeId, out: &mut String) {
    if let Some(text) = tree.text(node)
        && !text.is_empty()
    {
        out.push_str(text);
        out.push('\n');
    }
    for index in 0..tree.child_count(node) {
        if let Some(child) = tree.child_at(node, index) {
            collect_text(tree, child, out);
        }
    }
}

fn row(tree: &mut Tree, parent: NodeId, scale: f32) -> NodeId {
    tree.add_box(
        parent,
        Style {
            align_items: AlignItems::CENTER,
            gap: gap(8.0 * scale, 0.0),
            flex_shrink: 0.0,
            ..flex_row()
        },
        Visual::default(),
    )
}

fn build_body(tree: &mut Tree, body: NodeId, view: &ProvinceView, scale: f32) -> Landmarks {
    let mut landmarks = Landmarks::default();
    let Some(province) = &view.selected else {
        Label::build(
            tree,
            body,
            &LabelSpec::new("Click a province on the map.")
                .muted()
                .wrapped(WIDTH - 24.0),
            scale,
        );
        return landmarks;
    };
    Label::build(
        tree,
        body,
        &LabelSpec::new(province.title.clone()).bold().sized(15.0),
        scale,
    );
    let owner_text = match &province.owner {
        Some(owner) => format!("Owner: {}", owner.name),
        None => "Owner: nobody".to_owned(),
    };
    Label::build(tree, body, &LabelSpec::new(owner_text), scale);
    Label::build(
        tree,
        body,
        &LabelSpec::new(format!(
            "{} | development {} | population {}k",
            province.kind,
            fx_fixed(province.development, 1),
            fx_fixed(province.population, 0)
        ))
        .muted()
        .wrapped(WIDTH - 24.0),
        scale,
    );
    if let Some(besieger) = &province.besieger {
        Label::build(
            tree,
            body,
            &LabelSpec::new(format!("Besieged by {besieger}")),
            scale,
        );
    }
    let Some(owner) = &province.owner else {
        return landmarks;
    };

    Label::build(
        tree,
        body,
        &LabelSpec::new(format!("Country {}", owner.name)).bold(),
        scale,
    );
    Label::build(
        tree,
        body,
        &LabelSpec::new(format!(
            "Treasury {} | stability {} | at war: {}",
            fx_fixed(owner.treasury, 1),
            fx_fixed(owner.stability, 1),
            if owner.at_war { "yes" } else { "no" }
        ))
        .muted()
        .wrapped(WIDTH - 24.0),
        scale,
    );

    let tax_row = row(tree, body, scale);
    let tax_label = Label::build(
        tree,
        tax_row,
        &LabelSpec::new(format!("Tax rate {}", percent(owner.tax_rate))),
        scale,
    );
    landmarks.tax_rate = Some(tax_label.node());
    tax_button(
        tree,
        tax_row,
        "Tax -2%",
        ACTION_TAX_DOWN,
        &owner.down,
        scale,
    );
    tax_button(tree, tax_row, "Tax +2%", ACTION_TAX_UP, &owner.up, scale);

    if let Some((total, tooltip)) = &owner.efficiency {
        let line = Label::build(
            tree,
            body,
            &LabelSpec::new(format!(
                "Tax efficiency {} (hover for the sources)",
                signed_percent(*total)
            ))
            .wrapped(WIDTH - 24.0),
            scale,
        );
        tree.modify(line.node(), |data: &mut NodeData| {
            data.visual.hover_bg = Some(pal::HOVER);
            data.visual.radius = 4.0 * scale;
            data.interact = Interact {
                tooltip: Some(Arc::new(tooltip.clone())),
                hoverable: true,
                ..Interact::default()
            };
        });
        landmarks.efficiency = Some(line.node());
    }

    if !owner.is_player {
        Button::build(
            tree,
            body,
            &ButtonSpec::new(format!("Play as {}", owner.name), ACTION_PLAY_AS),
            scale,
        );
    }
    landmarks
}

fn tax_button(
    tree: &mut Tree,
    parent: NodeId,
    label: &str,
    action: ActionId,
    gate: &TaxGate,
    scale: f32,
) {
    let mut button = Button::build(
        tree,
        parent,
        &ButtonSpec::new(label, action).with_width(84.0),
        scale,
    );
    if !gate.allowed {
        button.set_enabled(tree, false);
        if let Some(reason) = &gate.why_not {
            button.set_tooltip(tree, Some(why_not(reason)));
        }
    }
}

/// The tooltip of a disabled button: the refusal and its causes.
pub fn why_not(reason: &DenialView) -> TooltipContent {
    reason.to_tooltip("Why not", &SandboxLocalizer)
}
