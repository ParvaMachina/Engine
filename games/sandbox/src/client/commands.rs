//! Commands from the client: sequence numbers, the player's tax command, and how a refusal is
//! worded.
//!
//! Every command goes through `HostView::submit`, which validates it against the newest snapshot
//! and answers with the reason when the rules refuse it. The same pre-validation (`can_submit`)
//! is what disables a button and fills its "why not" tooltip.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parva_det::Fx;
use parva_host::{HostView, SubmitError};
use parva_sim::{Denial, DenialValue};
use parva_ui::{DenialView, KeyLocalizer, Localizer};

use super::names::percent;
use crate::sim::MAX_TAX_RATE;
use crate::sim::commands::{SetTaxRate, issuer_of};
use crate::sim::tables::CountryId;

/// How far one click moves a tax rate.
pub const TAX_STEP: Fx = Fx::from_ratio(2, 100);

/// Hands out command sequence numbers. The simulation refuses a `(issuer, seq)` it has seen, so
/// one counter serves every issuer; after a load it is raised above the saved marks.
#[derive(Debug)]
pub struct CommandPort {
    next: AtomicU64,
}

impl CommandPort {
    /// A port whose first number is `1`.
    pub fn new() -> Arc<CommandPort> {
        Arc::new(CommandPort {
            next: AtomicU64::new(1),
        })
    }

    /// The next sequence number.
    pub fn next_seq(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Makes sure only numbers above `seen` are handed out from now on.
    pub fn raise_above(&self, seen: u64) {
        self.next
            .fetch_max(seen.saturating_add(1), Ordering::Relaxed);
    }
}

/// The rate one step up or down from `current`, kept inside what the rules allow.
pub fn stepped_rate(current: Fx, up: bool) -> Fx {
    let moved = if up {
        current + TAX_STEP
    } else {
        current - TAX_STEP
    };
    moved.max(Fx::ZERO).min(MAX_TAX_RATE)
}

/// What a command attempt came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// Accepted; it applies at the next tick boundary.
    Queued(String),
    /// Refused, with the reason in words.
    Refused(String),
}

/// Sends the command that sets `country`'s tax rate to `rate`, as the player plays `player`.
/// `label` names the country in the confirmation.
pub fn submit_tax(
    view: &HostView,
    port: &CommandPort,
    player: CountryId,
    country: CountryId,
    rate: Fx,
    label: &str,
) -> Attempt {
    let command = SetTaxRate { country, rate };
    match view.submit(issuer_of(player), port.next_seq(), command) {
        Ok(_) => Attempt::Queued(format!(
            "Tax of {label} set to {} (applies at the next tick)",
            percent(rate)
        )),
        Err(SubmitError::Denied(denial)) => Attempt::Refused(first_reason(&denial)),
        Err(SubmitError::Busy) => Attempt::Refused("The command queue is full".to_owned()),
        Err(other) => Attempt::Refused(other.to_string()),
    }
}

/// The refusal in one sentence: the top-level reason.
pub fn first_reason(denial: &Denial) -> String {
    denial_view(denial).message(&SandboxLocalizer)
}

/// The UI's copy of a refusal tree.
pub fn denial_view(denial: &Denial) -> DenialView {
    DenialView {
        key: denial.key.clone(),
        params: denial
            .params
            .iter()
            .map(|(name, value)| (name.clone(), denial_value_text(value)))
            .collect(),
        causes: denial.causes.iter().map(denial_view).collect(),
    }
}

fn denial_value_text(value: &DenialValue) -> String {
    match value {
        DenialValue::Int(number) => number.to_string(),
        DenialValue::Fx(number) => number.to_string(),
        DenialValue::Id(raw) => format!("#{raw}"),
        DenialValue::Text(text) => text.clone(),
    }
}

/// English text for the refusal keys the sandbox's commands use; a key it does not know is shown
/// as it is.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxLocalizer;

impl Localizer for SandboxLocalizer {
    fn message(&self, key: &str, params: &[(String, String)]) -> String {
        let param = |name: &str| {
            params
                .iter()
                .find(|(candidate, _)| candidate == name)
                .map_or("?", |(_, value)| value.as_str())
        };
        match key {
            "command.not_your_country" => {
                "You can only give orders for your own country".to_owned()
            }
            "command.not_your_army" => "That army is not yours".to_owned(),
            "command.no_issuer" => "The command has no issuer".to_owned(),
            "tax.unknown_country" => "There is no such country".to_owned(),
            "tax.out_of_range" => format!(
                "The tax rate must stay between 0% and {}",
                super::names::parse_fx(param("max")).map_or_else(
                    || param("max").to_owned(),
                    |share| format!(
                        "{}%",
                        super::names::fx_fixed(share.saturating_mul_int(100), 0)
                    ),
                )
            ),
            "war.truce" => format!("A truce holds until tick {}", param("until")),
            "war.already_at_war" => "The country is already at war".to_owned(),
            "war.target_at_war" => "The target is already at war".to_owned(),
            _ => KeyLocalizer.message(key, params),
        }
    }
}

/// Everything one tax button needs: whether the command would be accepted now, and if not, why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaxGate {
    /// The rate the button would set.
    pub target: Fx,
    /// Whether the command would be accepted now.
    pub allowed: bool,
    /// The refusal, when it would not.
    pub why_not: Option<DenialView>,
}

impl TaxGate {
    /// Pre-validates the step from `current` for `player` acting on `country`.
    pub fn check(
        view: &HostView,
        player: CountryId,
        country: CountryId,
        current: Fx,
        up: bool,
    ) -> TaxGate {
        let target = stepped_rate(current, up);
        let command = SetTaxRate {
            country,
            rate: target,
        };
        match view.can_submit(issuer_of(player), &command) {
            // The rules would take the command but it changes nothing: the rate sits at an end.
            Ok(()) if target == current => TaxGate {
                target,
                allowed: false,
                why_not: Some(
                    DenialView::new("tax.out_of_range").with_param("max", MAX_TAX_RATE.to_string()),
                ),
            },
            Ok(()) => TaxGate {
                target,
                allowed: true,
                why_not: None,
            },
            Err(SubmitError::Denied(denial)) => TaxGate {
                target,
                allowed: false,
                why_not: Some(denial_view(&denial)),
            },
            Err(other) => TaxGate {
                target,
                allowed: false,
                why_not: Some(DenialView::new(other.to_string())),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_numbers_only_grow() {
        let port = CommandPort::new();
        assert_eq!(port.next_seq(), 1);
        assert_eq!(port.next_seq(), 2);
        port.raise_above(10);
        assert_eq!(port.next_seq(), 11);
        port.raise_above(3);
        assert_eq!(port.next_seq(), 12);
    }

    #[test]
    fn a_step_stays_inside_the_rules() {
        assert_eq!(stepped_rate(Fx::ZERO, false), Fx::ZERO);
        assert_eq!(stepped_rate(MAX_TAX_RATE, true), MAX_TAX_RATE);
        assert_eq!(
            stepped_rate(Fx::from_ratio(2, 10), true),
            Fx::from_ratio(22, 100)
        );
    }

    #[test]
    fn refusals_read_as_sentences() {
        let foreign = DenialView::new("command.not_your_country");
        assert_eq!(
            foreign.message(&SandboxLocalizer),
            "You can only give orders for your own country"
        );
        let range = DenialView::new("tax.out_of_range").with_param("max", "0.6");
        assert_eq!(
            range.message(&SandboxLocalizer),
            "The tax rate must stay between 0% and 60%"
        );
        let unknown = DenialView::new("something.new");
        assert_eq!(unknown.message(&SandboxLocalizer), "something.new");
    }

    #[test]
    fn a_denial_tree_keeps_its_shape() {
        let denial = Denial::new("a")
            .with_param("n", DenialValue::Int(3))
            .with_cause(Denial::new("b"));
        let view = denial_view(&denial);
        assert_eq!(view.key, "a");
        assert_eq!(view.params, vec![("n".to_owned(), "3".to_owned())]);
        assert_eq!(view.causes[0].key, "b");
    }
}
