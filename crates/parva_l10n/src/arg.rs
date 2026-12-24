//! Message parameters.

use parva_det::Fx;

/// A parameter of a message. Mirrors what the simulation can put in a denial or an explain
/// node, so a key plus parameters is everything the presentation needs to produce text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arg {
    /// A whole number. Selects plural forms and is formatted for the locale (`1.234` in
    /// Turkish, `1,234` in English).
    Int(i64),
    /// A fixed-point number, formatted exactly: the value is never converted through a float
    /// on the way to the digits. Selects plural forms like [`Arg::Int`].
    Fx(Fx),
    /// Text used as is.
    Text(String),
    /// A localized name: another message, resolved through the same fallback chain.
    Key(MessageRef),
    /// A calendar date, see [`DateParts`].
    Date(DateParts),
}

/// A reference to another message with its own parameters, for names inside sentences (a
/// country, a province, a building).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageRef {
    /// The message key.
    pub key: String,
    /// Parameters of that message.
    pub args: Vec<(String, Arg)>,
}

impl MessageRef {
    /// A reference without parameters.
    pub fn new(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            args: Vec::new(),
        }
    }

    /// Adds a parameter.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<Arg>) -> Self {
        self.args.push((name.into(), value.into()));
        self
    }
}

/// A date as the game calendar splits it. The game's calendar is not necessarily Gregorian, so
/// months have no built-in names: they come from the messages `calendar-month-<n>`.
///
/// A date parameter `when` expands to these message variables:
///
/// | variable | content |
/// |---|---|
/// | `$when` | the whole date, from the message `date-long` (variables `$day`, `$month`, `$year`); without such a message, `<day> <month> <year>` |
/// | `$when-day` | the day, a number |
/// | `$when-month` | the month name, from `calendar-month-<n>` (the number when the message is missing) |
/// | `$when-month-number` | the month, a number |
/// | `$when-year` | the year, text without digit grouping |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateParts {
    /// The year in the calendar's own era.
    pub era_year: i64,
    /// Month, 1-based.
    pub month: u32,
    /// Day of the month, 1-based.
    pub day: u32,
}

impl From<i64> for Arg {
    fn from(value: i64) -> Self {
        Arg::Int(value)
    }
}

impl From<i32> for Arg {
    fn from(value: i32) -> Self {
        Arg::Int(i64::from(value))
    }
}

impl From<u32> for Arg {
    fn from(value: u32) -> Self {
        Arg::Int(i64::from(value))
    }
}

impl From<Fx> for Arg {
    fn from(value: Fx) -> Self {
        Arg::Fx(value)
    }
}

impl From<&str> for Arg {
    fn from(value: &str) -> Self {
        Arg::Text(value.to_owned())
    }
}

impl From<String> for Arg {
    fn from(value: String) -> Self {
        Arg::Text(value)
    }
}

impl From<MessageRef> for Arg {
    fn from(value: MessageRef) -> Self {
        Arg::Key(value)
    }
}

impl From<DateParts> for Arg {
    fn from(value: DateParts) -> Self {
        Arg::Date(value)
    }
}
