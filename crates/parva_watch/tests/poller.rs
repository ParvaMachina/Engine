//! Tests of the polling watcher on real directories. The modification times are set by hand, so
//! nothing here sleeps to wait for the clock.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use parva_watch::{Change, ChangeKind, Poller};

/// A scratch directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "parva_watch-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch directory");
        Self(path)
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.join(relative)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + seconds)
}

/// Writes a file and gives it a chosen modification time.
fn write(path: &Path, text: &str, seconds: u64) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, text).expect("write file");
    File::options()
        .write(true)
        .open(path)
        .expect("open file")
        .set_modified(at(seconds))
        .expect("set modification time");
}

fn kinds(changes: &[Change]) -> Vec<(String, ChangeKind)> {
    changes
        .iter()
        .map(|c| {
            (
                c.path.file_name().map_or_else(
                    || c.path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                ),
                c.kind,
            )
        })
        .collect()
}

fn poller(root: &Scratch) -> Poller {
    Poller::new([root.0.clone()], Duration::from_millis(10))
}

#[test]
fn the_first_pass_reports_nothing_for_files_already_there() {
    let dir = Scratch::new("baseline");
    write(&dir.path("a.wgsl"), "one", 1);
    let mut watcher = poller(&dir);
    assert!(watcher.poll().is_empty());
    assert_eq!(watcher.tracked_files(), 1);
    assert!(watcher.poll().is_empty());
}

#[test]
fn a_change_is_reported_on_the_second_pass_that_sees_it() {
    let dir = Scratch::new("stable");
    let file = dir.path("a.wgsl");
    write(&file, "one", 1);
    let mut watcher = poller(&dir);
    watcher.poll();

    write(&file, "two!", 2);
    // First sight of the new stamp: not yet.
    assert!(watcher.poll().is_empty());
    // Same stamp twice in a row: now.
    assert_eq!(
        kinds(&watcher.poll()),
        vec![("a.wgsl".into(), ChangeKind::Modified)]
    );
    // And only once.
    assert!(watcher.poll().is_empty());
}

#[test]
fn a_file_that_keeps_changing_waits_until_it_rests() {
    let dir = Scratch::new("noisy");
    let file = dir.path("a.wgsl");
    write(&file, "x", 1);
    let mut watcher = poller(&dir);
    watcher.poll();
    for (i, seconds) in (2..6).enumerate() {
        write(&file, &"x".repeat(i + 2), seconds);
        assert!(watcher.poll().is_empty(), "pass {i} must not report yet");
    }
    assert_eq!(
        kinds(&watcher.poll()),
        vec![("a.wgsl".into(), ChangeKind::Modified)]
    );
}

#[test]
fn new_files_in_new_directories_are_created_and_removed_files_removed() {
    let dir = Scratch::new("lifecycle");
    write(&dir.path("keep.txt"), "k", 1);
    write(&dir.path("gone.txt"), "g", 1);
    let mut watcher = poller(&dir);
    watcher.poll();

    write(&dir.path("nested/deep/new.txt"), "n", 2);
    fs::remove_file(dir.path("gone.txt")).expect("remove");
    let first = watcher.poll();
    assert_eq!(
        kinds(&first),
        vec![("gone.txt".into(), ChangeKind::Removed)]
    );
    assert_eq!(
        kinds(&watcher.poll()),
        vec![("new.txt".into(), ChangeKind::Created)]
    );
    assert!(watcher.poll().is_empty());
}

#[test]
fn a_file_removed_before_it_settled_is_never_reported() {
    let dir = Scratch::new("flicker");
    write(&dir.path("anchor.txt"), "a", 1);
    let mut watcher = poller(&dir);
    watcher.poll();
    write(&dir.path("temp.swp"), "t", 2);
    assert!(watcher.poll().is_empty());
    fs::remove_file(dir.path("temp.swp")).expect("remove");
    assert!(watcher.poll().is_empty());
    assert!(watcher.poll().is_empty());
}

#[test]
fn a_missing_root_is_reported_once_and_the_watcher_keeps_going() {
    let dir = Scratch::new("missing");
    let root = dir.path("assets");
    write(&root.join("a.txt"), "a", 1);
    let mut watcher = Poller::new([root.clone()], Duration::from_millis(10));
    watcher.poll();

    fs::remove_dir_all(&root).expect("remove root");
    let gone = watcher.poll();
    assert_eq!(
        gone,
        vec![Change {
            path: root.clone(),
            kind: ChangeKind::RootMissing
        }]
    );
    assert_eq!(watcher.tracked_files(), 0);
    assert!(watcher.poll().is_empty(), "reported once");

    // The root comes back: its files are new.
    write(&root.join("a.txt"), "a", 3);
    assert!(watcher.poll().is_empty());
    assert_eq!(
        kinds(&watcher.poll()),
        vec![("a.txt".into(), ChangeKind::Created)]
    );
}

#[test]
fn a_root_missing_from_the_start_is_reported_by_the_first_pass() {
    let dir = Scratch::new("never");
    let root = dir.path("nope");
    let mut watcher = Poller::new([root.clone()], Duration::from_millis(10));
    let first = watcher.poll();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, ChangeKind::RootMissing);
    assert!(watcher.poll().is_empty());
}

#[test]
fn a_single_file_can_be_a_root() {
    let dir = Scratch::new("file-root");
    let file = dir.path("only.ron");
    write(&file, "1", 1);
    let mut watcher = Poller::new([file.clone()], Duration::from_millis(10));
    watcher.poll();
    write(&file, "22", 2);
    watcher.poll();
    assert_eq!(
        watcher.poll(),
        vec![Change {
            path: file,
            kind: ChangeKind::Modified
        }]
    );
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_not_followed_out_of_the_root() {
    let dir = Scratch::new("links");
    let outside = Scratch::new("links-outside");
    write(&outside.path("secret.txt"), "s", 1);
    let root = dir.path("root");
    write(&root.join("a.txt"), "a", 1);
    std::os::unix::fs::symlink(&outside.0, root.join("escape")).expect("symlink");
    let mut watcher = Poller::new([root.clone()], Duration::from_millis(10));
    watcher.poll();
    assert_eq!(watcher.tracked_files(), 1);

    write(&outside.path("secret.txt"), "changed", 2);
    watcher.poll();
    assert!(watcher.poll().is_empty());
}

#[cfg(unix)]
#[test]
fn an_unreadable_directory_is_reported_once_and_its_files_are_not_called_removed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = Scratch::new("denied");
    write(&dir.path("open/a.txt"), "a", 1);
    write(&dir.path("locked/b.txt"), "b", 1);
    let mut watcher = poller(&dir);
    watcher.poll();
    assert_eq!(watcher.tracked_files(), 2);

    let locked = dir.path("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    // Running as root ignores the mode; then there is nothing to observe.
    let readable = fs::read_dir(&locked).is_ok();
    let first = watcher.poll();
    let second = watcher.poll();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod back");
    if readable {
        return;
    }
    assert_eq!(
        first,
        vec![Change {
            path: locked,
            kind: ChangeKind::Unreadable
        }]
    );
    assert!(second.is_empty(), "reported once, and b.txt is not Removed");
    assert_eq!(watcher.tracked_files(), 2);
}

#[test]
fn spawned_watcher_delivers_a_batch_and_stops_when_dropped() {
    let dir = Scratch::new("spawn");
    let file = dir.path("a.txt");
    write(&file, "1", 1);
    let mut watcher = Poller::new([dir.0.clone()], Duration::from_millis(5));
    watcher.poll();
    let running = watcher.spawn().expect("thread");
    write(&file, "22", 2);
    let batch = running
        .recv_timeout(Duration::from_secs(10))
        .expect("a batch within the timeout");
    assert_eq!(kinds(&batch), vec![("a.txt".into(), ChangeKind::Modified)]);
    drop(running);
}

#[test]
fn a_slow_consumer_gets_merged_batches_without_losing_changes() {
    let dir = Scratch::new("slow");
    write(&dir.path("anchor.txt"), "a", 1);
    let mut watcher = Poller::new([dir.0.clone()], Duration::from_millis(5));
    watcher.poll();
    let running = watcher.spawn().expect("thread");

    // Three files appear one after another while nobody reads.
    write(&dir.path("one.txt"), "1", 2);
    std::thread::sleep(Duration::from_millis(80));
    write(&dir.path("two.txt"), "2", 2);
    std::thread::sleep(Duration::from_millis(80));
    write(&dir.path("three.txt"), "3", 2);
    std::thread::sleep(Duration::from_millis(80));

    let mut names: Vec<String> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while names.len() < 3 && Instant::now() < deadline {
        if let Ok(batch) = running.recv_timeout(Duration::from_millis(200)) {
            for (name, kind) in kinds(&batch) {
                assert_eq!(kind, ChangeKind::Created);
                names.push(name);
            }
        }
    }
    names.sort();
    assert_eq!(names, vec!["one.txt", "three.txt", "two.txt"]);
}

/// Measures one pass over a tree of 1,000 files. Run with `--nocapture` to see the numbers.
#[test]
fn a_thousand_file_tree_is_polled_quickly() {
    let dir = Scratch::new("thousand");
    for i in 0..1_000 {
        write(&dir.path(&format!("d{:02}/f{i:04}.txt", i % 25)), "x", 1);
    }
    let mut watcher = poller(&dir);
    let start = Instant::now();
    watcher.poll();
    let baseline = start.elapsed();
    assert_eq!(watcher.tracked_files(), 1_000);

    let mut passes = Vec::new();
    for _ in 0..20 {
        let start = Instant::now();
        assert!(watcher.poll().is_empty());
        passes.push(start.elapsed());
    }
    passes.sort();
    let median = passes[passes.len() / 2];
    let worst = passes[passes.len() - 1];
    eprintln!("1000 files: first pass {baseline:?}, median pass {median:?}, worst pass {worst:?}");
    // Generous: the point is "far below the 250 ms interval", not a benchmark.
    assert!(
        median < Duration::from_millis(250),
        "median pass took {median:?}"
    );
}
