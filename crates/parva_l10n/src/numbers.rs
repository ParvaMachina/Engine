//! Locale-aware number formatting.
//!
//! Fluent formats numbers itself unless given a formatter, and its own output ignores the
//! locale (`1234.5` everywhere). The bundles here carry [`fluent_number_formatter`], which
//! writes every number through `icu_decimal`.
//!
//! Fluent holds numbers as `f64`, and the formatter hook is a bare function pointer that is not
//! told the locale. Two things follow:
//!
//! * The locale reaches the hook through a thread-local that [`ActiveFormat::enter`] sets for
//!   the duration of one `format_pattern` call.
//! * Exactness is kept by only handing Fluent numbers whose shortest `f64` text is their exact
//!   decimal text ([`exact_number`]); a number that would not survive (an `Fx` beyond about
//!   10^11 whole units) is formatted here and handed over as already-formatted text, so it
//!   cannot select a plural form but is never rounded.

use std::cell::RefCell;
use std::rc::Rc;

use fixed_decimal::{Decimal, SignedRoundingMode, UnsignedRoundingMode};
use fluent_bundle::types::{FluentNumber, FluentNumberStyle};
use fluent_bundle::{FluentArgs, FluentValue, builtins};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::{DecimalFormatter, DecimalFormatterPreferences};
use parva_det::Fx;

use crate::Locale;
use crate::guard::MAX_DECIMALS;

/// The decimal formatters of one locale.
pub(crate) struct NumberFormat {
    grouped: DecimalFormatter,
    ungrouped: DecimalFormatter,
}

impl NumberFormat {
    /// Builds the formatters for `locale`. Falls back to the root locale's conventions when
    /// the locale has no number data of its own.
    pub(crate) fn new(locale: &Locale) -> Self {
        let build = |strategy: GroupingStrategy| {
            let mut options = DecimalFormatterOptions::default();
            options.grouping_strategy = Some(strategy);
            let preferences = DecimalFormatterPreferences::from(locale.icu_id());
            DecimalFormatter::try_new(preferences, options).unwrap_or_else(|_| {
                // Compiled data always carries the root locale; this only runs on a data error.
                DecimalFormatter::try_new(DecimalFormatterPreferences::default(), options)
                    .expect("root locale number data is compiled in")
            })
        };
        Self {
            grouped: build(GroupingStrategy::Auto),
            ungrouped: build(GroupingStrategy::Never),
        }
    }

    /// Formats a decimal with the digit options of a Fluent number.
    pub(crate) fn format(&self, mut decimal: Decimal, options: &DigitOptions) -> String {
        if let Some(max) = options.max_fraction {
            let position = -i16::try_from(max).unwrap_or(i16::MAX);
            decimal.round_with_mode(
                position,
                SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfExpand),
            );
            decimal.trim_end();
        }
        if let Some(min) = options.min_fraction {
            decimal.pad_end(-i16::try_from(min).unwrap_or(i16::MAX));
        }
        if let Some(min) = options.min_integer.filter(|min| *min > 0) {
            decimal.pad_start(i16::try_from(min).unwrap_or(i16::MAX));
        }
        let formatter = if options.grouping {
            &self.grouped
        } else {
            &self.ungrouped
        };
        formatter.format(&decimal).to_string()
    }
}

/// The number options of a Fluent `NUMBER()` call this crate honours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DigitOptions {
    pub(crate) grouping: bool,
    pub(crate) min_integer: Option<usize>,
    pub(crate) min_fraction: Option<usize>,
    pub(crate) max_fraction: Option<usize>,
}

impl DigitOptions {
    /// Plain formatting: grouping on, digits as they are.
    pub(crate) fn plain() -> Self {
        Self {
            grouping: true,
            ..Self::default()
        }
    }

    pub(crate) fn with_fraction_digits(min: usize, max: usize) -> Self {
        Self {
            min_fraction: Some(min),
            max_fraction: Some(max.max(min)),
            ..Self::plain()
        }
    }
}

thread_local! {
    static ACTIVE: RefCell<Option<Rc<NumberFormat>>> = const { RefCell::new(None) };
}

/// Makes a locale's number formatters the ones the Fluent hook uses, until dropped. Nests: the
/// previous formatters come back on drop.
pub(crate) struct ActiveFormat {
    previous: Option<Rc<NumberFormat>>,
}

impl ActiveFormat {
    pub(crate) fn enter(format: Rc<NumberFormat>) -> Self {
        let previous = ACTIVE.with(|active| active.borrow_mut().replace(format));
        Self { previous }
    }
}

impl Drop for ActiveFormat {
    fn drop(&mut self) {
        let previous = self.previous.take();
        ACTIVE.with(|active| *active.borrow_mut() = previous);
    }
}

/// Fluent's `NUMBER()` with its digit options held to what Fluent can take: past
/// [`MAX_DECIMALS`] plural selection overflows, and Fluent's own text allocates what
/// the option asks for.
pub(crate) fn number_function<'a>(
    positional: &[FluentValue<'a>],
    named: &FluentArgs,
) -> FluentValue<'a> {
    let mut value = builtins::NUMBER(positional, named);
    if let FluentValue::Number(number) = &mut value {
        let options = &mut number.options;
        let held = |digits: Option<usize>, most: usize| digits.map(|digits| digits.min(most));
        options.minimum_fraction_digits = held(options.minimum_fraction_digits, MAX_DECIMALS);
        options.maximum_fraction_digits = held(options.maximum_fraction_digits, MAX_DECIMALS);
        // The most that means anything for a number.
        options.minimum_integer_digits = held(options.minimum_integer_digits, 21);
    }
    value
}

/// The function installed with `FluentBundle::set_formatter`.
pub(crate) fn fluent_number_formatter<M>(value: &FluentValue<'_>, _memoizer: &M) -> Option<String> {
    let FluentValue::Number(number) = value else {
        return None;
    };
    ACTIVE.with(|active| {
        let active = active.borrow();
        let format = active.as_ref()?;
        format_fluent_number(format, number)
    })
}

fn format_fluent_number(format: &NumberFormat, number: &FluentNumber) -> Option<String> {
    if number.options.style != FluentNumberStyle::Decimal {
        // Percent and currency are not supported: Fluent's own text is used.
        return None;
    }
    let text = if number.value == 0.0 {
        // Display of negative zero is `-0`.
        "0".to_owned()
    } else {
        number.value.to_string()
    };
    let decimal = Decimal::try_from_str(&text).ok()?;
    let options = DigitOptions {
        grouping: number.options.use_grouping,
        min_integer: number.options.minimum_integer_digits,
        min_fraction: number.options.minimum_fraction_digits,
        max_fraction: number.options.maximum_fraction_digits,
    };
    Some(format.format(decimal, &options))
}

/// The exact decimal of an `Fx`: the raw value scaled by 10^-4, trailing zeros trimmed.
pub(crate) fn fx_decimal(value: Fx) -> Decimal {
    let mut decimal = Decimal::from(value.raw());
    decimal.multiply_pow10(-4);
    decimal.trim_end();
    decimal
}

/// The exact decimal of an integer.
pub(crate) fn int_decimal(value: i64) -> Decimal {
    Decimal::from(value)
}

/// The `f64` Fluent should be handed for `decimal`, if that float prints back as exactly the
/// same decimal text; `None` when going through a float would change the value.
pub(crate) fn exact_number(decimal: &Decimal) -> Option<f64> {
    let text = decimal.to_string();
    let float: f64 = text.parse().ok()?;
    let back = if float == 0.0 {
        "0".to_owned()
    } else {
        float.to_string()
    };
    (back == text || (text == "-0" && float == 0.0)).then_some(float)
}
