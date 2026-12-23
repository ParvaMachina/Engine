//! The stable side of the corpus, included by the `fuzz_corpus` tests only: replaying the
//! committed inputs, holding the seeds to what they are for and writing them.

use std::fs;
use std::path::PathBuf;

/// `fuzz/corpus/<target>`, seen from a crate under `crates/`.
fn directory(target: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fuzz/corpus")
        .join(target)
}

/// The committed inputs of `target` as `(file name, bytes)`, in name order.
fn committed(target: &str) -> Vec<(String, Vec<u8>)> {
    let directory = directory(target);
    let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    assert!(!paths.is_empty(), "{} is empty", directory.display());
    paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, fs::read(&path).unwrap())
        })
        .collect()
}

/// Runs `run` over every committed input of `target`, in name order. The name of the input is
/// printed first, so a panic says which file caused it.
pub fn replay(target: &str, mut run: impl FnMut(&[u8])) {
    for (name, data) in committed(target) {
        println!("replaying fuzz/corpus/{target}/{name}");
        run(&data);
    }
}

/// Holds the seeds of `target` whose names start with `prefix` to `check`, twice over: the ones
/// the harness makes now (`generated`) and the committed files. The files matter because they are
/// what a fuzz run starts from: a format or harness change without `write_seeds` leaves inputs the
/// readers refuse, and a replay that only looks for panics would not say so.
pub fn check_seeds(
    target: &str,
    prefix: &str,
    generated: Vec<(&'static str, Vec<u8>)>,
    mut check: impl FnMut(&str, &[u8]),
) {
    let mut expected: Vec<&str> = generated.iter().map(|(name, _)| *name).collect();
    expected.sort_unstable();
    for (name, data) in &generated {
        assert!(
            name.starts_with(prefix),
            "{name} does not start with {prefix}"
        );
        check(&format!("generated {name}"), data);
    }
    let files: Vec<(String, Vec<u8>)> = committed(target)
        .into_iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .collect();
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names, expected,
        "fuzz/corpus/{target} is out of date: run write_seeds"
    );
    for (name, data) in &files {
        check(&format!("committed {name}"), data);
    }
}

/// Writes `seeds` into the corpus of `target`, replacing files of the same names.
pub fn write(target: &str, seeds: Vec<(&'static str, Vec<u8>)>) {
    let directory = directory(target);
    fs::create_dir_all(&directory).unwrap();
    for (name, bytes) in seeds {
        fs::write(directory.join(name), bytes).unwrap();
    }
}
