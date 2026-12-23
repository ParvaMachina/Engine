//! The widget kinds the sandbox registers next to the engine's: `speed_bar`, the engine's speed
//! control with its words in the player's language, fed by the `speed` source.

use parva_l10n::Localization;
use parva_ui::{
    ActionId, Built, Driver, SourceKind, SourceRef, SpeedControl, SpeedLabels, SpeedState, Ui,
    WidgetCx,
};

use super::strings::text;

/// The action id of the pause button; level `n` is `ACTION_SPEED + n`.
pub const ACTION_SPEED: u32 = 100;
/// The number of speed levels.
pub const SPEED_LEVELS: u8 = 5;

/// Builds the `speed_bar` kind.
///
/// # Errors
///
/// Never; the signature is the engine's.
pub fn speed_bar(cx: &mut WidgetCx<'_>) -> Result<Built, String> {
    let scale = cx.scale();
    let control = SpeedControl::build(
        cx.ui.tree_mut(),
        cx.parent,
        SpeedLabels::default(),
        SPEED_LEVELS,
        ActionId(ACTION_SPEED),
        scale,
    );
    let node = control.node();
    Ok(Built {
        driver: Some(Box::new(SpeedDriver {
            control,
            language: None,
        })),
        ..Built::leaf(node)
    })
}

struct SpeedDriver {
    control: SpeedControl,
    /// The localisation version the labels were written with.
    language: Option<u64>,
}

impl Driver for SpeedDriver {
    fn source(&self) -> Option<(SourceKind, &str)> {
        Some((SourceKind::Rows, "speed"))
    }

    fn drive(&mut self, ui: &mut Ui, source: SourceRef<'_>, l10n: &Localization) {
        if self.language != Some(l10n.version()) {
            self.language = Some(l10n.version());
            let labels = SpeedLabels {
                pause: text(l10n, "speed-pause"),
                resume: text(l10n, "speed-resume"),
            };
            self.control.set_labels(ui.tree_mut(), labels);
        }
        if let SourceRef::Rows(rows) = source {
            let mut cell = String::new();
            rows.cell(0, 0, &mut cell);
            let paused = cell == "1";
            cell.clear();
            rows.cell(0, 1, &mut cell);
            let level = cell.parse().unwrap_or(0);
            self.control
                .set_state(ui.tree_mut(), SpeedState { paused, level });
        }
    }
}
