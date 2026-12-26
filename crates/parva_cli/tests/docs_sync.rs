//! `docs/error-codes.md` is written by hand; this test keeps it equal to the
//! catalogues in code (`codes.rs`, `exit.rs`, and the content catalogue of
//! `parva_content`), so a code added in one place and forgotten in the other
//! fails the build instead of misleading a reader.

use std::path::PathBuf;

use parva_cli::{codes, exit};

fn docs() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/error-codes.md");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The rows of the first table under the heading `## <title>`, as trimmed cells
/// without the header row and the separator row.
fn table(docs: &str, title: &str) -> Vec<Vec<String>> {
    let heading = format!("## {title}");
    let mut lines = docs.lines().skip_while(|line| line.trim_end() != heading);
    assert!(
        lines.next().is_some(),
        "docs/error-codes.md has no `{heading}` section"
    );
    let rows: Vec<Vec<String>> = lines
        .take_while(|line| !line.starts_with("## "))
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            line.trim()
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_owned())
                .collect()
        })
        .collect();
    assert!(rows.len() > 2, "the `{title}` table is empty");
    rows.into_iter().skip(2).collect()
}

/// `` `text` `` without its backticks.
fn code(cell: &str) -> &str {
    cell.strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .unwrap_or_else(|| panic!("`{cell}` is not in backticks"))
}

#[test]
fn the_exit_code_table_matches_the_code() {
    let rows = table(&docs(), "Exit codes");
    let documented: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| {
            (
                code(&row[0]).to_owned(),
                code(&row[1]).to_owned(),
                row[2].clone(),
            )
        })
        .collect();
    let expected: Vec<(String, String, String)> = exit::DOCUMENTED
        .iter()
        .map(|(number, name, meaning)| {
            (
                number.to_string(),
                (*name).to_owned(),
                (*meaning).to_owned(),
            )
        })
        .collect();
    assert_eq!(documented, expected, "docs/error-codes.md, `Exit codes`");
}

#[test]
fn the_command_error_table_matches_the_catalogue() {
    let rows = table(&docs(), "Command error codes");
    let documented: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| (code(&row[0]).to_owned(), row[1].clone(), row[2].clone()))
        .collect();
    let expected: Vec<(String, String, String)> = codes::CATALOGUE
        .iter()
        .map(|entry| {
            let name = exit::DOCUMENTED
                .iter()
                .find(|(number, _, _)| *number == entry.exit)
                .map_or("?", |(_, name, _)| *name);
            (
                entry.code.to_owned(),
                format!("`{}` ({name})", entry.exit),
                entry.summary.to_owned(),
            )
        })
        .collect();
    assert_eq!(
        documented, expected,
        "docs/error-codes.md, `Command error codes`"
    );
}

#[test]
fn the_validate_diagnostic_table_matches_the_code() {
    let rows = table(&docs(), "Validate diagnostics");
    let documented: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| (code(&row[0]).to_owned(), row[1].clone(), row[2].clone()))
        .collect();
    let expected: Vec<(String, String, String)> = codes::DIAGNOSTICS
        .iter()
        .map(|entry| {
            (
                entry.code.to_owned(),
                entry.severity.to_owned(),
                entry.summary.to_owned(),
            )
        })
        .collect();
    assert_eq!(
        documented, expected,
        "docs/error-codes.md, `Validate diagnostics`"
    );
}

#[test]
fn the_content_diagnostic_table_lists_the_content_catalogue() {
    let rows = table(&docs(), "Content diagnostics");
    let documented: Vec<String> = rows.iter().map(|row| code(&row[0]).to_owned()).collect();
    let expected: Vec<String> = parva_content::catalogue()
        .iter()
        .map(|(code, _)| (*code).to_owned())
        .collect();
    assert_eq!(
        documented, expected,
        "docs/error-codes.md, `Content diagnostics`"
    );
}

#[test]
fn every_code_the_prose_names_exists() {
    // The notes under the tables name codes in backticks; a renamed or retired
    // code must not linger there.
    let docs = docs();
    let known: std::collections::BTreeSet<&str> = codes::CATALOGUE
        .iter()
        .map(|entry| entry.code)
        .chain(codes::DIAGNOSTICS.iter().map(|entry| entry.code))
        .collect();
    let content: Vec<&str> = parva_content::catalogue()
        .iter()
        .map(|(code, _)| *code)
        .collect();
    for word in docs.split('`').skip(1).step_by(2) {
        let looks_like_code = word.contains('.')
            && !word.contains(' ')
            && !word.contains('<')
            && !word.contains('/')
            && !word.ends_with(".md")
            && !word.ends_with(".jsonc")
            && word.split('.').all(|part| {
                !part.is_empty() && part.chars().all(|c| c.is_ascii_lowercase() || c == '_')
            });
        let area = word.split('.').next().unwrap_or("");
        let owned_area = matches!(
            area,
            "usage"
                | "io"
                | "content"
                | "game"
                | "sim"
                | "save"
                | "trace"
                | "replay"
                | "bake"
                | "bench"
                | "internal"
                | "setup"
                | "layer"
                | "l10n"
                | "swap"
                | "rules"
                | "config"
                | "mode"
                | "query"
                | "state"
                | "lab"
                | "mcp"
        );
        if looks_like_code && owned_area {
            assert!(
                known.contains(word) || content.contains(&word),
                "docs/error-codes.md names `{word}`, which is in no catalogue"
            );
        }
    }
}
