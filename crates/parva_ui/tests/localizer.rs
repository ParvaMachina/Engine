//! `Localizer` through `parva_l10n`, and the Turkish collation that kept its place when the
//! letter-case helpers moved out.

use parva_l10n::{Locale, Localization};
use parva_ui::{DenialView, KeyLocalizer, L10nLocalizer, collation_key};

fn l10n(requested: &[&str]) -> Localization {
    let en = Locale::parse("en").expect("locale");
    let requested: Vec<Locale> = requested
        .iter()
        .map(|t| Locale::parse(t).expect("locale"))
        .collect();
    let mut l10n = Localization::new(en.clone(), &requested);
    l10n.add_source(
        &en,
        "base",
        "en.ftl",
        "deny-gold = Not enough gold: { $have } of { $need }\ndeny-war = Cannot act during a war\n",
    );
    l10n.add_source(
        &Locale::parse("tr").expect("locale"),
        "base",
        "tr.ftl",
        "deny-gold = Yeterli altın yok: { $have } / { $need }\n",
    );
    l10n
}

#[test]
fn a_refusal_speaks_the_language_of_the_locale_with_its_parameters() {
    let denial = DenialView::new("deny-gold")
        .with_param("have", "12")
        .with_param("need", "50")
        .with_cause(DenialView::new("deny-war"));
    let english = l10n(&[]);
    let tooltip = denial.to_tooltip("Cannot recruit", &L10nLocalizer(&english));
    assert_eq!(tooltip.body.as_deref(), Some("Not enough gold: 12 of 50"));
    assert_eq!(tooltip.lines[0].text, "Cannot act during a war");

    let turkish = l10n(&["tr"]);
    let tooltip = denial.to_tooltip("Alınamaz", &L10nLocalizer(&turkish));
    assert_eq!(tooltip.body.as_deref(), Some("Yeterli altın yok: 12 / 50"));
    // A message the locale lacks falls back to the base locale; the key fallback still exists.
    assert_eq!(tooltip.lines[0].text, "Cannot act during a war");
    let plain = denial.to_tooltip("x", &KeyLocalizer);
    assert!(
        plain
            .body
            .as_deref()
            .is_some_and(|b| b.starts_with("deny-gold"))
    );
}

#[test]
fn collation_keeps_the_turkish_alphabet_through_the_l10n_letter_case() {
    // `I` lowercases to dotless `ı`, which sorts before `i`; `İ` lowercases to `i`.
    assert!(collation_key("Işık") < collation_key("İpek"));
    assert!(collation_key("ışık") < collation_key("ipek"));
    assert_eq!(collation_key("İ"), collation_key("i"));
    assert!(collation_key("cem") < collation_key("çağlar"));
    assert!(collation_key("çağlar") < collation_key("dede"));
    assert!(collation_key("ZEYNEP") > collation_key("Ümit"));
}
