//! The log file that rotates by size.

mod common;

use std::io::Write;

use parva_host::{LogFile, LogFileConfig, LogFileError, RotatingFile};

use common::TestDir;

const MAX: u64 = 1024;

fn config(dir: &TestDir, keep: usize) -> LogFileConfig {
    LogFileConfig::new(dir.path(), MAX, keep)
}

fn read(dir: &TestDir, name: &str) -> String {
    std::fs::read_to_string(dir.path().join(name)).unwrap()
}

/// A line of exactly `len` bytes (the newline included), numbered `n`.
fn line(n: usize, len: usize) -> String {
    let head = format!("{n:06} ");
    format!("{head}{}\n", "x".repeat(len - head.len() - 1))
}

fn numbers_in(text: &str) -> Vec<usize> {
    text.lines()
        .map(|line| line[..6].parse().unwrap())
        .collect()
}

#[test]
fn a_log_file_appends_and_continues_where_it_stopped() {
    let dir = TestDir::new("append");
    {
        let mut log = RotatingFile::open(config(&dir, 2)).unwrap();
        assert!(log.is_empty());
        log.write_all(b"first\n").unwrap();
        log.flush().unwrap();
        assert_eq!(log.len(), 6);
    }
    let mut log = RotatingFile::open(config(&dir, 2)).unwrap();
    assert_eq!(log.len(), 6, "an existing file is appended to");
    log.write_all(b"second\n").unwrap();
    assert_eq!(read(&dir, "parva.log"), "first\nsecond\n");
    assert_eq!(dir.names(), ["parva.log"]);
}

#[test]
fn a_file_rotates_at_its_size_and_only_the_newest_are_kept() {
    let dir = TestDir::new("rotate");
    let mut log = RotatingFile::open(config(&dir, 3)).unwrap();
    // 128-byte lines: eight to a file.
    for n in 0..100 {
        log.write_all(line(n, 128).as_bytes()).unwrap();
    }
    log.flush().unwrap();

    // The names carry no date or time, only the position.
    assert_eq!(
        dir.names(),
        ["parva.log", "parva.log.1", "parva.log.2", "parva.log.3"]
    );
    for name in dir.names() {
        let size = std::fs::metadata(dir.path().join(&name)).unwrap().len();
        assert!(size <= MAX, "{name} is {size} bytes");
    }
    // Oldest to newest, the files hold consecutive lines up to the last one.
    let mut all = Vec::new();
    for name in ["parva.log.3", "parva.log.2", "parva.log.1", "parva.log"] {
        all.extend(numbers_in(&read(&dir, name)));
    }
    assert_eq!(all.last(), Some(&99));
    assert!(all.windows(2).all(|pair| pair[1] == pair[0] + 1), "{all:?}");
    // 100 lines, 8 per file: the active file holds 4 and three full ones before it.
    assert_eq!(all.len(), 28);
    assert_eq!(numbers_in(&read(&dir, "parva.log")), [96, 97, 98, 99]);
}

#[test]
fn a_full_file_rotates_on_the_next_write_not_before() {
    let dir = TestDir::new("exact");
    let mut log = RotatingFile::open(config(&dir, 2)).unwrap();
    log.write_all(&[b'a'; MAX as usize]).unwrap();
    assert_eq!(dir.names(), ["parva.log"], "exactly full is not over");
    assert_eq!(log.len(), MAX);
    log.write_all(b"b").unwrap();
    assert_eq!(dir.names(), ["parva.log", "parva.log.1"]);
    assert_eq!(read(&dir, "parva.log"), "b");
    assert_eq!(read(&dir, "parva.log.1").len(), MAX as usize);
}

#[test]
fn a_line_that_does_not_fit_the_room_goes_whole_to_the_next_file() {
    let dir = TestDir::new("whole");
    let mut log = RotatingFile::open(config(&dir, 4)).unwrap();
    // 600 + 600 > 1024: the second line starts a new file instead of being cut.
    log.write_all(line(1, 600).as_bytes()).unwrap();
    log.write_all(line(2, 600).as_bytes()).unwrap();
    assert_eq!(numbers_in(&read(&dir, "parva.log.1")), [1]);
    assert_eq!(numbers_in(&read(&dir, "parva.log")), [2]);
}

#[test]
fn one_write_longer_than_the_ceiling_is_split_and_no_file_passes_it() {
    let dir = TestDir::new("huge");
    let mut log = RotatingFile::open(config(&dir, 5)).unwrap();
    let data = vec![b'z'; MAX as usize * 3 + 10];
    log.write_all(&data).unwrap();
    let mut total = 0;
    for name in dir.names() {
        let size = std::fs::metadata(dir.path().join(&name)).unwrap().len();
        assert!(size <= MAX, "{name} is {size} bytes");
        total += size;
    }
    assert_eq!(
        total,
        data.len() as u64,
        "nothing is lost while the files are kept"
    );
}

#[test]
fn with_nothing_kept_the_file_starts_over() {
    let dir = TestDir::new("keep0");
    let mut log = RotatingFile::open(config(&dir, 0)).unwrap();
    for n in 0..20 {
        log.write_all(line(n, 128).as_bytes()).unwrap();
    }
    assert_eq!(dir.names(), ["parva.log"]);
    let numbers = numbers_in(&read(&dir, "parva.log"));
    assert_eq!(numbers.last(), Some(&19));
}

#[test]
fn old_files_beyond_keep_are_removed_when_the_setting_shrinks() {
    let dir = TestDir::new("shrink");
    {
        let mut log = RotatingFile::open(config(&dir, 5)).unwrap();
        for n in 0..60 {
            log.write_all(line(n, 128).as_bytes()).unwrap();
        }
    }
    assert_eq!(dir.names().len(), 6, "{:?}", dir.names());
    // Files that are not the log's own stay where they are.
    std::fs::write(dir.path().join("parva.log.bak"), "mine").unwrap();
    std::fs::write(dir.path().join("other.log.9"), "mine").unwrap();

    let mut log = RotatingFile::open(config(&dir, 2)).unwrap();
    for n in 60..80 {
        log.write_all(line(n, 128).as_bytes()).unwrap();
    }
    assert_eq!(
        dir.names(),
        [
            "other.log.9",
            "parva.log",
            "parva.log.1",
            "parva.log.2",
            "parva.log.bak"
        ]
    );
}

#[test]
fn invalid_settings_are_refused() {
    let dir = TestDir::new("invalid");
    let bad = [
        LogFileConfig::new(dir.path(), MAX - 1, 1),
        LogFileConfig::new(dir.path(), MAX, 101),
        LogFileConfig {
            file_name: String::new(),
            ..config(&dir, 1)
        },
        LogFileConfig {
            file_name: "../escape.log".to_owned(),
            ..config(&dir, 1)
        },
        LogFileConfig {
            file_name: "sub/x.log".to_owned(),
            ..config(&dir, 1)
        },
        LogFileConfig {
            file_name: "..".to_owned(),
            ..config(&dir, 1)
        },
        LogFileConfig {
            file_name: "a\\b".to_owned(),
            ..config(&dir, 1)
        },
    ];
    for config in bad {
        let error = RotatingFile::open(config.clone()).unwrap_err();
        assert!(
            matches!(error, LogFileError::InvalidConfig(_)),
            "{config:?}: {error}"
        );
    }
    assert!(
        dir.names().is_empty(),
        "a refused configuration writes nothing"
    );
}

#[test]
fn the_directory_is_made_and_a_directory_in_place_of_the_file_is_refused() {
    let dir = TestDir::new("make");
    let nested = dir.path().join("a").join("b");
    RotatingFile::open(LogFileConfig::new(&nested, MAX, 1)).unwrap();
    assert!(nested.join("parva.log").is_file());

    std::fs::create_dir(nested.join("other.log")).unwrap();
    let mut config = LogFileConfig::new(&nested, MAX, 1);
    config.file_name = "other.log".to_owned();
    assert!(matches!(
        RotatingFile::open(config).unwrap_err(),
        LogFileError::NotAFile(_)
    ));
}

#[cfg(unix)]
#[test]
fn a_planted_link_is_not_followed() {
    let dir = TestDir::new("link");
    let target = dir.path().join("elsewhere");
    std::fs::write(&target, "keep me").unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir(&logs).unwrap();
    std::os::unix::fs::symlink(&target, logs.join("parva.log")).unwrap();
    let error = RotatingFile::open(LogFileConfig::new(&logs, MAX, 1)).unwrap_err();
    assert!(matches!(error, LogFileError::NotAFile(_)), "{error}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep me");
}

#[test]
fn many_threads_write_whole_lines() {
    let dir = TestDir::new("threads");
    let log = LogFile::open(LogFileConfig::new(dir.path(), 64 * 1024, 2)).unwrap();
    let handles: Vec<_> = (0..4usize)
        .map(|thread| {
            let log = log.clone();
            std::thread::spawn(move || {
                let mut log = log;
                for n in 0..200usize {
                    let text = format!("{thread}:{n:04}:{}\n", "y".repeat(20));
                    log.write_all(text.as_bytes()).unwrap();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let text = read(&dir, "parva.log");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 800);
    for line in &lines {
        assert_eq!(line.len(), 2 + 4 + 1 + 20 + 1 - 1, "{line:?}");
        assert!(line.ends_with(&"y".repeat(20)));
    }
    // Each thread's own lines are in order.
    for thread in 0..4 {
        let own: Vec<&&str> = lines
            .iter()
            .filter(|line| line.starts_with(&format!("{thread}:")))
            .collect();
        assert_eq!(own.len(), 200);
        assert!(own.windows(2).all(|pair| pair[0] < pair[1]));
    }
    assert_eq!(log.active_path(), dir.path().join("parva.log"));
}

#[test]
fn a_shared_log_rotates_too() {
    let dir = TestDir::new("shared-rotate");
    let log = LogFile::open(config(&dir, 2)).unwrap();
    let mut writer = &log;
    for n in 0..50 {
        writer.write_all(line(n, 128).as_bytes()).unwrap();
    }
    writer.flush().unwrap();
    assert_eq!(dir.names(), ["parva.log", "parva.log.1", "parva.log.2"]);
}
