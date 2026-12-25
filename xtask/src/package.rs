//! `package` and `package-smoke`: the release package of the sandbox and the test that it works
//! from nothing but its own files (ADR-022). Nothing here publishes anything.
//!
//! A package is a directory:
//!
//! | Path | What |
//! |---|---|
//! | `sandbox[.exe]` | the release build (feature `packaged`): command line and windowed client |
//! | `content/base/` | the default content layer, with its translations |
//! | `content/ui/`, `content/l10n/` | the client's built-in panels and texts |
//! | `LICENSE` | the licence of the project |
//! | `LICENSE-DejaVu.txt` | the licence of the fonts built into the binary |
//! | `map/ATTRIBUTION.md` | where the map built into the binary comes from |
//!
//! The map and the fonts are compiled into the binary, so their files are not copied.
//!
//! A package is not ready to be given to anyone: the licence texts of the third-party crates
//! linked into the binary are not in it.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};

use serde_json::Value;

/// The only package there is so far.
const GAME: &str = "sandbox";

/// Directories of the workspace copied into the package, and where to.
const DIRECTORIES: &[(&str, &str)] = &[
    ("games/sandbox/content/base", "content/base"),
    ("games/sandbox/content/ui", "content/ui"),
    ("games/sandbox/content/l10n", "content/l10n"),
];

/// Files of the workspace copied into the package, and where to.
const FILES: &[(&str, &str)] = &[
    ("LICENSE", "LICENSE"),
    (
        "games/sandbox/assets/fonts/LICENSE-DejaVu.txt",
        "LICENSE-DejaVu.txt",
    ),
    ("games/sandbox/map/ATTRIBUTION.md", "map/ATTRIBUTION.md"),
];

/// The least a package holds beside the binary. `package-smoke` also expects every file the
/// checkout has in [`DIRECTORIES`], so a new file needs no entry here; this floor is what it
/// still knows without a checkout.
const REQUIRED: &[&str] = &[
    "LICENSE",
    "LICENSE-DejaVu.txt",
    "map/ATTRIBUTION.md",
    "content/base/countries.jsonc",
    "content/base/events.jsonc",
    "content/base/modifiers.jsonc",
    "content/base/recurring.jsonc",
    "content/base/l10n/en/content.ftl",
    "content/base/l10n/tr/content.ftl",
    "content/ui/bindings.jsonc",
    "content/ui/screens.jsonc",
    "content/ui/theme.jsonc",
    "content/l10n/en/ui.ftl",
    "content/l10n/tr/ui.ftl",
];

/// Exit codes of the command line of the sandbox that the smoke test expects.
const EXIT_FAILURE: i32 = 1;
const EXIT_NO_ADAPTER: i32 = 3;
const EXIT_CONTENT: i32 = 4;

/// Frames of the offscreen run of the client.
const SMOKE_FRAMES: &str = "240";

fn binary_name() -> String {
    format!("{GAME}{}", std::env::consts::EXE_SUFFIX)
}

pub(crate) fn workspace_root() -> PathBuf {
    let xtask = Path::new(env!("CARGO_MANIFEST_DIR"));
    xtask.parent().unwrap_or(xtask).to_path_buf()
}

pub(crate) fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

pub(crate) fn text_error(context: impl std::fmt::Display) -> impl FnOnce(std::io::Error) -> String {
    move |error| format!("{context}: {error}")
}

// --- package ----------------------------------------------------------------------

/// What `package` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct PackageArgs {
    out: PathBuf,
}

fn parse_package_args(mut args: impl Iterator<Item = String>) -> Result<PackageArgs, String> {
    let mut package = None;
    let mut out = None;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("`{arg}` needs a value"));
        match arg.as_str() {
            "-p" | "--package" => package = Some(value()?),
            "--out" => out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    match package.as_deref() {
        Some(GAME) => {}
        Some(other) => return Err(format!("only `{GAME}` can be packaged, not `{other}`")),
        None => return Err("missing `-p <package>`".to_owned()),
    }
    Ok(PackageArgs {
        out: out.ok_or("missing `--out <directory>`")?,
    })
}

pub fn package(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match parse_package_args(args) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("package: {message}");
            return ExitCode::from(2);
        }
    };
    match assemble(&args.out) {
        Ok((count, bytes)) => {
            println!(
                "package: {count} file(s), {bytes} byte(s) in {}",
                args.out.display()
            );
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("package: {message}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn target_directory() -> Result<PathBuf, String> {
    let output = Command::new(cargo())
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .current_dir(workspace_root())
        .output()
        .map_err(text_error("cannot run `cargo metadata`"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("invalid metadata JSON: {error}"))?;
    metadata
        .get("target_directory")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "metadata has no `target_directory`".to_owned())
}

/// The compiler flags of a package build: those of the environment, then flags that keep the
/// paths of the build machine (panic locations of the dependencies) out of the binary.
/// Encoded as `CARGO_ENCODED_RUSTFLAGS` expects, so that a path may hold spaces.
fn encoded_rustflags(
    encoded: Option<String>,
    plain: Option<String>,
    remaps: &[(PathBuf, &str)],
    msvc: bool,
) -> String {
    let mut flags: Vec<String> = match (encoded, plain) {
        (Some(encoded), _) => encoded.split('\u{1f}').map(str::to_owned).collect(),
        (None, Some(plain)) => plain.split_whitespace().map(str::to_owned).collect(),
        (None, None) => Vec::new(),
    };
    flags.retain(|flag| !flag.is_empty());
    for (from, to) in remaps {
        flags.push(format!("--remap-path-prefix={}={to}", from.display()));
    }
    if msvc {
        // The linker writes the full path of the debug database into the executable.
        flags.push("-Clink-arg=/PDBALTPATH:%_PDB%".to_owned());
    }
    flags.join("\u{1f}")
}

fn home_directory() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && home.parent().is_some())
}

fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| home_directory().map(|home| home.join(".cargo")))
}

/// Builds the release binary and returns its path.
fn build() -> Result<PathBuf, String> {
    let root = workspace_root();
    // A target directory of its own: the flags differ from those of every other build.
    let targets = target_directory()?;
    let target = targets.join("package");
    // Later mappings win, so the most specific directory comes last. The new prefixes are none
    // that a build machine uses (a container has its `CARGO_HOME` at `/cargo`), so that a
    // mapping never maps a directory onto itself.
    let mut remaps = Vec::new();
    if let Some(home) = home_directory() {
        remaps.push((home, "/build-home"));
    }
    if let Some(cargo_home) = cargo_home() {
        remaps.push((cargo_home, "/build-deps"));
    }
    remaps.push((root.clone(), "/build-source"));
    // It may lie outside the checkout, and generated sources lie below it.
    remaps.push((targets, "/build-target"));
    let flags = encoded_rustflags(
        std::env::var("CARGO_ENCODED_RUSTFLAGS").ok(),
        std::env::var("RUSTFLAGS").ok(),
        &remaps,
        cfg!(target_env = "msvc"),
    );
    let status = Command::new(cargo())
        .args(["build", "--release", "--locked", "-p", GAME])
        // Without it the game reads its files from the checkout it was built in.
        .args(["--features", "packaged"])
        .current_dir(&root)
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_ENCODED_RUSTFLAGS", flags)
        .env("CARGO_PROFILE_RELEASE_STRIP", "symbols")
        .status()
        .map_err(text_error("cannot run `cargo build`"))?;
    if !status.success() {
        return Err("the release build failed".to_owned());
    }
    Ok(target.join("release").join(binary_name()))
}

/// The files below `directory`, relative to it, in order. Hidden files (editor and system
/// litter such as `.DS_Store`) are left out; a symbolic link is an error, as what it points at
/// is not part of the tree.
fn files_below(directory: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let here = directory.join(&relative);
        for entry in fs::read_dir(&here).map_err(text_error(here.display()))? {
            let entry = entry.map_err(text_error(here.display()))?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = relative.join(&name);
            let kind = entry.file_type().map_err(text_error(path.display()))?;
            if kind.is_symlink() {
                return Err(format!(
                    "{} is a symbolic link",
                    directory.join(&path).display()
                ));
            }
            if kind.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

fn copy_file(from: &Path, to: &Path) -> Result<u64, String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(text_error(parent.display()))?;
    }
    fs::copy(from, to).map_err(text_error(from.display()))
}

/// Fills `out`, which must be missing or empty, and returns the number of files and bytes.
fn assemble(out: &Path) -> Result<(usize, u64), String> {
    if out.exists()
        && fs::read_dir(out)
            .map_err(text_error(out.display()))?
            .next()
            .is_some()
    {
        return Err(format!(
            "{} is not empty; a package is written into a new directory",
            out.display()
        ));
    }
    let binary = build()?;
    let root = workspace_root();
    let mut count = 1;
    let mut bytes = copy_file(&binary, &out.join(binary_name()))?;
    for (from, to) in DIRECTORIES {
        let source = root.join(from);
        for file in files_below(&source)? {
            bytes += copy_file(&source.join(&file), &out.join(to).join(&file))?;
            count += 1;
        }
    }
    for (from, to) in FILES {
        bytes += copy_file(&root.join(from), &out.join(to))?;
        count += 1;
    }
    Ok((count, bytes))
}

// --- package-smoke ----------------------------------------------------------------

/// What `package-smoke` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct SmokeArgs {
    package: PathBuf,
    require_gpu: bool,
}

fn parse_smoke_args(args: impl Iterator<Item = String>) -> Result<SmokeArgs, String> {
    let mut package = None;
    let mut require_gpu = false;
    for arg in args {
        match arg.as_str() {
            "--require-gpu" => require_gpu = true,
            other if other.starts_with('-') => {
                return Err(format!("unexpected argument `{other}`"));
            }
            other if package.is_none() => package = Some(PathBuf::from(other)),
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    Ok(SmokeArgs {
        package: package.ok_or("missing the package directory")?,
        require_gpu,
    })
}

pub fn package_smoke(args: impl Iterator<Item = String>) -> ExitCode {
    let args = match parse_smoke_args(args) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("package-smoke: {message}");
            return ExitCode::from(2);
        }
    };
    let require_gpu =
        args.require_gpu || std::env::var_os("PARVA_REQUIRE_GPU").is_some_and(|value| value == "1");
    let scratch = std::env::temp_dir().join(format!("parva-package-smoke-{}", std::process::id()));
    if let Err(message) = claim_scratch(&scratch) {
        eprintln!("package-smoke: {message}");
        return ExitCode::FAILURE;
    }
    let outcome = smoke(&args.package, &scratch, require_gpu);
    // Best effort: a left over scratch directory does not change the verdict.
    let _ = fs::remove_dir_all(&scratch);
    match outcome {
        Ok(report) => {
            for (name, result) in &report {
                match result {
                    Ok(detail) => println!("package-smoke: [ok] {name}: {detail}"),
                    Err(why) => println!("package-smoke: [FAIL] {name}: {why}"),
                }
            }
            let failed = report.iter().filter(|(_, result)| result.is_err()).count();
            if failed == 0 {
                println!("package-smoke: ok ({} check(s))", report.len());
                ExitCode::SUCCESS
            } else {
                eprintln!("package-smoke: {failed} check(s) failed");
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            eprintln!("package-smoke: {message}");
            ExitCode::FAILURE
        }
    }
}

type Report = Vec<(&'static str, Result<String, String>)>;

/// Creates the scratch directory. One that is there already is not used: it is somebody else's,
/// or the leftover of a run that was cut short, and its files would mix into the copy.
fn claim_scratch(scratch: &Path) -> Result<(), String> {
    fs::create_dir(scratch).map_err(text_error(scratch.display()))
}

/// The strings that would tie a package to the machine that built it: the workspace, the build
/// directory, the downloaded dependencies and the home directory. Each is written with the separators of this
/// system and with `/`.
fn build_machine_markers(
    root: &Path,
    target: Option<&Path>,
    cargo_home: Option<&Path>,
    home: Option<&Path>,
) -> BTreeSet<String> {
    let mut paths = vec![
        root.join("games"),
        root.join("crates"),
        root.join("target"),
        root.join("xtask"),
    ];
    if let Some(target) = target {
        paths.push(target.join(""));
    }
    if let Some(cargo_home) = cargo_home {
        // Below `registry/src` and `git/checkouts` lie the sources of the dependencies. The
        // bare `registry` would not do: the standard library as shipped names its own
        // dependencies `/cargo/registry/<hash>/`, and a container may have that `CARGO_HOME`.
        paths.push(cargo_home.join("registry").join("src"));
        paths.push(cargo_home.join("git").join("checkouts"));
    }
    if let Some(home) = home {
        // With its separator, so that `/home/u` is not found in `/home/user-guide`.
        paths.push(home.join(""));
    }
    paths
        .iter()
        .flat_map(|path| {
            let native = path.display().to_string();
            [native.replace('\\', "/"), native]
        })
        .collect()
}

/// The markers found in `bytes`.
fn markers_in<'a>(bytes: &[u8], markers: &'a BTreeSet<String>) -> Vec<&'a str> {
    let text = String::from_utf8_lossy(bytes);
    markers
        .iter()
        .filter(|marker| text.contains(marker.as_str()))
        .map(String::as_str)
        .collect()
}

/// The files `package` copies from the checkout at `root`, as paths in a package. `None` when
/// there is no checkout (the one `xtask` was built in is gone).
fn source_files(root: &Path) -> Result<Option<BTreeSet<String>>, String> {
    if !root.join("Cargo.toml").is_file() {
        return Ok(None);
    }
    let mut sources: BTreeSet<String> = FILES.iter().map(|(_, to)| (*to).to_owned()).collect();
    for (from, to) in DIRECTORIES {
        for file in files_below(&root.join(from))? {
            sources.insert(format!(
                "{to}/{}",
                file.display().to_string().replace('\\', "/")
            ));
        }
    }
    Ok(Some(sources))
}

/// A package holds the binary, [`REQUIRED`] and what the checkout (`sources`) has, and nothing
/// else. Without a checkout any file below [`DIRECTORIES`] is taken to belong there.
fn check_layout(
    package: &Path,
    files: &[PathBuf],
    sources: Option<&BTreeSet<String>>,
) -> Result<String, String> {
    let present: BTreeSet<String> = files
        .iter()
        .map(|file| file.display().to_string().replace('\\', "/"))
        .collect();
    let binary = binary_name();
    let wanted: BTreeSet<&str> = REQUIRED
        .iter()
        .copied()
        .chain([binary.as_str()])
        .chain(sources.into_iter().flatten().map(String::as_str))
        .collect();
    let missing: Vec<&str> = wanted
        .iter()
        .copied()
        .filter(|file| !present.contains(*file))
        .collect();
    if !missing.is_empty() {
        return Err(format!("missing {missing:?}"));
    }
    // Anything else was put there by someone: a package holds only what `package` writes.
    let expected = |file: &str| {
        wanted.contains(file)
            || sources.is_none()
                && DIRECTORIES
                    .iter()
                    .any(|(_, to)| file.strip_prefix(to).is_some_and(|r| r.starts_with('/')))
    };
    let hidden = |file: &str| file.split('/').any(|part| part.starts_with('.'));
    let mut unexpected = Vec::new();
    let mut pending = vec![package.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(text_error(directory.display()))? {
            let path = entry.map_err(text_error(directory.display()))?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path.strip_prefix(package).unwrap_or(&path);
            let name = relative.display().to_string().replace('\\', "/");
            if hidden(&name) || !expected(&name) {
                unexpected.push(name);
            }
        }
    }
    if !unexpected.is_empty() {
        unexpected.sort();
        return Err(format!("unexpected {unexpected:?}"));
    }
    let against = if sources.is_some() {
        "those of the checkout"
    } else {
        "no checkout: only the required files are known"
    };
    Ok(format!("{} file(s), {against}", present.len()))
}

fn check_paths(
    package: &Path,
    files: &[PathBuf],
    markers: &BTreeSet<String>,
) -> Result<String, String> {
    let mut leaks = Vec::new();
    for file in files {
        let path = package.join(file);
        let bytes = fs::read(&path).map_err(text_error(path.display()))?;
        for marker in markers_in(&bytes, markers) {
            leaks.push(format!("{} holds `{marker}`", file.display()));
        }
    }
    if leaks.is_empty() {
        Ok(format!(
            "no path of the build machine in {} file(s)",
            files.len()
        ))
    } else {
        Err(leaks.join("; "))
    }
}

/// A copy of the package, and a home directory, that a run of the binary cannot confuse with
/// the workspace.
struct Sandboxed {
    directory: PathBuf,
    home: PathBuf,
}

impl Sandboxed {
    fn new(package: &Path, files: &[PathBuf], scratch: &Path) -> Result<Sandboxed, String> {
        let directory = scratch.join("package");
        let home = scratch.join("home");
        fs::create_dir_all(&home).map_err(text_error(home.display()))?;
        for file in files {
            copy_file(&package.join(file), &directory.join(file))?;
        }
        Ok(Sandboxed { directory, home })
    }

    /// Runs with the program started through a link in a directory that holds nothing else.
    #[cfg(unix)]
    fn through_link<T>(
        &self,
        scratch: &Path,
        run: impl FnOnce(&Sandboxed) -> Result<T, String>,
    ) -> Result<T, String> {
        let directory = scratch.join("linked");
        fs::create_dir_all(&directory).map_err(text_error(directory.display()))?;
        let link = directory.join(binary_name());
        std::os::unix::fs::symlink(self.directory.join(binary_name()), &link)
            .map_err(text_error(link.display()))?;
        run(&Sandboxed {
            directory,
            home: self.home.clone(),
        })
    }

    /// Runs the binary of the copy from inside it, with an environment that says nothing about
    /// this machine beyond what a program needs to start.
    fn run(&self, args: &[&str], backend: Option<&str>) -> Result<Output, String> {
        const KEPT: [&str; 9] = [
            "PATH",
            "SystemRoot",
            "SystemDrive",
            "windir",
            "TEMP",
            "TMP",
            "TMPDIR",
            "VK_ICD_FILENAMES",
            "VK_DRIVER_FILES",
        ];
        let binary = self.directory.join(binary_name());
        let mut command = Command::new(&binary);
        command
            .args(args)
            .current_dir(&self.directory)
            .env_clear()
            .envs(KEPT.iter().filter_map(|name| {
                std::env::var_os(name).map(|value| (OsString::from(name), value))
            }));
        for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            command.env(name, &self.home);
        }
        if let Some(backend) = backend {
            command.env("WGPU_BACKEND", backend);
        }
        command.output().map_err(text_error(binary.display()))
    }

    /// Runs and compares the exit code.
    fn expect(&self, args: &[&str], backend: Option<&str>, code: i32) -> Result<String, String> {
        let output = self.run(args, backend)?;
        let told = || {
            excerpt(
                &String::from_utf8_lossy(&output.stdout),
                &String::from_utf8_lossy(&output.stderr),
            )
        };
        match output.status.code() {
            Some(actual) if actual == code => Ok(format!("exit {code}")),
            actual => Err(format!("exit {actual:?}, expected {code}: {}", told())),
        }
    }

    /// Runs with `directory` of the copy moved aside, then puts it back.
    fn without<T>(
        &self,
        directory: &str,
        run: impl FnOnce(&Sandboxed) -> Result<T, String>,
    ) -> Result<T, String> {
        let path = self.directory.join(directory);
        let aside = self.directory.with_file_name("aside");
        fs::rename(&path, &aside).map_err(text_error(path.display()))?;
        let outcome = run(self);
        fs::rename(&aside, &path).map_err(text_error(path.display()))?;
        outcome
    }

    /// Runs with `file` of the copy replaced by something that is not JSON, then puts it back.
    fn with_broken<T>(
        &self,
        file: &str,
        run: impl FnOnce(&Sandboxed) -> Result<T, String>,
    ) -> Result<T, String> {
        let path = self.directory.join(file);
        let original = fs::read(&path).map_err(text_error(path.display()))?;
        fs::write(&path, b"{ broken").map_err(text_error(path.display()))?;
        let outcome = run(self);
        fs::write(&path, original).map_err(text_error(path.display()))?;
        outcome
    }
}

/// What a failed run is reported with: the checks of the client's own smoke run that failed, or
/// the end of what it printed, then the end of its log. The client logs to stderr, so the two
/// are cut apart: a long log would push the result out of one common tail.
fn excerpt(stdout: &str, stderr: &str) -> String {
    let tail = |text: &str, count: usize| {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(count)..].join(" | ")
    };
    let failed: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("[FAIL]"))
        .collect();
    let printed = if failed.is_empty() {
        tail(stdout, 8)
    } else {
        failed.join(" | ")
    };
    match tail(stderr, 8) {
        log if log.is_empty() => printed,
        log => format!("{printed} | stderr: {log}"),
    }
}

/// Runs a check that only says something when `first` held: a run that fails anyway would
/// seem to notice a broken file.
fn when_it_works(
    first: &Result<String, String>,
    check: impl FnOnce() -> Result<String, String>,
) -> Result<String, String> {
    match first {
        Ok(_) => check(),
        Err(_) => Err("not checked: the run fails with the file intact".to_owned()),
    }
}

fn smoke(package: &Path, scratch: &Path, require_gpu: bool) -> Result<Report, String> {
    let files = files_below(package)?;
    let root = workspace_root();
    let sources = source_files(&root)?;
    // Without the checkout there is no workspace to ask where it builds.
    let target = match sources {
        Some(_) => Some(target_directory()?),
        None => std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .filter(|target| target.is_absolute()),
    };
    let markers = build_machine_markers(
        &root,
        target.as_deref(),
        cargo_home().as_deref(),
        home_directory().as_deref(),
    );
    let mut report: Report = vec![
        ("layout", check_layout(package, &files, sources.as_ref())),
        (
            "no build machine paths",
            check_paths(package, &files, &markers),
        ),
    ];
    let copy = Sandboxed::new(package, &files, scratch)?;
    let validate = ["validate", "--format", "json"];
    let valid = copy.expect(&validate, None, 0);
    // A binary that reads content from anywhere else does not notice the broken file.
    let content_is_own = when_it_works(&valid, || {
        copy.with_broken("content/base/countries.jsonc", |copy| {
            copy.expect(&validate, None, EXIT_CONTENT)
        })
    });
    report.push(("content is valid", valid));
    report.push(("content is read from the package", content_is_own));
    #[cfg(unix)]
    report.push((
        "started through a link",
        copy.through_link(scratch, |copy| copy.expect(&validate, None, 0)),
    ));
    report.push((
        "headless run",
        copy.expect(
            &[
                "run",
                "--headless",
                "--years",
                "1",
                "--seed",
                "1",
                "--format",
                "json",
            ],
            None,
            0,
        ),
    ));
    let client = ["--smoke-offscreen", "--frames", SMOKE_FRAMES];
    // With a graphics API the client is not built with there is no adapter on any machine, and
    // the run ends once the content, the map and the translations were loaded and the directory
    // of the panels was opened. The panels themselves are compiled by the run that draws.
    let loads = copy.expect(&client, Some("gl"), EXIT_NO_ADAPTER);
    let panels_are_own = when_it_works(&loads, || {
        copy.without("content/ui", |copy| {
            copy.expect(&client, Some("gl"), EXIT_FAILURE)
        })
    });
    report.push(("client loads", loads));
    report.push(("panels are read from the package", panels_are_own));
    // The other systems' runners have no software rasteriser that the references are made on;
    // their GPUs are not what this test is about.
    if require_gpu || cfg!(target_os = "linux") {
        let drawn = match copy.expect(&client, None, 0) {
            Ok(detail) => Ok(detail),
            Err(why) if !require_gpu && why.starts_with("exit Some(3)") => {
                Ok("skipped: no GPU adapter".to_owned())
            }
            Err(why) => Err(why),
        };
        report.push(("client draws offscreen", drawn));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> impl Iterator<Item = String> {
        args.iter()
            .map(|arg| (*arg).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// A fresh directory for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("parva-xtask-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the scratch directory");
        dir
    }

    fn write(root: &Path, file: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("directories");
        fs::write(path, "x").expect("a file");
    }

    #[test]
    fn package_arguments() {
        assert_eq!(
            parse_package_args(strings(&["-p", "sandbox", "--out", "dist"])),
            Ok(PackageArgs {
                out: PathBuf::from("dist")
            })
        );
        for bad in [
            &["--out", "dist"][..],
            &["-p", "sandbox"],
            &["-p", "parva_cli", "--out", "dist"],
            &["-p", "sandbox", "--out"],
            &["-p", "sandbox", "--out", "dist", "--publish"],
        ] {
            assert!(parse_package_args(strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn smoke_arguments() {
        assert_eq!(
            parse_smoke_args(strings(&["dist", "--require-gpu"])),
            Ok(SmokeArgs {
                package: PathBuf::from("dist"),
                require_gpu: true
            })
        );
        for bad in [&[][..], &["a", "b"], &["--fast", "a"]] {
            assert!(parse_smoke_args(strings(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_flags_keep_those_of_the_environment() {
        let remaps = [(PathBuf::from("/a b"), "/source")];
        assert_eq!(
            encoded_rustflags(None, Some("-D warnings".to_owned()), &remaps, false),
            "-D\u{1f}warnings\u{1f}--remap-path-prefix=/a b=/source"
        );
        let flags = encoded_rustflags(
            Some("--cfg\u{1f}x".to_owned()),
            Some("-D warnings".to_owned()),
            &[],
            true,
        );
        assert_eq!(flags, "--cfg\u{1f}x\u{1f}-Clink-arg=/PDBALTPATH:%_PDB%");
    }

    #[test]
    fn a_failed_run_shows_what_failed_however_long_the_log_is() {
        let stdout = "[ok] a\n  [FAIL] the map is drawn\n[ok] b\nresult: FAIL\n";
        let stderr = "WARN noise\n".repeat(50);
        let told = excerpt(stdout, &stderr);
        assert!(
            told.starts_with("  [FAIL] the map is drawn | stderr: WARN noise"),
            "{told}"
        );
        assert_eq!(excerpt("one\ntwo\n", ""), "one | two");
    }

    #[test]
    fn hidden_files_are_not_packaged() {
        let dir = scratch("hidden");
        for file in ["a.jsonc", "sub/b.ftl", ".DS_Store", "sub/.swp", ".git/c"] {
            write(&dir, file);
        }
        let files = files_below(&dir).expect("the files");
        assert_eq!(
            files,
            [PathBuf::from("a.jsonc"), Path::new("sub").join("b.ftl")]
        );
        fs::remove_dir_all(dir).expect("removed");
    }

    #[test]
    fn a_path_of_the_build_machine_is_found() {
        let markers = build_machine_markers(
            Path::new("/build/engine"),
            Some(Path::new("/elsewhere/target")),
            Some(Path::new("/build/cargo")),
            Some(Path::new("/home/u")),
        );
        let found = |text: &str| !markers_in(text.as_bytes(), &markers).is_empty();
        assert!(found("\0/build/engine/games/sandbox\0"));
        assert!(found(
            "at /elsewhere/target/package/release/build/x/out/y.rs"
        ));
        assert!(found("at /build/cargo/registry/src/x.rs"));
        assert!(found("/home/u/secret"));
        assert!(!found("/home/user-guide /build/engineering /source/crates"));
        assert!(!found(
            "/build/cargo/registry/25cdd57fae9f0462/gimli-0.34.0/src/lib.rs"
        ));
    }

    #[test]
    fn the_layout_names_what_is_missing_and_what_does_not_belong() {
        let dir = scratch("layout");
        let binary = binary_name();
        for file in REQUIRED.iter().copied().chain([binary.as_str()]) {
            write(&dir, file);
        }
        let check = |dir: &Path| check_layout(dir, &files_below(dir).expect("the files"), None);
        assert!(check(&dir).is_ok(), "{:?}", check(&dir));

        write(&dir, "content/base/.env");
        write(&dir, "notes.txt");
        let error = check(&dir).expect_err("unexpected files");
        assert!(
            error.contains("content/base/.env") && error.contains("notes.txt"),
            "{error}"
        );

        fs::remove_file(dir.join("LICENSE")).expect("removed");
        let error = check(&dir).expect_err("a missing file");
        assert!(
            error.contains("missing") && error.contains("LICENSE"),
            "{error}"
        );
        fs::remove_dir_all(dir).expect("removed");
    }

    #[test]
    fn a_file_of_the_checkout_that_the_package_lacks_is_missed() {
        let dir = scratch("sources");
        let binary = binary_name();
        for file in REQUIRED.iter().copied().chain([binary.as_str()]) {
            write(&dir, file);
        }
        let mut sources: BTreeSet<String> =
            REQUIRED.iter().map(|file| (*file).to_owned()).collect();
        sources.insert("content/base/more.jsonc".to_owned());
        let check =
            |dir: &Path| check_layout(dir, &files_below(dir).expect("the files"), Some(&sources));

        let error = check(&dir).expect_err("a file of the checkout is missing");
        assert!(error.contains("content/base/more.jsonc"), "{error}");

        write(&dir, "content/base/more.jsonc");
        assert!(check(&dir).is_ok(), "{:?}", check(&dir));

        write(&dir, "content/base/stray.jsonc");
        let error = check(&dir).expect_err("a file the checkout does not have");
        assert!(error.contains("content/base/stray.jsonc"), "{error}");
        fs::remove_dir_all(dir).expect("removed");
    }

    #[test]
    fn a_scratch_directory_that_is_there_is_not_used() {
        let dir = scratch("claim");
        assert!(claim_scratch(&dir).is_err());
        assert!(claim_scratch(&dir.join("new")).is_ok());
        fs::remove_dir_all(dir).expect("removed");
    }

    #[test]
    fn everything_listed_for_the_package_is_in_the_workspace() {
        let root = workspace_root();
        for (from, _) in DIRECTORIES {
            assert!(root.join(from).is_dir(), "{from}");
        }
        for (from, _) in FILES {
            assert!(root.join(from).is_file(), "{from}");
        }
        let sources = source_files(&root).expect("the files").expect("a checkout");
        for file in REQUIRED {
            assert!(sources.contains(*file), "{file}");
        }
    }
}
