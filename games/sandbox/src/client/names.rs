//! Text for people: names and numbers as the panels show them.
//!
//! The simulation only knows tags, keys and fixed-point numbers; localisation is a later layer
//! (ADR-015), so the client derives readable English from what the content gives it.

use parva_content::ContentDb;
use parva_det::Fx;
use parva_rules::ModifierSource;

use crate::sim::content::{KIND_MODIFIER, SOURCE_CONTENT_MODIFIER};
use crate::sim::setup::unpack_tag;

/// The short name of a country: its tag in capitals (`ita` is `ITA`).
pub fn country_name(tag: u32) -> String {
    unpack_tag(tag).to_ascii_uppercase()
}

/// `Roma (ITA)` for the province key `ita_roma`; a key without a country prefix is only
/// capitalised.
pub fn province_title(key: &str) -> String {
    match key.split_once('_') {
        Some((prefix, rest)) if !rest.is_empty() => {
            format!("{} ({})", sentence(rest), prefix.to_ascii_uppercase())
        }
        _ => sentence(key),
    }
}

/// `orderly_realm` as `Orderly realm`.
pub fn sentence(id: &str) -> String {
    let words = id.replace('_', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The name of whatever contributed to a modifier breakdown: the content modifier's id as a
/// sentence, or the raw source for anything else.
pub fn modifier_title(db: &ContentDb, source: ModifierSource) -> String {
    if source.kind == SOURCE_CONTENT_MODIFIER
        && let Some(kind) = db.kind(KIND_MODIFIER)
        && let Some(definition) = kind
            .iter()
            .nth(usize::try_from(source.id).unwrap_or(usize::MAX))
    {
        return sentence(definition.id());
    }
    format!("Source {}:{}", source.kind, source.id)
}

/// `value` with `decimals` digits after the point, truncated toward zero (`Fx` has four).
pub fn fx_fixed(value: Fx, decimals: u32) -> String {
    let decimals = decimals.min(4);
    let raw = value.raw();
    let magnitude = raw.unsigned_abs();
    let scale = 10_000u64;
    let whole = magnitude / scale;
    let fraction = magnitude % scale / 10u64.pow(4 - decimals);
    let sign = if raw < 0 && (whole > 0 || fraction > 0) {
        "-"
    } else {
        ""
    };
    if decimals == 0 {
        format!("{sign}{whole}")
    } else {
        format!(
            "{sign}{whole}.{fraction:0width$}",
            width = decimals as usize
        )
    }
}

/// A share as a percentage with one decimal: `0.2` as `20.0%`.
pub fn percent(share: Fx) -> String {
    format!("{}%", fx_fixed(share.saturating_mul_int(100), 1))
}

/// A signed percentage: `+10.0%`, `-15.0%`.
pub fn signed_percent(share: Fx) -> String {
    let text = percent(share);
    if share >= Fx::ZERO {
        format!("+{text}")
    } else {
        text
    }
}

/// Parses `0.25`, `25%` or `3` as a fixed-point number; `None` for anything else.
pub fn parse_fx(text: &str) -> Option<Fx> {
    let text = text.trim();
    let (digits, percent) = match text.strip_suffix('%') {
        Some(rest) => (rest.trim(), true),
        None => (text, false),
    };
    let (negative, digits) = match digits.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, digits),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    if !whole.chars().all(|c| c.is_ascii_digit()) || !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let whole: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    // Four decimals are kept; more are ignored (truncated).
    let mut padded: String = fraction.chars().take(4).collect();
    while padded.len() < 4 {
        padded.push('0');
    }
    let fraction: i64 = padded.parse().ok()?;
    let raw = whole.checked_mul(10_000)?.checked_add(fraction)?;
    let value = Fx::from_raw(if negative { -raw } else { raw });
    Some(if percent {
        value.saturating_div_int(100)
    } else {
        value
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn province_keys_become_titles() {
        assert_eq!(province_title("ita_roma"), "Roma (ITA)");
        assert_eq!(province_title("srb_grad_beograd"), "Grad beograd (SRB)");
        assert_eq!(province_title("north_sea"), "Sea (NORTH)");
        assert_eq!(province_title("ocean"), "Ocean");
        assert_eq!(province_title(""), "");
    }

    #[test]
    fn numbers_are_truncated_not_rounded() {
        assert_eq!(fx_fixed(Fx::from_ratio(1, 3), 2), "0.33");
        assert_eq!(fx_fixed(Fx::from_int(150), 0), "150");
        assert_eq!(fx_fixed(Fx::from_ratio(-5, 2), 1), "-2.5");
        // A negative that truncates to zero has no sign.
        assert_eq!(fx_fixed(Fx::from_raw(-3), 1), "0.0");
    }

    #[test]
    fn shares_read_as_percentages() {
        assert_eq!(percent(Fx::from_ratio(2, 10)), "20.0%");
        assert_eq!(signed_percent(Fx::from_ratio(1, 10)), "+10.0%");
        assert_eq!(signed_percent(Fx::from_ratio(-15, 100)), "-15.0%");
        assert_eq!(signed_percent(Fx::ZERO), "+0.0%");
    }

    #[test]
    fn rates_parse_in_both_spellings() {
        assert_eq!(parse_fx("0.25"), Some(Fx::from_ratio(25, 100)));
        assert_eq!(parse_fx("25%"), Some(Fx::from_ratio(25, 100)));
        assert_eq!(parse_fx(" 3 "), Some(Fx::from_int(3)));
        assert_eq!(parse_fx(".5"), Some(Fx::from_ratio(1, 2)));
        assert_eq!(parse_fx("-0.1"), Some(Fx::from_ratio(-1, 10)));
        assert_eq!(parse_fx("0.123456"), Some(Fx::from_ratio(1234, 10_000)));
        assert_eq!(parse_fx(""), None);
        assert_eq!(parse_fx("."), None);
        assert_eq!(parse_fx("abc"), None);
        assert_eq!(parse_fx("1.2.3"), None);
        assert_eq!(parse_fx("--1"), None);
    }
}
