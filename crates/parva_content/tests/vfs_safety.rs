//! The VFS is the trust boundary: content cannot name files outside its layer
//! root, cannot use links, and cannot exceed the ceilings.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use common::*;
use parva_content::vfs::{FsError, VPath};
use parva_content::{DiskSource, FileSource, Limits, MemorySource, Vfs, VfsError};

/// A scratch directory removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "parva_content_{tag}_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.0.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const EMPTY_FILE: &str = "{ \"definitions\": [] }";

#[test]
fn parent_and_absolute_paths_are_rejected_before_any_access() {
    let mut source = MemorySource::new();
    source.insert_file("ok.jsonc", EMPTY_FILE).unwrap();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();

    for bad in [
        "../secret.txt",
        "a/../../secret.txt",
        "..",
        "/etc/passwd",
        "\\windows\\system32",
        "C:\\windows\\win.ini",
        "C:/windows/win.ini",
        "./ok.jsonc",
        "a//b",
        "ok.jsonc/",
    ] {
        assert!(VPath::parse(bad).is_err(), "{bad:?}");
        assert!(
            matches!(vfs.read(0, bad), Err(VfsError::Path(_))),
            "{bad:?}"
        );
    }
    assert!(vfs.read(0, "ok.jsonc").is_ok());
    assert!(matches!(
        vfs.read(0, "missing.jsonc"),
        Err(VfsError::Fs(FsError::NotFound(_)))
    ));
    assert!(matches!(
        vfs.read(3, "ok.jsonc"),
        Err(VfsError::NoSuchLayer(3))
    ));
}

#[test]
fn path_ceilings() {
    assert!(VPath::parse(&"a/".repeat(200)).is_err());
    assert!(VPath::parse(&"a".repeat(129)).is_err());
    assert!(VPath::root().join("..").is_err());
    assert!(VPath::root().join("a/b").is_err());
    assert_eq!(
        VPath::root()
            .join("a")
            .unwrap()
            .join("b.jsonc")
            .unwrap()
            .as_str(),
        "a/b.jsonc"
    );
}

#[test]
fn memory_layers_reject_links() {
    let mut source = MemorySource::new();
    source.insert_file("real/ok.jsonc", EMPTY_FILE).unwrap();
    source.insert_symlink("link.jsonc").unwrap();
    source.insert_symlink("dir_link").unwrap();
    assert!(matches!(
        source.read_file(&VPath::parse("link.jsonc").unwrap(), 1000),
        Err(FsError::Symlink(_))
    ));
    assert!(matches!(
        source.list_dir(&VPath::parse("dir_link").unwrap(), 100),
        Err(FsError::Symlink(_))
    ));
    assert!(matches!(
        source.read_file(&VPath::parse("dir_link/x.jsonc").unwrap(), 1000),
        Err(FsError::Symlink(_))
    ));

    // A scan reports the link as an error instead of skipping it quietly.
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert!(
        codes(&errors).iter().all(|code| *code == "content.symlink"),
        "{errors:?}"
    );
    assert_eq!(errors.len(), 2);
    assert!(errors[0].message.contains("base/"));
}

#[cfg(unix)]
#[test]
fn disk_layers_reject_symbolic_links_and_never_follow_them() {
    use std::os::unix::fs::symlink;

    let outside = TempDir::new("outside");
    outside.write("secret.txt", "do not read");
    let layer = TempDir::new("layer");
    layer.write("real/ok.jsonc", EMPTY_FILE);
    symlink(
        layer.path().join("real/ok.jsonc"),
        layer.path().join("link_file.jsonc"),
    )
    .unwrap();
    symlink(layer.path().join("real"), layer.path().join("link_dir")).unwrap();
    symlink(
        outside.path().join("secret.txt"),
        layer.path().join("escape.jsonc"),
    )
    .unwrap();
    symlink(outside.path(), layer.path().join("escape_dir")).unwrap();

    let source = DiskSource::new(layer.path()).unwrap();
    let entry = |name: &str| VPath::parse(name).unwrap();

    // Directly named links, links to files outside the root, and paths that pass
    // through a linked directory are all refused.
    for path in [
        "link_file.jsonc",
        "escape.jsonc",
        "link_dir/ok.jsonc",
        "escape_dir/secret.txt",
    ] {
        assert!(
            matches!(
                source.read_file(&entry(path), 1 << 20),
                Err(FsError::Symlink(_))
            ),
            "{path}"
        );
    }
    assert!(matches!(
        source.list_dir(&entry("link_dir"), 100),
        Err(FsError::Symlink(_))
    ));
    assert!(matches!(
        source.list_dir(&entry("escape_dir"), 100),
        Err(FsError::Symlink(_))
    ));

    // The real file is readable, and listings report links as links.
    assert!(source.read_file(&entry("real/ok.jsonc"), 1 << 20).is_ok());
    let kinds: Vec<_> = source
        .list_dir(&VPath::root(), 100)
        .unwrap()
        .into_iter()
        .map(|entry| (entry.name, entry.kind))
        .collect();
    assert!(kinds.contains(&(
        "escape.jsonc".to_string(),
        parva_content::vfs::EntryKind::Symlink
    )));
    assert!(kinds.contains(&("real".to_string(), parva_content::vfs::EntryKind::Dir)));

    // A build over the layer fails, naming every link, and reads nothing through them.
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(errors.len(), 4);
    assert!(codes(&errors).iter().all(|code| *code == "content.symlink"));
}

#[test]
fn disk_layer_basics() {
    let layer = TempDir::new("basics");
    layer.write("a.jsonc", EMPTY_FILE);
    layer.write("notes.txt", "ignored");
    layer.write("sub/b.json", EMPTY_FILE);

    assert!(matches!(
        DiskSource::new(layer.path().join("nope")),
        Err(FsError::NotFound(_))
    ));
    assert!(matches!(
        DiskSource::new(layer.path().join("a.jsonc")),
        Err(FsError::NotADirectory(_))
    ));

    let mut vfs = Vfs::new();
    vfs.add_layer("base", DiskSource::new(layer.path()).unwrap())
        .unwrap();
    assert_eq!(vfs.read(0, "sub/b.json").unwrap(), EMPTY_FILE.as_bytes());
    // Non-content files are not loaded, and the layer builds.
    assert!(build(&vfs).is_ok());
}

#[test]
fn files_over_the_size_ceiling_are_rejected() {
    let limits = Limits {
        max_file_bytes: 64,
        ..Limits::default()
    };
    let layer = TempDir::new("size");
    layer.write("fits.jsonc", EMPTY_FILE);
    layer.write(
        "big.jsonc",
        &format!("{{ \"definitions\": [] }} // {}", "x".repeat(100)),
    );

    let mut vfs = Vfs::with_limits(limits.clone());
    vfs.add_layer("base", DiskSource::new(layer.path()).unwrap())
        .unwrap();
    assert!(vfs.read(0, "fits.jsonc").is_ok());
    assert!(matches!(
        vfs.read(0, "big.jsonc"),
        Err(VfsError::Fs(FsError::TooLarge { limit: 64, .. }))
    ));
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("big.jsonc"));

    // The same holds for in-memory layers.
    let mut source = MemorySource::new();
    source.insert_file("big.jsonc", vec![b' '; 65]).unwrap();
    let mut vfs = Vfs::with_limits(limits);
    vfs.add_layer("base", source).unwrap();
    assert_eq!(codes(&failure(build(&vfs))), ["content.limit"]);
}

#[test]
fn file_count_directory_depth_and_total_size_are_bounded() {
    let mut source = MemorySource::new();
    for index in 0..5 {
        source
            .insert_file(&format!("f{index}.jsonc"), EMPTY_FILE)
            .unwrap();
    }
    let mut vfs = Vfs::with_limits(Limits {
        max_files_per_layer: 3,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("more than 3 content files"));

    let mut source = MemorySource::new();
    source.insert_file("a/b/c/d.jsonc", EMPTY_FILE).unwrap();
    let mut vfs = Vfs::with_limits(Limits {
        max_dir_depth: 2,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("nest more than 2"));

    let mut source = MemorySource::new();
    source.insert_file("a.jsonc", EMPTY_FILE).unwrap();
    source.insert_file("b.jsonc", EMPTY_FILE).unwrap();
    let mut vfs = Vfs::with_limits(Limits {
        max_total_bytes: 30,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    assert_eq!(codes(&failure(build(&vfs))), ["content.limit"]);
}

#[test]
fn layer_names_and_counts_are_validated() {
    let mut vfs = Vfs::with_limits(Limits {
        max_layers: 2,
        ..Limits::default()
    });
    for bad in ["", "../x", "a/b", ".hidden", "with space", &"a".repeat(65)] {
        assert!(
            matches!(
                vfs.add_layer(bad, MemorySource::new()),
                Err(VfsError::BadLayerName(_))
            ),
            "{bad:?}"
        );
    }
    vfs.add_layer("base", MemorySource::new()).unwrap();
    assert!(matches!(
        vfs.add_layer("base", MemorySource::new()),
        Err(VfsError::DuplicateLayer(_))
    ));
    vfs.add_layer("mod_a", MemorySource::new()).unwrap();
    assert!(matches!(
        vfs.add_layer("mod_b", MemorySource::new()),
        Err(VfsError::TooManyLayers(2))
    ));
    assert_eq!(vfs.layer_names(), ["base", "mod_a"]);
}

#[test]
fn json_nesting_and_definition_count_are_bounded() {
    // 100 levels exceed the default ceiling of 64; 200_000 must not overflow the stack.
    for depth in [100usize, 200_000] {
        let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        let mut source = MemorySource::new();
        source.insert_file("deep.jsonc", text.into_bytes()).unwrap();
        let mut vfs = Vfs::new();
        vfs.add_layer("base", source).unwrap();
        let errors = failure(build(&vfs));
        assert_eq!(errors.len(), 1, "depth {depth}");
        assert!(["content.limit", "content.syntax"].contains(&errors[0].code.as_str()));
    }

    let definitions: Vec<String> = (0..4)
        .map(|index| format!(r#"    {{ "kind": "country", "id": "c{index}", "data": {{ "name": "C", "start_treasury": 1 }} }}"#))
        .collect();
    let refs: Vec<&str> = definitions.iter().map(String::as_str).collect();
    let mut source = MemorySource::new();
    source
        .insert_file("many.jsonc", file(&refs).into_bytes())
        .unwrap();
    let mut vfs = Vfs::with_limits(Limits {
        max_definitions: 3,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    assert_eq!(codes(&failure(build(&vfs))), ["content.limit"]);
}

#[test]
fn directory_entries_of_any_kind_are_bounded() {
    // Non-content files count: millions of `.txt` files must not be listed whole.
    let mut source = MemorySource::new();
    for index in 0..10 {
        source.insert_file(&format!("n{index}.txt"), "x").unwrap();
    }
    assert!(matches!(
        source.list_dir(&VPath::root(), 9),
        Err(FsError::TooManyEntries { limit: 9, .. })
    ));
    assert_eq!(source.list_dir(&VPath::root(), 10).unwrap().len(), 10);

    let mut vfs = Vfs::with_limits(Limits {
        max_entries_per_layer: 5,
        ..Limits::default()
    });
    vfs.add_layer("base", source).unwrap();
    let errors = failure(build(&vfs));
    assert_eq!(codes(&errors), ["content.limit"]);
    assert!(errors[0].message.contains("more than 5 directory entries"));

    // A wide tree of empty directories hits the same layer-wide ceiling.
    let mut tree = MemorySource::new();
    for index in 0..6 {
        tree.insert_file(&format!("d{index}/x.txt"), "x").unwrap();
    }
    let mut vfs = Vfs::with_limits(Limits {
        max_entries_per_layer: 8,
        ..Limits::default()
    });
    vfs.add_layer("base", tree).unwrap();
    assert_eq!(codes(&failure(build(&vfs))), ["content.limit"]);
}

#[test]
fn a_disk_directory_over_the_entry_ceiling_is_refused_while_listing() {
    let layer = TempDir::new("entries");
    for index in 0..12 {
        layer.write(&format!("f{index}.txt"), "x");
    }
    let source = DiskSource::new(layer.path()).unwrap();
    assert!(matches!(
        source.list_dir(&VPath::root(), 11),
        Err(FsError::TooManyEntries { limit: 11, .. })
    ));
    assert_eq!(source.list_dir(&VPath::root(), 12).unwrap().len(), 12);
}
