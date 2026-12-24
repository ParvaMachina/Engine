//! Names the engine does not know: what the game calls its event definitions, options, issuers and
//! systems.
//!
//! The simulation stores content as indexes (`event_history.def`, `pending_choice.default_option`)
//! and issuers as numbers. A developer wants to read "plague outbreak", not `def 12`. The game
//! knows the content, so it answers through [`NameSource`]; every question has a default of "no
//! name" and the panels then show the number, so a game that names nothing still gets a working
//! tool.

use parva_sim::{EventKind, Issuer};

/// The names a game gives to the numbers the simulation stores. Every method may answer `None`.
pub trait NameSource {
    /// The name of the event definition with content index `def`.
    fn event_name(&self, _def: u32) -> Option<String> {
        None
    }

    /// The name of option `option` of the event definition `def`.
    fn option_name(&self, _def: u32, _option: u32) -> Option<String> {
        None
    }

    /// The table the event `def` is scoped to (its `scope` column is a row of it).
    fn scope_table(&self, _def: u32) -> Option<&'static str> {
        None
    }

    /// What the game calls the issuer (a player, a country's AI, the console).
    fn issuer_name(&self, _issuer: Issuer) -> Option<String> {
        None
    }

    /// What the game calls a decide or exclusive system, by registration index.
    fn system_name(&self, _index: u32) -> Option<String> {
        None
    }

    /// What the game calls one of its own event kinds.
    fn event_kind_name(&self, _kind: EventKind) -> Option<String> {
        None
    }
}

/// A [`NameSource`] that names nothing: panels show numbers.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoNames;

impl NameSource for NoNames {}

/// The name of an event kind the engine itself owns, or `None` for a game's kind.
pub fn engine_event_kind(kind: EventKind) -> Option<&'static str> {
    if kind == EventKind::INTERNAL_COMMAND {
        Some("internal command")
    } else if kind == EventKind::FIRE {
        Some("content event fires")
    } else if kind == EventKind::CHOICE_CHOSEN {
        Some("choice chosen")
    } else if kind == EventKind::CHOICE_TIMEOUT {
        Some("choice timed out")
    } else {
        None
    }
}

/// An event kind as text: the engine's name, the game's name, or the number.
pub fn event_kind_label(names: &dyn NameSource, kind: EventKind) -> String {
    if let Some(name) = engine_event_kind(kind) {
        return name.to_owned();
    }
    match names.event_kind_name(kind) {
        Some(name) => format!("{name} (kind {})", kind.0),
        None => format!("kind {}", kind.0),
    }
}

/// An event definition as text.
pub fn event_label(names: &dyn NameSource, def: u32) -> String {
    match names.event_name(def) {
        Some(name) => format!("{name} (#{def})"),
        None => format!("event #{def}"),
    }
}

/// An option of an event definition as text; `None` is "no option" (an event without a choice).
pub fn option_label(names: &dyn NameSource, def: u32, option: Option<u32>) -> String {
    match option {
        None => "-".to_owned(),
        Some(option) => match names.option_name(def, option) {
            Some(name) => format!("{name} ({option})"),
            None => format!("option {option}"),
        },
    }
}

/// An issuer as text.
pub fn issuer_label(names: &dyn NameSource, issuer: Issuer) -> String {
    if issuer == parva_sim::ENGINE_ISSUER {
        return "engine".to_owned();
    }
    match names.issuer_name(issuer) {
        Some(name) => format!("{name} ({})", issuer.0),
        None => issuer.0.to_string(),
    }
}

/// The row a packed raw id points at, as text: `table#slot` (with `g<generation>` once the slot
/// was recycled), or `row #slot` when the table is not known.
pub fn row_label(table: Option<&str>, raw: u64) -> String {
    let slot = raw & 0xffff_ffff;
    let generation = raw >> 32;
    let tail = if generation == 0 {
        slot.to_string()
    } else {
        format!("{slot}g{generation}")
    };
    if slot == u64::from(u32::MAX) {
        return "none".to_owned();
    }
    match table {
        Some(table) => format!("{table}#{tail}"),
        None => format!("row #{tail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Named;

    impl NameSource for Named {
        fn event_name(&self, def: u32) -> Option<String> {
            (def == 3).then(|| "plague".to_owned())
        }
        fn option_name(&self, def: u32, option: u32) -> Option<String> {
            (def == 3 && option == 1).then(|| "quarantine".to_owned())
        }
    }

    #[test]
    fn a_named_event_shows_its_name_and_index() {
        assert_eq!(event_label(&Named, 3), "plague (#3)");
        assert_eq!(event_label(&Named, 4), "event #4");
        assert_eq!(event_label(&NoNames, 3), "event #3");
    }

    #[test]
    fn options_name_themselves_when_the_game_can() {
        assert_eq!(option_label(&Named, 3, Some(1)), "quarantine (1)");
        assert_eq!(option_label(&Named, 3, Some(0)), "option 0");
        assert_eq!(option_label(&Named, 3, None), "-");
    }

    #[test]
    fn engine_kinds_have_engine_names() {
        assert_eq!(
            event_kind_label(&NoNames, EventKind::INTERNAL_COMMAND),
            "internal command"
        );
        assert_eq!(event_kind_label(&NoNames, EventKind(7)), "kind 7");
    }

    #[test]
    fn rows_show_slot_and_generation() {
        assert_eq!(row_label(Some("country"), 4), "country#4");
        assert_eq!(row_label(None, (2u64 << 32) | 9), "row #9g2");
        assert_eq!(row_label(Some("country"), u64::from(u32::MAX)), "none");
    }
}
