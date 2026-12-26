//! Temporary files that a killed process left behind do not stop a later write,
//! and are not touched by it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use parva_save::{write_atomic, write_atomic_with};

/// More names than every write of this test binary takes.
const LEFTOVERS: u32 = 1_000;

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("atomic-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The name of the temporary file a process with this id gives `file`.
fn temp_name(file: &str, counter: u32) -> String {
    format!("{file}.tmp-{}-{counter}", std::process::id())
}

fn names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn leftovers_of_an_earlier_process_are_skipped_and_kept() {
    let dir = scratch("leftovers");
    for counter in 0..LEFTOVERS {
        fs::write(
            dir.join(temp_name("world.prvs", counter)),
            b"someone else's",
        )
        .unwrap();
    }
    let path = dir.join("world.prvs");

    write_atomic(&path, b"first").unwrap();
    write_atomic(&path, b"second").unwrap();

    assert_eq!(fs::read(&path).unwrap(), b"second");
    for counter in 0..LEFTOVERS {
        let leftover = dir.join(temp_name("world.prvs", counter));
        assert_eq!(fs::read(leftover).unwrap(), b"someone else's");
    }
    assert_eq!(names(&dir).len(), LEFTOVERS as usize + 1);
}

#[test]
fn a_failed_write_removes_only_its_own_temporary_file() {
    let dir = scratch("failed");
    for counter in 0..LEFTOVERS {
        fs::write(
            dir.join(temp_name("world.prvs", counter)),
            b"someone else's",
        )
        .unwrap();
    }
    let before = names(&dir);

    let failed = write_atomic_with(&dir.join("world.prvs"), |_| {
        Err(std::io::Error::other("the disk is full"))
    });

    assert!(failed.is_err());
    assert_eq!(names(&dir), before);
}

#[cfg(unix)]
#[test]
fn a_link_under_a_temporary_name_is_not_written_through() {
    let dir = scratch("link");
    let victim = dir.join("victim");
    fs::write(&victim, b"untouched").unwrap();
    for counter in 0..LEFTOVERS {
        std::os::unix::fs::symlink(&victim, dir.join(temp_name("world.prvs", counter))).unwrap();
    }

    write_atomic(&dir.join("world.prvs"), b"new").unwrap();

    assert_eq!(fs::read(&victim).unwrap(), b"untouched");
    assert_eq!(fs::read(dir.join("world.prvs")).unwrap(), b"new");
}
