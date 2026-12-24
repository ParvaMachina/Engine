//! No message ends the process when it is formatted.
//!
//! Past its ceiling of 100 placeables, Fluent 0.16 panics if one of the placeables it is
//! in sits directly in another or selects on a literal; and plural selection overflows on
//! a number with very many decimals. A message past the ceiling shows as a missing one.

use std::fmt::Write as _;

use parva_l10n::{
    Arg, DiagKind, L10nDiag, Locale, Localization, MAX_CALL_ARGUMENTS, MAX_ENTRY_BYTES, MessageRef,
};

fn locale(tag: &str) -> Locale {
    Locale::parse(tag).expect("a locale")
}

fn load(text: &str) -> (Localization, Vec<L10nDiag>) {
    let en = locale("en");
    let mut l10n = Localization::new(en.clone(), &[]);
    let diags = l10n.add_source(&en, "mod", "x.ftl", text);
    (l10n, diags)
}

/// A source that must load without a diagnostic.
fn clean(text: &str) -> Localization {
    let (l10n, diags) = load(text);
    assert_eq!(diags, [], "{text}");
    l10n
}

/// `big`: more placeables than Fluent formats.
fn big() -> String {
    format!("x = x\nbig = {}\n", "{x}".repeat(101))
}

/// Formats `key`, which goes past the ceiling: it shows as missing and is listed.
fn assert_over(l10n: &Localization, key: &str, args: &[(&str, Arg)]) {
    l10n.clear_format_errors();
    assert_eq!(l10n.format(key, args), key);
    let errors = l10n.format_errors();
    assert!(
        errors
            .iter()
            .any(|(_, name, error)| name == key && error.starts_with("Too many placeables (x.ftl:")),
        "{key}: {errors:?}"
    );
}

#[test]
fn every_way_into_a_placeable_that_fluent_cannot_name() {
    let cases = [
        // A placeable directly in a placeable.
        "a = {{ big }}\n",
        "a = {{{ big }}}\n",
        "a = {\n    {\n        big\n    }\n }\n",
        "a = { { -t } }\n-t = {big}\n",
        "a = {{ -t.part ->\n    *[other] {big}\n }}\n-t = v\n    .part = x\n",
        "a = {{ m.part }}\nm = v\n    .part = {big}\n",
        "a = {{ $n ->\n    *[other] {big}\n }}\n",
        "a = {{ NUMBER(1) ->\n    *[other] {big}\n }}\n",
        // A select on a literal.
        "a = { 1 ->\n    *[other] {big}\n }\n",
        "a = { -1.5 ->\n    *[other] {big}\n }\n",
        "a = { \"s\" ->\n    *[other] {big}\n }\n",
        "a = { \"}\\\"{\" ->\n    *[other] {big}\n }\n",
        "a = {{ 1 ->\n    *[other] {big}\n }}\n",
        "a = {\n 1\n ->\n    *[other] {big}\n }\n",
        // The same inside a variant.
        "a = { $n ->\n    *[other] { 2 ->\n        *[other] {big}\n    }\n }\n",
        "a = { $n ->\n    *[other] {{ big }}\n }\n",
        // Through a term the message refers to.
        "a = { -t }\n-t = {{ big }}\n",
    ];
    for case in cases {
        let l10n = clean(&format!("{}{case}", big()));
        assert_over(&l10n, "a", &[("n", Arg::Int(3))]);
    }
}

#[test]
fn a_chain_of_references_reaches_the_ceiling() {
    let mut text = String::from("m200 = end\n");
    for at in 0..200 {
        let next = at + 1;
        let _ = match at % 3 {
            0 => writeln!(text, "m{at} = {{{{ m{next} }}}}"),
            1 => writeln!(text, "m{at} = {{ 1 ->\n    *[other] {{ m{next} }}\n }}"),
            _ => writeln!(
                text,
                "m{at} = text {{ -t{at} }}\n-t{at} = {{{{ m{next} }}}}"
            ),
        };
    }
    let l10n = clean(&text);
    assert_over(&l10n, "m0", &[]);
    // Near its end the same chain is under the ceiling.
    assert_eq!(l10n.format("m199", &[]), "end");
}

#[test]
fn only_the_branch_that_goes_past_the_ceiling_does() {
    let text = format!(
        "{}a = {{ $n ->\n    [1] {{{{ big }}}}\n   *[other] fine\n }}\n",
        big()
    );
    let l10n = clean(&text);
    assert_over(&l10n, "a", &[("n", Arg::Int(1))]);
    assert_eq!(l10n.format("a", &[("n", Arg::Int(2))]), "fine");
    // A parameter that names the message gets what a missing one shows.
    let inner = Arg::Key(MessageRef {
        key: "big".to_owned(),
        args: Vec::new(),
    });
    let text = format!("{}says = says {{ $what }}\n", big());
    assert_eq!(clean(&text).format("says", &[("what", inner)]), "says big");
}

#[test]
fn cycles_stay_cycles() {
    let text = format!(
        "{}own = a {{{{ own }}}}\none = {{{{ two }}}}\ntwo = {{ 1 ->\n    *[other] {{ one }}\n }}\n\
         call = {{{{ NUMBER(call) }}}}\nloud = {{{{ loud }}}}{}\n",
        big(),
        "{x}".repeat(101)
    );
    let l10n = clean(&text);
    for key in ["own", "one", "two", "call"] {
        let _ = l10n.format(key, &[]);
    }
    assert!(
        l10n.format_errors()
            .iter()
            .any(|(_, _, error)| error.contains("Cyclical"))
    );
    assert_over(&l10n, "loud", &[]);
}

#[test]
fn another_locale_of_the_chain_shows_instead() {
    let (en, tr) = (locale("en"), locale("tr"));
    let mut l10n = Localization::new(en.clone(), std::slice::from_ref(&tr));
    assert_eq!(l10n.add_source(&en, "base", "en.ftl", "a = english\n"), []);
    let text = format!("{}a = {{{{ big }}}}\n", big());
    assert_eq!(l10n.add_source(&tr, "mod", "tr.ftl", &text), []);
    assert_eq!(l10n.format("a", &[]), "english");
    let errors = l10n.format_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, tr);
    assert!(
        errors[0].2.ends_with("(tr.ftl:3:1, layer mod)"),
        "{errors:?}"
    );
}

#[test]
fn messages_over_the_ceiling_however_called_are_diagnostics() {
    let text = format!(
        "{}a = {{{{ big }}}}\nb = fine\n    .tip = {{ 1 ->\n        *[other] {{ big }}\n     }}\n\
         c = {{ $n ->\n    [1] {{ big }}\n   *[other] fine\n }}\n",
        big()
    );
    let l10n = clean(&text);
    let found = l10n.over_limit();
    let places: Vec<(u32, u32)> = found.iter().map(|diag| (diag.line, diag.col)).collect();
    // `a`, the attribute of `b` and `big` itself; `c` only does for some parameters.
    assert_eq!(places, [(3, 1), (4, 1), (2, 1)], "{found:?}");
    for diag in &found {
        assert_eq!(diag.kind, DiagKind::Syntax);
        assert_eq!((diag.path.as_str(), diag.layer.as_str()), ("x.ftl", "mod"));
        assert!(diag.message.contains("more than 100 placeables"), "{diag}");
    }
    assert!(found[1].message.starts_with("`b.tip`"), "{}", found[1]);
    assert_eq!(clean("a = {{ $n }}\n").over_limit(), []);
}

#[test]
fn rewritten_forms_format_as_before() {
    let text = "\
double = <{{ $n }}>
triple = <{ { { $n } } }>
spread = <{
    {
        $n
    }
 }>
call = {{ NUMBER($n, minimumFractionDigits: 2) }}
text = { \"b\" ->
    [a] A
   *[b] B {{ $n }}
 }
number = { 1 ->
    [one] one
   *[other] many
 }
exact = { 2.0 ->
    [2.0] two
   *[other] more
 }
braces = { \"{{ x }}\" } \"{ \"{\" }\"
quoted = { $n ->
   *[other] \"{{ $n }}\" { -1 ->
        [one] -one
       *[other] rest
     }
 }
";
    let l10n = clean(text);
    let format = |key| l10n.format(key, &[("n", Arg::Int(7))]);
    assert_eq!(format("double"), "<7>");
    assert_eq!(format("triple"), "<7>");
    assert_eq!(format("spread"), "<7>");
    assert_eq!(format("call"), "7.00");
    assert_eq!(format("text"), "B 7");
    assert_eq!(format("number"), "one");
    assert_eq!(format("exact"), "two");
    assert_eq!(format("braces"), "{{ x }} \"{\"");
    assert_eq!(format("quoted"), "\"7\" -one");
    assert_eq!(l10n.format_errors(), []);
}

#[test]
fn a_syntax_error_keeps_its_column_next_to_a_literal_selector() {
    let column = |text: &str| {
        let (_, diags) = load(text);
        assert_eq!(diags.len(), 1, "{diags:?}");
        (diags[0].line, diags[0].col)
    };
    // The same error after a selector of the same length that is not rewritten.
    assert_eq!(column("a = { 12 -> x\n"), column("a = { $v -> x\n"));
    assert_eq!(column("a = { \"\" -> x\n"), column("a = { $v -> x\n"));
    assert_eq!(
        column("e = é\nb = é { 12 -> é\n"),
        column("e = é\nb = é { $v -> é\n")
    );
}

#[test]
fn numbers_with_too_many_decimals_are_left_out() {
    let long = "0.0000000000000000000000001";
    for entry in [
        format!("a = {{ {long} ->\n    [one] x\n   *[other] y\n }}\n"),
        "a = { -t(n: 1.00000000000000000000000) }\n-t = { $n ->\n    [one] x\n   *[other] y\n }\n"
            .to_owned(),
        format!("a = {{ NUMBER({long}) ->\n    [one] x\n   *[other] y\n }}\n"),
        format!("a = first\n    .tip = {{ {long} }}\n"),
    ] {
        let (l10n, diags) = load(&format!("kept = Kept {{ 0.000000000000000001 }}\n{entry}"));
        assert_eq!(diags.len(), 1, "{entry}: {diags:?}");
        assert_eq!(diags[0].kind, DiagKind::Syntax);
        assert!(
            diags[0].message.contains("more than 18 decimals"),
            "{}",
            diags[0]
        );
        assert_eq!(l10n.format("a", &[]), "a", "{entry}");
        assert_eq!(l10n.format("kept", &[]), "Kept 0.000000000000000001");
    }
    // Digits in names and in strings are not numbers.
    let digits = "1.00000000000000000000000";
    clean(&format!(
        "x1234567890123456789012345 = {{ \"{digits}\" }} {digits}\n\
         a = {{ x1234567890123456789012345 }}\n"
    ));
}

#[test]
fn the_digit_options_of_number_are_held() {
    let text = "\
plural = { NUMBER($n, minimumFractionDigits: 30) ->
    [one] one
   *[other] other
 }
percent = { NUMBER(1, style: \"percent\", minimumFractionDigits: 100000000000000000000) }
wide = { NUMBER($n, minimumIntegerDigits: 100000000000000000000, useGrouping: \"false\") }
";
    let l10n = clean(text);
    let args = [("n", Arg::Int(1))];
    assert_eq!(l10n.format("plural", &args), "other");
    assert_eq!(
        l10n.format("percent", &args),
        format!("1.{}", "0".repeat(18))
    );
    assert_eq!(l10n.format("wide", &args), format!("{}1", "0".repeat(20)));
    assert_eq!(l10n.over_limit(), []);
}

/// The parser panics while describing such an escape, at load.
#[test]
fn an_escape_cut_short_by_a_wide_character_is_a_diagnostic() {
    for entry in [
        "a = { \"\\ué\" }\n",
        "a = { \"\\u00ğ\" }\n",
        "a = { \"x \\U12345é y\" }\n",
        "a = { NUMBER(1, style: \"\\ué\") }\n",
        "a = v\n    .tip = { \"\\ué\" ->\n       *[other] x\n     }\n",
        "-t = { \"\\ué\" }\n",
    ] {
        let (l10n, diags) = load(&format!("kept = Kept\n{entry}after = After\n"));
        assert_eq!(diags.len(), 1, "{entry}: {diags:?}");
        assert_eq!(
            (diags[0].line, diags[0].kind),
            (2 + u32::from(entry.starts_with("a = v")), DiagKind::Syntax)
        );
        assert!(
            diags[0].message.contains("lacks hexadecimal digits"),
            "{}",
            diags[0]
        );
        assert_eq!(l10n.format("a", &[]), "a");
        assert_eq!(l10n.format("kept", &[]), "Kept");
        assert_eq!(l10n.format("after", &[]), "After");
    }
    // Complete escapes, ones cut short by a narrow character (Fluent describes those)
    // and the same letters outside a string.
    let l10n = clean("a = { \"\\u00e9é\\U01F600é\\\\ué\" } \\ué\n");
    assert_eq!(l10n.format("a", &[]), "éé😀é\\ué \\ué");
    let (_, diags) = load("a = { \"\\u1\" }\n");
    assert!(diags[0].message.contains("unicode"), "{diags:?}");
}

/// The one diagnostic of an entry that was left out, and the messages around it.
fn left_out(entry: &str, what: &str) -> (u32, u32) {
    let text = format!("kept = Kept\n{entry}\nafter = After\n");
    let (l10n, diags) = load(&text);
    let shown: String = entry.chars().take(80).collect();
    assert_eq!(diags.len(), 1, "{shown:?}: {diags:?}");
    assert_eq!(diags[0].kind, DiagKind::Syntax);
    assert!(diags[0].message.contains(what), "{}", diags[0]);
    assert!(
        diags[0].message.ends_with("the entry is skipped"),
        "{}",
        diags[0]
    );
    assert_eq!(l10n.format("a", &[]), "a");
    assert_eq!(l10n.format("kept", &[]), "Kept");
    assert_eq!(l10n.format("after", &[]), "After");
    (diags[0].line, diags[0].col)
}

/// An entry of exactly `bytes` bytes: `a = …`.
fn entry_of(bytes: usize) -> String {
    format!("a = {}", "x".repeat(bytes - 4))
}

#[test]
fn an_entry_holds_sixteen_kib() {
    assert_eq!(MAX_ENTRY_BYTES, 16 * 1024);
    let l10n = clean(&entry_of(MAX_ENTRY_BYTES));
    assert_eq!(l10n.format("a", &[]).len(), MAX_ENTRY_BYTES - 4);
    assert_eq!(
        left_out(&entry_of(MAX_ENTRY_BYTES + 1), "longer than 16 KiB"),
        (2, 1)
    );

    // Blank lines after it and comments around it are not part of it.
    let full = entry_of(MAX_ENTRY_BYTES);
    let around = "c".repeat(MAX_ENTRY_BYTES);
    let l10n = clean(&format!(
        "# {around}\n{full}   \r\n\n\n    \n# {around}\nb = y\n"
    ));
    assert_eq!(l10n.format("b", &[]), "y");

    // Bytes, not characters.
    let wide = format!("a = {}", "é".repeat((MAX_ENTRY_BYTES - 4) / 2));
    clean(&wide);
    left_out(&format!("{wide}x"), "longer than");

    // The lines and attributes of one entry count together; a term is one too.
    let half = "x".repeat(MAX_ENTRY_BYTES / 2);
    left_out(&format!("a = {half}\n    {half}"), "longer than");
    left_out(&format!("a = {half}\n    .tip = {half}"), "longer than");
    left_out(&format!("-t = {half}{half}"), "longer than");
    let l10n = clean(&format!("a = {half}\nb = {half}\n"));
    assert_eq!(l10n.format("b", &[]).len(), half.len());
}

/// `count` arguments, the first one `$n` so that `NUMBER` formats it.
fn arguments(count: usize) -> String {
    let mut all = vec!["$n"];
    all.resize(count, "1");
    all.join(", ")
}

#[test]
fn a_call_holds_thirty_two_arguments() {
    assert_eq!(MAX_CALL_ARGUMENTS, 32);
    let call = |inside: &str| format!("a = {{ NUMBER({inside}) }}");
    let l10n = clean(&call(&arguments(32)));
    assert_eq!(l10n.format("a", &[("n", Arg::Int(7))]), "7");
    let col = u32::try_from(call(&arguments(32)).len()).unwrap();
    assert_eq!(
        left_out(&call(&arguments(33)), "more than 32 arguments"),
        (2, col)
    );

    // However they are written.
    for one in [
        "m",
        "m.tip",
        "m\n    .tip",
        "-t",
        "-t.tip",
        "$n",
        "-2.5",
        "\"a,b\"",
        "{ m }",
        "F()",
    ] {
        let spaced = |count| call(&vec![one; count].join(" "));
        clean(&spaced(32));
        left_out(&spaced(33), "arguments");
    }
    let lines = |count| call(&vec!["\n    m\n   "; count].join(","));
    clean(&lines(32));
    left_out(&lines(33), "arguments");
    // A named argument is one, wherever its value is.
    let named = |count: usize| {
        let named: Vec<String> = (1..count).map(|i| format!("k{i}:\n   \"v\"")).collect();
        call(&format!("$n, {}", named.join(", ")))
    };
    clean(&named(32));
    left_out(&named(33), "arguments");
    // A term call is a call.
    let term = |count| format!("a = {{ -t({}) }}", arguments(count));
    clean(&term(32));
    left_out(&term(33), "arguments");
}

#[test]
fn the_calls_inside_a_call_count_against_it() {
    // The inner call is one argument of the outer one, and its own count too.
    let nested = |inner: usize| {
        format!(
            "a = {{ NUMBER({}, NUMBER({})) }}",
            arguments(15),
            arguments(inner)
        )
    };
    clean(&nested(16));
    left_out(&nested(17), "counting those of the calls inside it");
    let through = |inner: usize| {
        format!(
            "a = {{ NUMBER({{ NUMBER({}) }}, {}) }}",
            arguments(inner),
            arguments(15)
        )
    };
    clean(&through(16));
    left_out(&through(17), "arguments");

    // Each placeable and each variant has its own count.
    let full = arguments(32);
    clean(&format!(
        "a = {{ NUMBER({full}) }} {{ NUMBER({full}) }}\n    .tip = {{ NUMBER({full}) ->\n        \
         [one] {{ NUMBER({full}) }}\n       *[other] {{ NUMBER({full}) }}\n     }}\n\
         b = {{ NUMBER({{ $n ->\n    [1] {{ NUMBER({full}) }}\n   *[other] {{ NUMBER({full}) }}\n }}) }}\n"
    ));
}

/// What the two limits are for: the arguments of every link of a chain are held at
/// once. Here each link holds all it may, and the result still shows.
#[test]
fn the_longest_messages_times_the_most_arguments_still_format() {
    let mut text = entry_of(MAX_ENTRY_BYTES).replace("a =", "t =") + "\n";
    for at in 0..99 {
        let next = if at == 98 {
            "t".to_owned()
        } else {
            format!("m{}", at + 1)
        };
        let _ = writeln!(text, "m{at} = {{ NUMBER({}{next}) }}", "t,".repeat(31));
    }
    let l10n = clean(&text);
    assert_eq!(l10n.format("m0", &[]), "NUMBER()");
    assert!(
        !l10n
            .format_errors()
            .iter()
            .any(|(_, _, error)| error.starts_with("Too many"))
    );
}

#[test]
fn a_named_argument_is_a_string_or_a_number() {
    // A literal may follow any way of writing the name.
    clean("a = { NUMBER($n, style: \"percent\") } { -t(k: 2) } { -t(k:\n   2.5) }");
    for value in ["m", "m.tip", "F()", "NUMBER(1)"] {
        let (line, col) = left_out(&format!("a = {{ -t(k: {value}) }}"), "named argument");
        assert_eq!((line, col), (2, 13), "{value}");
    }
}

/// Without the rule `$k` would copy a string built from other messages at every level of
/// a chain of terms, past what the two limits hold.
#[test]
fn a_built_string_is_not_carried_into_a_term() {
    let mut text = String::new();
    let part = "y".repeat(MAX_ENTRY_BYTES - 100);
    for at in 0..49 {
        let _ = writeln!(text, "p{at} = {part} {{ p{} }}", at + 1);
    }
    let _ = writeln!(text, "p49 = z\nc = {{ $k }}\nm = {{ -u0(k: p0) }}");
    let copies = "$k,".repeat(MAX_CALL_ARGUMENTS - 2);
    for at in 0..24 {
        let _ = writeln!(text, "-u{at} = {{ NUMBER({copies}-u{}(k: c)) }}", at + 1);
    }
    text.push_str("-u24 = end\n");
    let (l10n, diags) = load(&text);
    assert_eq!(diags.len(), 25, "{diags:?}");
    assert!(
        diags
            .iter()
            .all(|diag| diag.message.contains("named argument"))
    );
    assert_eq!(l10n.format("m", &[]), "m");
}

#[test]
fn an_entry_with_many_faults_has_one_diagnostic() {
    let many = "{ -t(k: m, l: F()) } 0.0000000000000000000001 { F(1.0000000000000000000000) }";
    left_out(&format!("a = {}", many.repeat(20)), "named argument");
}

/// The spare braces are taken out before Fluent formats; an error in one must show.
#[test]
fn the_rewriting_does_not_hide_a_syntax_error() {
    let (l10n, diags) = load("a = {{ $n ->\n   *[other] text }\n }\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].line, 2, "{}", diags[0]);
    assert_eq!(l10n.format("a", &[]), "a");

    // At the brace that is wrong, not at one after it.
    let (_, diags) = load("b = {\n  {  }\n }\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!((diags[0].line, diags[0].col), (2, 6), "{}", diags[0]);

    // A literal selector in the first column, in a select without a default.
    let (_, diags) = load("c = {\n1 ->\n   [x] y\n }\n");
    assert_eq!(diags.len(), 1, "{diags:?}");
}

/// Fluent reads blanks with no line break after them as a broken entry.
#[test]
fn an_entry_left_out_at_the_end_of_a_source_has_one_diagnostic() {
    let long = entry_of(MAX_ENTRY_BYTES + 1);
    for entry in [
        "a = { -t(k: b) }",
        "a = { -t(k: b) }\r",
        "a = { 0.0000000000000000000001 }",
        "a = { \"\\u😀\" }",
        "a = {",
        &long,
    ] {
        let text = format!("# c\n{entry}");
        let (l10n, diags) = load(&text);
        let shown: String = entry.chars().take(40).collect();
        assert_eq!(diags.len(), 1, "{shown:?}: {diags:?}");
        assert_eq!(l10n.format("a", &[]), "a");
    }
}

#[test]
fn a_broken_line_does_not_count_for_the_message_before_it() {
    let long = "x".repeat(MAX_ENTRY_BYTES + 1);
    for broken in [
        format!("foo\n    {long}"),
        "\\ NUMBER(1.0000000000000000000000)".to_owned(),
        format!("? {{ F({}) }}", arguments(MAX_CALL_ARGUMENTS + 1)),
    ] {
        let (l10n, diags) = load(&format!("a = fine\n{broken}\nb = too\n"));
        assert_eq!(diags.len(), 1, "{diags:?}");
        assert!(!diags[0].message.contains("skipped"), "{}", diags[0]);
        assert_eq!(l10n.format("a", &[]), "fine");
        assert_eq!(l10n.format("b", &[]), "too");
    }
}

/// What a broken line holds says nothing of the message before it: the check of the
/// ceiling reads which messages one refers to.
#[test]
fn the_ceiling_is_checked_past_a_broken_line() {
    let half = "{ x }".repeat(50);
    let (l10n, diags) = load(&format!(
        "x = x\nhalf = {half}\nbig = {{ half }}{{ half }}\n\\ {{ (\n? {{ (\n"
    ));
    assert!(!diags.is_empty());
    let over = l10n.over_limit();
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].message.starts_with("`big` has more than 100"),
        "{}",
        over[0]
    );
}

#[test]
fn the_ceiling_is_checked_through_attributes_and_terms() {
    let half = "{ x }".repeat(50);
    let base = format!("x = x\nhalf = {half}\n-part = {{ half }}\n");
    for (messages, over) in [
        // Fluent takes the first of an attribute written twice.
        (
            "m = y\n    .a = { half }{ half }\n    .a = y\nbig = { m.a }\n",
            vec!["big", "m.a", "m.a"],
        ),
        ("big = { -part }{ -part }\n", vec!["big"]),
        (
            "m = y\n    .a = { half }\nbig = { m\n    .a }{ m .a }\n",
            vec!["big"],
        ),
        // An attribute that shows its own message, and one that leads back to itself.
        ("m = y\n    .a = { m } and { m }\n", vec![]),
        ("m = { n }\nn = { m }\n", vec![]),
        // A later source takes the whole message, attributes and all.
        ("big = { half }{ half }\n    .a = y\nbig = y\n", vec![]),
    ] {
        let l10n = clean(&format!("{base}{messages}"));
        let mut found: Vec<String> = l10n
            .over_limit()
            .iter()
            .map(|diag| diag.message.split('`').nth(1).unwrap().to_owned())
            .collect();
        found.sort();
        assert_eq!(found, over, "{messages}");
    }
}
