//! Commands from the client: sequence numbers, the player's orders (tax, controller, event
//! choice), and how their outcome is worded.
//!
//! Every command goes through `HostView::submit`, which validates it against the newest snapshot
//! and answers with the reason when the rules refuse it. The same pre-validation (`can_submit`)
//! is what disables a button and fills its "why not" tooltip.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parva_content::ContentDb;
use parva_det::Fx;
use parva_host::{HostView, SubmitError};
use parva_l10n::{Arg, Localization, MessageRef};
use parva_sim::{ChooseOption, Denial, DenialValue, PendingChoiceId, Snapshot};
use parva_ui::{DenialView, KeyLocalizer, Localizer};

use super::numbers::parse_fx;
use super::strings::{country_name, date_text, percent, text};
use crate::sim::MAX_TAX_RATE;
use crate::sim::commands::{SetController, SetTaxRate, id_from_raw, issuer_of};
use crate::sim::tables::{CountryId, CountryTable};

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

    /// The last number handed out, or what [`CommandPort::raise_above`] raised it to.
    pub fn last_seq(&self) -> u64 {
        self.next.load(Ordering::Relaxed).saturating_sub(1)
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

/// Something to tell the player, kept as a key so that it reads in the current language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// A message of the client with its parameters.
    Message {
        /// The message key.
        key: &'static str,
        /// The parameters.
        args: Vec<(&'static str, Arg)>,
    },
    /// A command the rules refused.
    Refused(DenialView),
}

impl Status {
    /// The message `key` with `args`.
    pub fn message(key: &'static str, args: Vec<(&'static str, Arg)>) -> Status {
        Status::Message { key, args }
    }

    /// A message without parameters.
    pub fn plain(key: &'static str) -> Status {
        Status::message(key, Vec::new())
    }

    /// The text, in the language of `l10n`; `snapshot` and `db` name the rows a refusal points
    /// at.
    pub fn render(&self, l10n: &Localization, db: &ContentDb, snapshot: &Snapshot) -> String {
        match self {
            Status::Message { key, args } => l10n.format(key, args),
            Status::Refused(denial) => denial.message(&DenialText { l10n, db, snapshot }),
        }
    }
}

/// The message `key` saying why something was not reloaded: the first problem and, when there
/// are `more`, how many of them the log has.
pub fn failure_status(key: &'static str, first: String, more: usize) -> Status {
    let reason = if more == 0 {
        Arg::Text(first)
    } else {
        Arg::Key(
            MessageRef::new("failure-with-more")
                .with("first", Arg::Text(first))
                .with("count", Arg::Int(i64::try_from(more).unwrap_or(i64::MAX))),
        )
    };
    Status::message(key, vec![("reason", reason)])
}

/// What a command attempt came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// Accepted; it applies at the next tick boundary.
    Queued(Status),
    /// Refused, with the reason.
    Refused(Status),
}

impl Attempt {
    /// What to show.
    pub fn status(&self) -> &Status {
        match self {
            Attempt::Queued(status) | Attempt::Refused(status) => status,
        }
    }
}

fn refusal(error: SubmitError) -> Attempt {
    Attempt::Refused(match error {
        SubmitError::Denied(denial) => Status::Refused(denial_view(&denial)),
        SubmitError::Busy => Status::plain("status-queue-full"),
        SubmitError::Halted => Status::plain("status-simulation-halted"),
        SubmitError::Closed => Status::plain("status-simulation-closed"),
        SubmitError::UnregisteredKind(kind) => {
            Status::message("status-unknown-order", vec![("kind", Arg::Text(kind))])
        }
    })
}

/// Sends the command that sets `country`'s tax rate to `rate`, as the player plays `player`.
/// `name` is the message naming the country in the confirmation.
pub fn submit_tax(
    view: &HostView,
    port: &CommandPort,
    player: CountryId,
    country: CountryId,
    rate: Fx,
    name: MessageRef,
) -> Attempt {
    let command = SetTaxRate { country, rate };
    match view.submit(issuer_of(player), port.next_seq(), command) {
        Ok(_) => Attempt::Queued(Status::message(
            "status-tax-queued",
            vec![
                ("name", Arg::Key(name)),
                (
                    "rate",
                    Arg::Key(MessageRef::new("value-percent").with(
                        "value",
                        Arg::Fx(Fx::from_raw(
                            rate.saturating_mul_int(100).raw() / 1000 * 1000,
                        )),
                    )),
                ),
            ],
        )),
        Err(error) => refusal(error),
    }
}

/// Says who plays `country`: the player (`ai` false) or the AI.
///
/// # Errors
///
/// The refusal, as [`Attempt::Refused`].
pub fn submit_controller(
    view: &HostView,
    port: &CommandPort,
    country: CountryId,
    ai: bool,
) -> Result<(), Attempt> {
    let command = SetController { country, ai };
    view.submit(issuer_of(country), port.next_seq(), command)
        .map(|_| ())
        .map_err(refusal)
}

/// Answers the pending choice with the raw id `choice` with its option `option`, as `player`.
///
/// # Errors
///
/// The refusal, as [`Attempt::Refused`].
pub fn submit_choice(
    view: &HostView,
    port: &CommandPort,
    player: CountryId,
    choice: u64,
    option: u16,
) -> Result<(), Attempt> {
    let command = ChooseOption {
        choice: id_from_raw::<PendingChoiceId>(choice),
        option,
    };
    view.submit(issuer_of(player), port.next_seq(), command)
        .map(|_| ())
        .map_err(refusal)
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

/// The refusal keys of the sandbox's commands as sentences of the player's language. A key the
/// translations do not have is shown as it is.
#[derive(Clone, Copy)]
pub struct DenialText<'a> {
    /// The messages.
    pub l10n: &'a Localization,
    /// The content, for the keys of the names.
    pub db: &'a ContentDb,
    /// The world, for the names of the countries a refusal points at.
    pub snapshot: &'a Snapshot,
}

impl DenialText<'_> {
    fn param(&self, name: &str, value: &str) -> Arg {
        match name {
            // A share: the largest tax rate.
            "max" => parse_fx(value).map_or_else(
                || Arg::Text(value.to_owned()),
                |share| Arg::Text(percent(self.l10n, share)),
            ),
            // A tick the rules will allow it again after.
            "until" => value.parse().map_or_else(
                |_| Arg::Text(value.to_owned()),
                |tick| Arg::Text(date_text(self.l10n, tick)),
            ),
            // A country, as the raw id of its row.
            "who" => value
                .strip_prefix('#')
                .and_then(|raw| raw.parse().ok())
                .and_then(|raw| {
                    self.snapshot
                        .table::<CountryTable>()?
                        .get_tag(id_from_raw::<CountryId>(raw))
                })
                .map_or_else(
                    || Arg::Text(value.to_owned()),
                    |tag| Arg::Text(country_name(self.l10n, self.db, tag)),
                ),
            _ => Arg::Text(value.to_owned()),
        }
    }
}

impl Localizer for DenialText<'_> {
    fn message(&self, key: &str, params: &[(String, String)]) -> String {
        if !self.l10n.has_message(key) {
            return KeyLocalizer.message(key, params);
        }
        let args: Vec<(&str, Arg)> = params
            .iter()
            .map(|(name, value)| (name.as_str(), self.param(name, value)))
            .collect();
        self.l10n.format(key, &args)
    }
}

/// The title of the "why not" tooltip of a refused button.
pub fn why_not_title(l10n: &Localization) -> String {
    text(l10n, "why-not")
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

/// Why an order about another country is refused, as the client says it: the same words for
/// every foreign country and every state it is in. The client does not ask the rules, whose
/// answer would be about the world as it is (ADR-031).
pub fn foreign_order_denial() -> DenialView {
    DenialView::new("command.not_your_country")
}

impl TaxGate {
    /// Pre-validates the step from `current` for `player` acting on `country`. For another
    /// country the step is refused without asking the rules ([`foreign_order_denial`]), and
    /// `current`, which the player does not know, is not used.
    pub fn check(
        view: &HostView,
        player: CountryId,
        country: CountryId,
        current: Fx,
        up: bool,
    ) -> TaxGate {
        if country != player {
            return TaxGate {
                target: Fx::ZERO,
                allowed: false,
                why_not: Some(foreign_order_denial()),
            };
        }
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
        assert_eq!(port.last_seq(), 12);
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
