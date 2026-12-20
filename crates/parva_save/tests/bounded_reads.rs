//! Guard: sections are opened, inflated and deserialised in exactly one place.
//!
//! `container.rs` holds the only decompressor and the only `postcard`
//! deserialisation, behind `SectionReader`, which enforces the compressed,
//! inflated and element-count ceilings and the dump budget on every call. This
//! test fails if any other source file (in any `src/` subdirectory) mentions
//! the codecs or the deserialiser, by path or by bare name after a `use`.
//!
//! It is a text check, not a compiler guarantee: `inflate` and `leading_count`
//! are private to `container.rs`, but the `postcard` and `zstd` crates are
//! reachable from every module, so this guard is what keeps them out of reach.

use std::path::Path;

/// What outside `container.rs` may still mention: writing, never reading.
const ALLOWED: &[&str] = &[
    "postcard::to_allocvec",
    "zstd::bulk::compress",
    "lz4_flex::block::compress",
    // The bounded reader's own method.
    "reader.postcard(",
    // The text of `SaveError::Decompress`.
    "does not decompress",
];

/// Anything that names a codec or the deserialiser, or opens bytes, by path or
/// by bare name (after a `use`), is out of bounds once the allowed text is removed.
const FORBIDDEN: &[&str] = &[
    "postcard",
    "zstd",
    "lz4_flex",
    "take_from_bytes",
    "from_bytes",
    "from_io",
    "decompress",
    "decode_all",
    "serde_json::from_",
];

fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn sources() -> Vec<(String, String)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect(&dir, &mut files);
    files.sort();
    files
        .into_iter()
        .map(|path| {
            (
                path.strip_prefix(&dir)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                std::fs::read_to_string(path).unwrap(),
            )
        })
        .collect()
}

/// The code of a file: comments dropped, allowed text removed.
fn code_of(text: &str) -> String {
    let mut code: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for allowed in ALLOWED {
        code = code.replace(allowed, "");
    }
    code
}

#[test]
fn only_the_bounded_reader_inflates_or_deserialises_untrusted_bytes() {
    let sources = sources();
    assert!(sources.len() > 10);
    for (file, text) in &sources {
        if file == "container.rs" {
            continue;
        }
        let code = code_of(text);
        for pattern in FORBIDDEN {
            assert!(
                !code.contains(pattern),
                "{file} mentions `{pattern}` outside the bounded section reader"
            );
        }
    }
    // The guard is only meaningful while the reader really holds them.
    let container = &sources
        .iter()
        .find(|(file, _)| file == "container.rs")
        .unwrap()
        .1;
    for needed in ["zstd::bulk::decompress", "postcard::take_from_bytes"] {
        assert!(container.contains(needed), "container.rs lost `{needed}`");
    }
}

#[test]
fn the_guard_catches_a_bare_name_import() {
    // A `use` followed by a bare call is still a mention of the crate.
    let sneaky =
        "use postcard::take_from_bytes;\nfn f(b: &[u8]) { let _ = take_from_bytes::<u8>(b); }";
    let code = code_of(sneaky);
    assert!(FORBIDDEN.iter().any(|pattern| code.contains(pattern)));
}

#[test]
fn the_raw_section_accessors_are_gone() {
    // `Container::section` returned inflated bytes with only the container-wide
    // ceiling; it must not come back.
    for (file, text) in sources() {
        assert!(
            !text.contains("pub fn section(&self, name: &str) -> Result<Vec<u8>"),
            "{file} brings back an unbounded section accessor"
        );
    }
}
