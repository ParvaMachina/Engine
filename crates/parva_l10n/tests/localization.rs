//! Messages, parameters, plurals, fallback, numbers, case, dates and diagnostics.

use parva_det::Fx;
use parva_l10n::{Arg, DateParts, DiagKind, Locale, Localization, MessageRef, MissingMode, markup};

fn locale(tag: &str) -> Locale {
    Locale::parse(tag).expect("valid tag")
}

fn setup(requested: &[&str], sources: &[(&str, &str)]) -> Localization {
    let requested: Vec<Locale> = requested.iter().map(|tag| locale(tag)).collect();
    let mut l10n = Localization::new(locale("en"), &requested);
    for (tag, text) in sources {
        let diags = l10n.add_source(&locale(tag), "base", &format!("{tag}.ftl"), text);
        assert!(diags.is_empty(), "{tag}: {diags:?}");
    }
    l10n
}

const EN: &str = "
greeting = Hello, { $name }!
units = { $count ->
    [one] { $count } unit
   *[other] { $count } units
}
amount = { $value }
fallback-only = English text
";

const TR: &str = "
greeting = Merhaba, { $name }!
units = { $count ->
    [one] bir birim
   *[other] { $count } birim
}
amount = { $value }
";

#[test]
fn parameters_are_substituted() {
    let l10n = setup(&["en"], &[("en", EN)]);
    assert_eq!(
        l10n.format("greeting", &[("name", "Rome".into())]),
        "Hello, Rome!"
    );
}

#[test]
fn plural_forms_follow_the_locale_rules() {
    let l10n = setup(&["en"], &[("en", EN)]);
    assert_eq!(l10n.format("units", &[("count", 1.into())]), "1 unit");
    assert_eq!(l10n.format("units", &[("count", 0.into())]), "0 units");
    assert_eq!(l10n.format("units", &[("count", 2.into())]), "2 units");
    // A fixed-point value selects a form too: 1.0 is "one", 1.5 is not.
    assert_eq!(
        l10n.format("units", &[("count", Fx::from_int(1).into())]),
        "1 unit"
    );
    assert_eq!(
        l10n.format("units", &[("count", Fx::from_ratio(3, 2).into())]),
        "1.5 units"
    );

    let tr = setup(&["tr"], &[("tr", TR), ("en", EN)]);
    assert_eq!(tr.format("units", &[("count", 1.into())]), "bir birim");
    assert_eq!(
        tr.format("units", &[("count", 12_345.into())]),
        "12.345 birim"
    );
}

#[test]
fn numbers_use_the_locale_separators() {
    let en = setup(&["en"], &[("en", EN)]);
    let tr = setup(&["tr"], &[("tr", TR), ("en", EN)]);
    let value = Fx::from_raw(12_345_000); // 1234.5
    assert_eq!(en.format("amount", &[("value", value.into())]), "1,234.5");
    assert_eq!(tr.format("amount", &[("value", value.into())]), "1.234,5");
    assert_eq!(
        tr.format("amount", &[("value", Fx::from_raw(-12_345_000).into())]),
        "-1.234,5"
    );
    assert_eq!(
        tr.format("amount", &[("value", 1_234_567.into())]),
        "1.234.567"
    );
    assert_eq!(tr.format_int(1_000), "1.000");
    assert_eq!(tr.format_fx(Fx::from_ratio(1, 3), 0, 2), "0,33");
    assert_eq!(tr.format_fx(Fx::from_int(5), 2, 2), "5,00");
}

#[test]
fn fixed_point_digits_are_exact() {
    let en = setup(&["en"], &[("en", EN)]);
    // Within a float's exact range, and far beyond it (these digits do not survive an f64).
    for (raw, expected) in [
        (1_i64, "0.0001"),
        (999_999_999_999_999, "99,999,999,999.9999"),
        (1_234_567_890_123_456_789, "123,456,789,012,345.6789"),
        (i64::MAX, "922,337,203,685,477.5807"),
        (i64::MIN, "-922,337,203,685,477.5808"),
    ] {
        assert_eq!(
            en.format("amount", &[("value", Fx::from_raw(raw).into())]),
            expected,
            "raw {raw}"
        );
        assert_eq!(en.format_fx(Fx::from_raw(raw), 0, 4), expected, "raw {raw}");
    }
    assert_eq!(
        en.format("amount", &[("value", i64::MAX.into())]),
        "9,223,372,036,854,775,807"
    );
}

#[test]
fn number_options_are_honoured() {
    let source = r#"
price = { NUMBER($v, minimumFractionDigits: 2) }
rounded = { NUMBER($v, maximumFractionDigits: 1) }
plain-digits = { NUMBER($v, useGrouping: "false") }
padded = { NUMBER($v, minimumIntegerDigits: 3) }
literal = { 3.50 }
"#;
    let en = setup(&["en"], &[("en", source)]);
    let tr = setup(&["tr"], &[("tr", source)]);
    let value = Fx::from_raw(12_345_000); // 1234.5
    assert_eq!(en.format("price", &[("v", value.into())]), "1,234.50");
    assert_eq!(tr.format("price", &[("v", value.into())]), "1.234,50");
    // Half away from zero, on the exact decimal: 2.25 rounds up, 2.2499 does not.
    assert_eq!(
        en.format("rounded", &[("v", Fx::from_raw(22_500).into())]),
        "2.3"
    );
    assert_eq!(
        en.format("rounded", &[("v", Fx::from_raw(22_499).into())]),
        "2.2"
    );
    assert_eq!(
        en.format("rounded", &[("v", Fx::from_raw(-22_500).into())]),
        "-2.3"
    );
    assert_eq!(en.format("plain-digits", &[("v", value.into())]), "1234.5");
    assert_eq!(en.format("padded", &[("v", 7.into())]), "007");
    assert_eq!(tr.format("literal", &[]), "3,50");
}

#[test]
fn a_missing_translation_falls_back_through_the_chain() {
    let tr_tr = "greeting = Selam, { $name }!\n";
    let tr = "greeting = Merhaba, { $name }!\nonly-tr = Sadece Türkçe\n";
    let en = "greeting = Hello, { $name }!\nonly-tr = Only Turkish\nonly-en = Only English\n";
    let l10n = setup(&["tr-TR"], &[("en", en), ("tr", tr), ("tr-TR", tr_tr)]);
    let name = [("name", Arg::from("Roma"))];
    assert_eq!(
        l10n.chain().iter().map(Locale::as_str).collect::<Vec<_>>(),
        ["tr-TR", "tr", "en"]
    );
    assert_eq!(l10n.format("greeting", &name), "Selam, Roma!");
    assert_eq!(l10n.format("only-tr", &[]), "Sadece Türkçe");
    assert_eq!(l10n.format("only-en", &[]), "Only English");
    assert!(l10n.has_message("only-en"));
}

#[test]
fn a_missing_message_shows_its_key_and_is_recorded_once() {
    let mut l10n = setup(&["tr"], &[("en", EN), ("tr", TR)]);
    assert_eq!(l10n.format("nowhere", &[]), "nowhere");
    assert_eq!(l10n.format("nowhere", &[]), "nowhere");
    assert_eq!(
        l10n.format_attr("greeting", "tooltip", &[]),
        "greeting.tooltip"
    );
    assert_eq!(l10n.format("fallback-only", &[]), "English text");
    let missing: Vec<(String, String)> = l10n
        .missing()
        .into_iter()
        .map(|(locale, key)| (locale.to_string(), key))
        .collect();
    let expect = |locale: &str, key: &str| (locale.to_owned(), key.to_owned());
    assert_eq!(
        missing,
        [
            expect("en", "greeting.tooltip"),
            expect("en", "nowhere"),
            expect("tr", "fallback-only"),
            expect("tr", "greeting.tooltip"),
            expect("tr", "nowhere"),
        ]
    );
    l10n.set_missing_mode(MissingMode::Development);
    assert_eq!(l10n.format("nowhere", &[]), "\u{27E6}nowhere\u{27E7}");
    assert_eq!(l10n.format("fallback-only", &[]), "English text");
    l10n.clear_missing();
    assert!(l10n.missing().is_empty());
}

#[test]
fn a_localization_without_sources_never_panics() {
    let l10n = Localization::new(locale("en"), &[locale("tr")]);
    assert_eq!(l10n.format("anything", &[("x", 1.into())]), "anything");
    // Neither the requested locale nor the base locale has anything.
    assert_eq!(l10n.missing().len(), 2);
    assert_eq!(l10n.format_int(12_345), "12.345");
}

#[test]
fn a_requested_locale_that_was_never_loaded_is_reported() {
    // The `tr` file was never added (a wrong path, say): everything shows English, and the
    // gap must not be invisible.
    let l10n = setup(&["tr"], &[("en", EN)]);
    assert_eq!(l10n.format("fallback-only", &[]), "English text");
    let missing: Vec<String> = l10n
        .missing()
        .iter()
        .map(|(locale, key)| format!("{locale}:{key}"))
        .collect();
    assert_eq!(missing, ["tr:fallback-only"]);
}

#[test]
fn formatting_errors_are_recorded_once() {
    let source = "stab = Stability { $value }\nbad-ref = See { other-message }\nfine = Fine\n";
    let l10n = setup(&["en"], &[("en", source)]);
    // The caller passed `amount`, the translator wrote `$value`.
    assert_eq!(
        l10n.format("stab", &[("amount", 5.into())]),
        "Stability {$value}"
    );
    l10n.format("stab", &[("amount", 5.into())]);
    l10n.format("bad-ref", &[]);
    l10n.format("fine", &[]);
    let errors = l10n.format_errors();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0].1, "bad-ref");
    assert_eq!(errors[1].1, "stab");
    assert!(errors[1].2.contains("value"), "{errors:?}");
    l10n.clear_format_errors();
    assert!(l10n.format_errors().is_empty());
}

#[test]
fn turkish_letter_case_follows_the_locale() {
    let tr = setup(&["tr"], &[]);
    assert_eq!(tr.upper("istanbul ışık"), "İSTANBUL IŞIK");
    assert_eq!(tr.lower("ISPARTA İZMİR"), "ısparta izmir");
    assert_eq!(tr.capitalize_first("irmak akar"), "İrmak akar");
    assert_eq!(tr.capitalize_first("«ışık»"), "«Işık»");
    let en = setup(&["en"], &[]);
    assert_eq!(en.upper("istanbul"), "ISTANBUL");
    assert_eq!(en.lower("ISPARTA"), "isparta");
    assert_eq!(en.capitalize_first("rome falls"), "Rome falls");
    // Only the first letter is touched.
    assert_eq!(en.capitalize_first("rOMe"), "ROMe");
}

#[test]
fn nested_names_resolve_through_the_chain() {
    let source = "
rome = Roma
conquest = { $who } conquered { $where }.
";
    let mut l10n = setup(&["en"], &[("en", source)]);
    // Release mode shows the key of a name nobody has, like any missing message.
    let released = l10n.format(
        "conquest",
        &[
            ("who", MessageRef::new("rome").into()),
            ("where", MessageRef::new("gaul-unknown").into()),
        ],
    );
    assert_eq!(released, "Roma conquered gaul-unknown.");
    l10n.set_missing_mode(MissingMode::Development);
    let text = l10n.format(
        "conquest",
        &[
            ("who", MessageRef::new("rome").into()),
            ("where", MessageRef::new("gaul-unknown").into()),
        ],
    );
    assert_eq!(text, "Roma conquered \u{27E6}gaul-unknown\u{27E7}.");
}

#[test]
fn nesting_stops_at_the_depth_limit() {
    let source = "wrap = ({ $inner })\nleaf = leaf\n";
    let mut l10n = setup(&["en"], &[("en", source)]);
    let mut reference = MessageRef::new("leaf");
    for _ in 0..8 {
        reference = MessageRef::new("wrap").with("inner", reference);
    }
    let released = l10n.format("wrap", &[("inner", reference.clone().into())]);
    assert!(
        released.contains("wrap") && !released.contains('\u{27E6}'),
        "{released}"
    );
    l10n.set_missing_mode(MissingMode::Development);
    let text = l10n.format("wrap", &[("inner", reference.into())]);
    assert!(text.contains('\u{27E6}'), "{text}");
    assert!(text.starts_with("(("), "{text}");
}

#[test]
fn dates_are_spelled_by_messages() {
    let source = "
calendar-month-3 = Mart
date-long = { $day } { $month } { $year }
when = Tarih: { $d }
parts = { $d-day }/{ $d-month-number }/{ $d-year } { $d-month }
";
    let l10n = setup(&["en"], &[("en", source)]);
    let date = Arg::Date(DateParts {
        era_year: 1453,
        month: 3,
        day: 29,
    });
    assert_eq!(
        l10n.format("when", &[("d", date.clone())]),
        "Tarih: 29 Mart 1453"
    );
    assert_eq!(l10n.format("parts", &[("d", date)]), "29/3/1453 Mart");
    // No month name and no `date-long`: the numbers stand in.
    let bare = setup(&["en"], &[("en", "when = { $d }\n")]);
    let date = Arg::Date(DateParts {
        era_year: 2,
        month: 11,
        day: 5,
    });
    assert_eq!(bare.format("when", &[("d", date)]), "5 11 2");
}

#[test]
fn later_layers_override_earlier_ones() {
    let mut l10n = Localization::new(locale("en"), &[]);
    let base = locale("en");
    l10n.add_source(&base, "base", "base.ftl", "greet = Hello\nkeep = Kept\n");
    let before = l10n.version();
    l10n.add_source(&base, "test_mod", "mod.ftl", "greet = Hi\nextra = Extra\n");
    assert_ne!(l10n.version(), before);
    assert_eq!(l10n.format("greet", &[]), "Hi");
    assert_eq!(l10n.format("keep", &[]), "Kept");
    assert_eq!(l10n.format("extra", &[]), "Extra");
    // Reloading: clear and add again in the same order.
    l10n.clear_sources();
    assert_eq!(l10n.format("greet", &[]), "greet");
    l10n.add_source(&base, "base", "base.ftl", "greet = Hello\n");
    assert_eq!(l10n.format("greet", &[]), "Hello");
}

#[test]
fn changing_the_requested_locale_changes_the_output() {
    let mut l10n = setup(&["en"], &[("en", EN), ("tr", TR)]);
    let version = l10n.version();
    assert_eq!(l10n.format("units", &[("count", 1.into())]), "1 unit");
    l10n.set_requested(&[locale("tr")]);
    assert_ne!(l10n.version(), version);
    assert_eq!(l10n.format("units", &[("count", 1.into())]), "bir birim");
    assert_eq!(l10n.active().as_str(), "tr");
}

#[test]
fn a_syntax_error_skips_one_entry_and_reports_its_position() {
    let source = "ok = fine\nbroken = { $x\nlater = still loads\n";
    let mut l10n = Localization::new(locale("en"), &[]);
    let diags = l10n.add_source(&locale("en"), "base", "broken.ftl", source);
    assert!(!diags.is_empty());
    let diag = &diags[0];
    assert_eq!(diag.kind, DiagKind::Syntax);
    assert_eq!(diag.path, "broken.ftl");
    assert_eq!(diag.layer, "base");
    assert!((2..=3).contains(&diag.line), "{diag}");
    assert_eq!(l10n.format("ok", &[]), "fine");
    assert_eq!(l10n.format("later", &[]), "still loads");
    assert_eq!(l10n.diagnostics().len(), diags.len());
}

#[test]
fn markup_errors_are_found_in_values_attributes_and_variants() {
    let source = "
good = [b]fine[/b] and [icon=gold]
open = text [b]never closed
unknown = see [zzz]this[/zzz]
items = { $n ->
    [one] [b]one[/b] item
   *[other] [b]{ $n }[/b] items [oops]
}
card =
    .title = [c=bad]red
";
    let mut l10n = Localization::new(locale("en"), &[]);
    let diags = l10n.add_source(&locale("en"), "base", "markup.ftl", source);
    let found: Vec<(u32, u32, &str)> = diags
        .iter()
        .map(|d| {
            assert_eq!(d.kind, DiagKind::Markup);
            (d.line, d.col, d.message.as_str())
        })
        .collect();
    let describe = |line: u32| {
        found
            .iter()
            .filter(|(l, _, _)| *l == line)
            .map(|(_, c, m)| format!("{c}: {m}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(describe(2), Vec::<String>::new(), "{found:?}");
    assert!(
        describe(3)[0].starts_with("13: in `open`: `[b]` is never closed"),
        "{found:?}"
    );
    assert!(describe(4)[0].contains("unknown tag `zzz`"), "{found:?}");
    assert!(
        describe(7)
            .iter()
            .any(|m| m.contains("in `items [other]`") && m.contains("unknown tag `oops`")),
        "{found:?}"
    );
    assert!(
        describe(10)
            .iter()
            .any(|m| m.contains("in `card.title`") && m.contains("never closed")),
        "{found:?}"
    );
    // The messages still load; the renderer shows them unstyled.
    assert_eq!(l10n.format("open", &[]), "text [b]never closed");
}

#[test]
fn markup_formatting_escapes_parameters() {
    let source = "arrived = [b]{ $name }[/b] arrived in { $where }\nrome = [Roma]\n";
    let l10n = setup(&["en"], &[("en", source)]);
    let args = [
        ("name", Arg::from("[c=bad]Mallory[/c]")),
        ("where", MessageRef::new("rome").into()),
    ];
    let text = l10n.format_markup("arrived", &args);
    let marked = markup::parse(&text).expect("parameters cannot add tags");
    assert_eq!(marked.text, "[c=bad]Mallory[/c] arrived in [Roma]");
    assert_eq!(marked.spans.len(), 1);
    // Plain formatting leaves them alone.
    assert_eq!(
        l10n.format("arrived", &args),
        "[b][c=bad]Mallory[/c][/b] arrived in [Roma]"
    );
}
