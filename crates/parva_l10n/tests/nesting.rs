//! A translation source that nests too deeply is a diagnostic, not a stack overflow.
//!
//! A stack overflow aborts the process and cannot be caught, so every test that would
//! overflow without the ceiling runs its body in a process of its own (see [`isolated`]).

use std::process::Command;

use parva_l10n::{DiagKind, L10nDiag, Locale, Localization, MAX_PLACEABLE_DEPTH};

const CHILD: &str = "PARVA_L10N_NESTING_CHILD";

/// Runs `body` in a child process of this test binary; `name` is the calling test.
fn isolated(name: &str, body: fn()) {
    if std::env::var_os(CHILD).is_some() {
        body();
        return;
    }
    let out = Command::new(std::env::current_exe().expect("the test binary"))
        .args([name, "--exact", "--nocapture"])
        .env(CHILD, "1")
        .output()
        .expect("the child test runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{name} in its own process: {}\n{stdout}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn en() -> Locale {
    Locale::parse("en").expect("a locale")
}

fn add(text: &str) -> (Localization, Vec<L10nDiag>) {
    let mut l10n = Localization::new(en(), &[]);
    l10n.add_source(&en(), "base", "base.ftl", "kept = Kept\n");
    let diags = l10n.add_source(&en(), "mod", "deep.ftl", text);
    (l10n, diags)
}

/// The one diagnostic of a source that was refused for its depth.
fn refused(text: &str) -> L10nDiag {
    let (l10n, diags) = add(text);
    let shown: String = text.chars().take(60).collect();
    assert_eq!(diags.len(), 1, "{shown:?}: {diags:?}");
    let diag = diags[0].clone();
    assert_eq!(diag.kind, DiagKind::Syntax);
    assert_eq!(
        (diag.path.as_str(), diag.layer.as_str()),
        ("deep.ftl", "mod")
    );
    assert!(
        diag.message.contains("nested more than 8 levels deep") && diag.message.contains("skipped"),
        "{diag}"
    );
    assert_eq!(l10n.diagnostics(), diags);
    // The sources added before it go on working.
    assert_eq!(l10n.format("kept", &[]), "Kept");
    diag
}

fn accepted(text: &str) -> Localization {
    let (l10n, diags) = add(text);
    let shown: String = text.chars().take(60).collect();
    assert_eq!(diags, [], "{shown:?}");
    l10n
}

fn nested(depth: usize, inner: &str) -> String {
    format!("a = {}{inner}{}\n", "{".repeat(depth), "}".repeat(depth))
}

#[test]
fn the_ceiling_is_the_ninth_level() {
    isolated("the_ceiling_is_the_ninth_level", || {
        assert_eq!(MAX_PLACEABLE_DEPTH, 8);
        let l10n = accepted(&nested(8, "\"x\""));
        assert_eq!(l10n.format("a", &[]), "x");

        let diag = refused(&format!("first = 1\n{}", nested(9, "\"x\"")));
        // The 9th `{` of the second line, after `a = `.
        assert_eq!((diag.line, diag.col), (2, 4 + 9));
    });
}

#[test]
fn deeply_nested_placeables_are_a_diagnostic() {
    isolated("deeply_nested_placeables_are_a_diagnostic", || {
        let open = "{".repeat(200_000);
        for source in [
            format!("a = {open}\n"),
            nested(200_000, "\"x\""),
            format!("-t = {open}\n"),
            format!("a =\n    .b = {open}\n"),
            format!("\u{feff}ok = x\na = {open}\r\n"),
            // Braces on lines of their own, in the first column.
            format!("a = {}\n", "{\n".repeat(100_000)),
        ] {
            refused(&source);
        }
    });
}

#[test]
fn deeply_nested_calls_and_selects_are_a_diagnostic() {
    isolated("deeply_nested_calls_and_selects_are_a_diagnostic", || {
        // A call nests without a single further `{`.
        refused(&format!("a = {{ {}\n", "F(".repeat(200_000)));
        refused(&format!("a = {{ -t{}\n", "(-t".repeat(100_000)));
        refused(&format!("a = {{ {}\n", "f\n(".repeat(100_000)));
        // Lines in the first column do not end a call.
        refused(&format!("a = {{ {}\n", "f(\n".repeat(100_000)));
        // Select inside select.
        refused(&format!(
            "a = {}\n",
            "{ $n ->\n   *[other] ".repeat(100_000)
        ));
        // A variant key may stand on a line of its own, in the first column.
        refused(&format!(
            "a = {}\n",
            "{ $n ->\n*[\nother\n] ".repeat(100_000)
        ));
    });
}

#[test]
fn what_could_hide_a_level_does_not() {
    isolated("what_could_hide_a_level_does_not", || {
        let open = "{".repeat(200_000);
        // A closing brace or parenthesis in a string closes nothing.
        refused(&format!("a = {}\n", "{F(\"})\", ".repeat(50_000)));
        // After a broken entry Fluent starts over, and a quote in text opens no string.
        refused(&format!("a = {{ )\nb = \"{open}\n"));
        refused(&format!("a = {{\nb = \"{open}\n"));
        refused(&format!("a = {{ F(x y\nb = \"{open}\n"));
        refused(&format!("a = {{ \"unterminated\nb = \"{open}\n"));
        refused(&format!("a = {{ $x ->\nb = \"{open}\n"));
        refused(&format!("a = {{ F(x: 1, x: 2,\nb\nc = \"{open}\n"));
        refused(&format!("# {{\nb = \"{open}\n"));
    });
}

/// Fluent gives up at the `)`, but the markup scanner would go on into the braces.
#[test]
fn braces_after_a_syntax_error_are_a_diagnostic_too() {
    isolated("braces_after_a_syntax_error_are_a_diagnostic_too", || {
        refused(&format!(
            "ok = Fine\na = {{ ) {}\nb = B\n",
            "{".repeat(500_000)
        ));
        refused(&format!("a = {{ \"\n {}\n", "{".repeat(500_000)));
    });
}

#[test]
fn braces_that_open_nothing_do_not_count() {
    isolated("braces_that_open_nothing_do_not_count", || {
        let many = "{".repeat(1000);
        accepted(&format!("# {many}\n## {many}\n### {many}\na = x\n"));
        let l10n = accepted(&format!("a = {{ \"{many}\" }}\n"));
        assert_eq!(l10n.format("a", &[]), many);
        // The usual way to write a brace, over and over.
        accepted(&format!("a = {}\n", "{ \"{\" }".repeat(1000)));
        accepted(&format!("a = {}\n", "{ \"\\\"{\" }".repeat(1000)));
        accepted(&format!("a = {}\n", "{ \"(\" } ( (".repeat(1000)));
        // Parentheses in text are text.
        accepted(&format!("a = f{}\n", "(".repeat(1000)));
        accepted(&format!(
            "a = {{ $n ->\n   *[other] f{}\n  }}\n",
            "(".repeat(1000)
        ));
        // Closed placeables do not add up, in one entry or across entries.
        accepted(&format!("a = {}\n", "{ $x }".repeat(2_000)));
        let entries: String = (0..2000).map(|n| format!("m{n} = {{ $x }}\n")).collect();
        accepted(&entries);
    });
}

#[test]
fn an_unclosed_placeable_does_not_add_up_with_the_next_entries() {
    let source: String = (0..100).map(|n| format!("m{n} = {{ $x\n")).collect();
    let (_, diags) = add(&source);
    assert!(!diags.is_empty());
    assert!(
        diags.iter().all(|diag| !diag.message.contains("nested")),
        "{diags:?}"
    );
}

#[test]
fn ordinary_translations_are_untouched() {
    let source = "\
# A comment with a { and a (.
-brand = Parva
    .case = nominative
title = { -brand } { \"{\" }x{ \"}\" }
items = { $n ->
    [one] one { -brand } item
   *[other] { NUMBER($n, minimumFractionDigits: 0) } items of { title }
}
nested = { $n ->
    [one]
        { $m ->
            [one] a
           *[other] b
        }
   *[other]
        { \"\" }[b]{ $n }[/b]
}
wrapped = {
    -brand
}
hanging = {
-brand
}
call = { NUMBER(
    $n,
    minimumFractionDigits: 0,
) }
keys = { $n ->
    [
one
    ] one
   *[
other ] other
}
";
    let l10n = accepted(source);
    assert_eq!(l10n.format("title", &[]), "Parva {x}");
    assert_eq!(l10n.format("hanging", &[]), "Parva");
    assert_eq!(l10n.format("items", &[("n", 1.into())]), "one Parva item");
    assert_eq!(l10n.format("call", &[("n", 7.into())]), "7");
}

/// Formatting recurses through the references of a message as well: the longest chain
/// Fluent follows, each link nested to the ceiling in the costliest way, on a stack well
/// under the eight megabytes of a main thread (a debug build needs several times what a
/// release build does).
#[test]
fn the_deepest_accepted_messages_format_on_a_modest_stack() {
    isolated(
        "the_deepest_accepted_messages_format_on_a_modest_stack",
        || {
            let calls = MAX_PLACEABLE_DEPTH / 2;
            let source: String = (0..99)
                .map(|n| {
                    format!(
                        "m{n} = {}m{}{}\n",
                        "{NUMBER(".repeat(calls),
                        n + 1,
                        ")}".repeat(calls)
                    )
                })
                .chain(std::iter::once("m99 = x\n".to_owned()))
                .collect();
            std::thread::Builder::new()
                .stack_size(3 << 20)
                .spawn(move || {
                    let l10n = accepted(&source);
                    let _ = l10n.format("m0", &[]);
                })
                .expect("a thread")
                .join()
                .expect("formatting returns");
        },
    );
}
