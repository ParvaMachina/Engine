//! The static check, and the source scanner against awkward input.

use parva_l10n::{Locale, Localization, check, message_id};

fn locale(tag: &str) -> Locale {
    Locale::parse(tag).expect("valid tag")
}

fn localization(requested: &str, sources: &[(&str, &str)]) -> Localization {
    let mut l10n = Localization::new(locale("en"), &[locale(requested)]);
    for (tag, text) in sources {
        l10n.add_source(&locale(tag), "base", &format!("{tag}.ftl"), text);
    }
    l10n
}

const EN: &str = "
title = Sandbox Realm
greeting = Hello, { $name }!
card = Card
    .tooltip = A card
only-en = Only English
";

const TR: &str = "
title = Kum Havuzu
greeting = Merhaba, { $name }!
card = Kart
    .tooltip = Bir kart
only-tr = Sadece Türkçe
";

fn render(report: &parva_l10n::Report) -> String {
    let mut out = String::new();
    let mut section = |name: &str, items: &[String]| {
        out.push_str(&format!("{name}: {}\n", items.join(", ")));
    };
    section("missing in other", &report.missing_in_other);
    section("extra in other", &report.extra_in_other);
    section("used, missing in base", &report.used_missing_in_base);
    section("used, missing in other", &report.used_missing_in_other);
    for diag in &report.diagnostics {
        out.push_str(&format!("{} ({:?})\n", diag, diag.kind));
    }
    out
}

#[test]
fn the_report_lists_gaps_and_unreachable_messages() {
    let base = localization("en", &[("en", EN)]);
    let other = localization("tr", &[("en", EN), ("tr", TR)]);
    let report = check(&base, &other, &["title", "only-en", "ghost"]);
    insta::assert_snapshot!(render(&report), @"
    missing in other: only-en
    extra in other: only-tr
    used, missing in base: ghost
    used, missing in other: ghost, only-en
    ");
    assert!(report.has_errors());
    assert!(report.has_warnings());
}

#[test]
fn a_complete_translation_is_clean() {
    let en = "a = A\nb = B\n    .tip = tip\n";
    let tr = "a = Ä\nb = Bé\n    .tip = ipucu\n";
    let base = localization("en", &[("en", en)]);
    let other = localization("tr", &[("tr", tr)]);
    let report = check(&base, &other, &["a", "b"]);
    assert!(!report.has_errors(), "{report:?}");
    assert!(!report.has_warnings(), "{report:?}");
}

#[test]
fn an_untranslated_attribute_is_a_gap() {
    let en = "b = B\n    .tip = tip\n";
    let tr = "b = Bé\n";
    let base = localization("en", &[("en", en)]);
    let other = localization("tr", &[("tr", tr)]);
    let report = check(&base, &other, &[]);
    assert_eq!(report.missing_in_other, ["b.tip"]);
}

#[test]
fn diagnostics_of_both_sides_reach_the_report() {
    let base = localization("en", &[("en", "a = [b]open\n")]);
    let other = localization("tr", &[("tr", "a = { $x\n")]);
    let report = check(&base, &other, &[]);
    assert!(report.has_errors());
    assert_eq!(report.diagnostics.len(), 2, "{:?}", report.diagnostics);
    assert_eq!(report.diagnostics[0].path, "en.ftl");
    assert_eq!(report.diagnostics[1].path, "tr.ftl");
}

#[test]
fn hostile_source_never_panics_or_hangs() {
    let inputs = [
        "",
        "=",
        "a =",
        "a = {",
        "a = { $x ->",
        "a = { $x ->\n    [",
        "a = { $x ->\n    [one",
        "a = { $x ->\n    [one] x\n",
        "a = { $x ->\n   *[other] [b]x",
        "-term = x\n    .attr =",
        "a = \"{\"",
        "{{{{",
        "a = { \"}\" } [b]x[/b]",
        "a = { \"unterminated\n",
        "a = { $x -> }",
        "a =\n    .\n    .b\n    .c =",
        "\u{feff}a = bom\n",
        "a = x\r\nb = [b]y\r\n",
        "# comment [b]\n### group\n## sub\na = x\n",
        "a = [b][i][c=x][link=y][icon=z]",
        "a = \\[ \\] \\\\ [",
        "ğ = x\n",
        "a = İstanbul [b]düştü[/b] { $n ->\n    [one] bir\n   *[other] çok\n  }\n",
    ];
    for input in inputs {
        let mut l10n = Localization::new(locale("en"), &[]);
        let diags = l10n.add_source(&locale("en"), "base", "hostile.ftl", input);
        for diag in &diags {
            assert!(diag.line >= 1 && diag.col >= 1, "{input:?}: {diag}");
        }
        // Whatever loaded, formatting is total.
        let _ = l10n.format("a", &[("x", 1.into()), ("n", 2.into())]);
        let _ = l10n.format_markup("a", &[]);
    }
}

#[test]
fn crlf_and_multiline_values_are_scanned() {
    let source = "long = first line [b]\r\n    second line[/b]\r\nother = [i]x\r\n";
    let mut l10n = Localization::new(locale("en"), &[]);
    let diags = l10n.add_source(&locale("en"), "base", "crlf.ftl", source);
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].line, 3);
    assert!(diags[0].message.contains("`[i]` is never closed"));
}

#[test]
fn the_base_side_is_the_base_locale_whatever_it_requested() {
    // A `base` built with a requested locale still contributes its base locale's messages.
    let base = localization("tr", &[("en", "a = A\nb = B\n"), ("tr", "a = Ä\n")]);
    let other = localization("tr", &[("tr", "a = Ä\n")]);
    let report = check(&base, &other, &[]);
    assert_eq!(report.missing_in_other, ["b"]);
}

#[test]
fn a_dotted_text_key_is_the_hyphenated_message() {
    let en = "event-harvest_failure-title = Harvest failed\ncard = Card\n    .title = Title\n";
    let tr = "event-harvest_failure-title = Hasat kötü\n";
    let base = localization("en", &[("en", en)]);
    let other = localization("tr", &[("tr", tr)]);
    assert_eq!(
        message_id("event.harvest_failure.title"),
        "event-harvest_failure-title"
    );
    assert_eq!(message_id("card"), "card");

    // The lookup at run time and the check agree.
    assert!(base.has_message("event.harvest_failure.title"));
    assert!(base.has_message("event-harvest_failure-title"));
    assert_eq!(
        other.format("event.harvest_failure.title", &[]),
        "Hasat kötü"
    );
    assert_eq!(
        other.format_markup("event.harvest_failure.title", &[]),
        "Hasat kötü"
    );
    // An attribute is asked for by name; a dotted key is a message, not an attribute.
    assert!(!base.has_message("card.title"));
    assert_eq!(base.format_attr("card", "title", &[]), "Title");
    let report = check(
        &base,
        &other,
        &["event.harvest_failure.title", "card.title"],
    );
    assert_eq!(report.used_missing_in_base, ["card.title"]);
    assert_eq!(report.used_missing_in_other, ["card.title"]);
}
