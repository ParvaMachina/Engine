//! Configuration, user directories, run mode and build identity.

mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parva_content::Limits;
use parva_content::jsonc;
use parva_host::{
    BuildId, ConfigError, DirsError, EngineConfig, FieldKind, Host, HostConfig, HostError,
    LogLevel, MAX_CONFIG_BYTES, Mode, Platform, ShuffleMode, UserDirs, is_valid_game_id,
    list_autosaves,
};

use common::*;

fn dirs_in(dir: &TestDir) -> UserDirs {
    UserDirs::resolve("sandbox", Some(dir.path())).unwrap()
}

fn write_config(dirs: &UserDirs, text: &str) {
    std::fs::create_dir_all(&dirs.config).unwrap();
    std::fs::write(dirs.config_file(), text).unwrap();
}

fn unknown_key(error: &ConfigError) -> (&str, Option<&str>) {
    match error {
        ConfigError::UnknownKey {
            key, suggestion, ..
        } => (key.as_str(), suggestion.as_deref()),
        other => panic!("expected an unknown key, got {other:?}"),
    }
}

// --- layers ------------------------------------------------------------------

#[test]
fn the_defaults_are_the_hosts_own() {
    let config = EngineConfig::default();
    let host = config.host_config();
    let defaults = HostConfig::default();
    assert_eq!(host, defaults);
    assert_eq!(config.mode, Mode::for_build());
    assert_eq!(config.timeline_config(), Default::default());
    assert!(config.check_mode().is_ok());
}

#[test]
fn a_file_overrides_the_defaults_and_a_flag_overrides_the_file() {
    let dir = TestDir::new("layers");
    let dirs = dirs_in(&dir);
    write_config(
        &dirs,
        r#"{
            // comments and trailing commas are fine
            "mode": "dev",
            "host": { "speed": 30, "max_ticks_per_frame": 8, },
            "autosave": { "keep": 7 },
            "log": { "level": "debug" },
        }"#,
    );
    let config = EngineConfig::load(&dirs, &[]).unwrap();
    assert_eq!(config.host.speed, 30);
    assert_eq!(config.host.max_ticks_per_frame, 8);
    assert_eq!(config.autosave.keep, 7);
    assert_eq!(config.log.level, LogLevel::Debug);
    // What the file does not say stays at the default.
    assert_eq!(
        config.host.frame_budget_ms,
        EngineConfig::default().host.frame_budget_ms
    );

    let config = EngineConfig::load(&dirs, &[("host.speed", "60"), ("log.level", "warn")]).unwrap();
    assert_eq!(config.host.speed, 60, "the flag wins over the file");
    assert_eq!(config.log.level, LogLevel::Warn);
    assert_eq!(
        config.host.max_ticks_per_frame, 8,
        "the file still wins over the default"
    );
}

#[test]
fn a_missing_file_is_not_an_error() {
    let dir = TestDir::new("missing");
    let config = EngineConfig::load(&dirs_in(&dir), &[]).unwrap();
    assert_eq!(config, EngineConfig::default());
}

#[test]
fn the_effective_configuration_reads_back_the_same() {
    let mut config = EngineConfig {
        mode: Mode::Dev,
        ..EngineConfig::default()
    };
    config.host.speed = 12;
    config.autosave.interval_ticks = 99;
    config.timeline.enabled = true;
    config.log.level = LogLevel::Trace;
    config.dev.shuffle = ShuffleMode::Entities;
    config.dev.shuffle_seed = u64::MAX;
    config.dev.causality = 500;
    let mut read = EngineConfig::default();
    read.apply_jsonc(&config.to_json(), "effective.json")
        .unwrap();
    assert_eq!(read, config);
}

#[test]
fn a_failed_layer_changes_nothing() {
    let mut config = EngineConfig::default();
    let before = config.clone();
    // The first key is fine, the second is not: neither is applied.
    let error = config
        .apply_jsonc(
            r#"{ "host": { "speed": 5, "frame_interval_ms": 0 } }"#,
            "c.jsonc",
        )
        .unwrap_err();
    assert_eq!(error.code(), "config.invalid_value");
    assert_eq!(config, before);
}

// --- unknown keys ------------------------------------------------------------

#[test]
fn an_unknown_key_is_an_error_with_a_suggestion_and_a_place() {
    let mut config = EngineConfig::default();
    let error = config
        .apply_jsonc("{\n  \"host\": {\n    \"spede\": 5\n  }\n}", "config.jsonc")
        .unwrap_err();
    assert_eq!(error.code(), "config.unknown_key");
    assert_eq!(unknown_key(&error), ("host.spede", Some("host.speed")));
    assert_eq!(
        error.to_string(),
        "config.jsonc:3:5: unknown key `host.spede`; did you mean `host.speed`?"
    );

    let error = config.apply_jsonc(r#"{ "hots": {} }"#, "c").unwrap_err();
    assert_eq!(unknown_key(&error), ("hots", Some("host")));

    let error = config
        .apply_jsonc(r#"{ "nothing_like_it": 1 }"#, "c")
        .unwrap_err();
    assert_eq!(unknown_key(&error), ("nothing_like_it", None));
}

#[test]
fn an_unknown_flag_key_is_the_same_error() {
    let mut config = EngineConfig::default();
    let error = config.set("autosave.kepp", "3").unwrap_err();
    assert_eq!(error.code(), "config.unknown_key");
    assert_eq!(
        unknown_key(&error),
        ("autosave.kepp", Some("autosave.keep"))
    );
    // A section is not a setting.
    assert_eq!(
        config.set("host", "1").unwrap_err().code(),
        "config.unknown_key"
    );
}

// --- invalid values ----------------------------------------------------------

#[test]
fn values_of_the_wrong_type_or_range_are_invalid() {
    let cases = [
        r#"{ "host": { "speed": "fast" } }"#,
        r#"{ "host": { "speed": -1 } }"#,
        r#"{ "host": { "speed": 1.5 } }"#,
        r#"{ "host": { "speed": 99999999 } }"#,
        r#"{ "host": { "speed": null } }"#,
        r#"{ "host": { "time_systems": 1 } }"#,
        r#"{ "host": 5 }"#,
        r#"{ "host": [] }"#,
        r#"{ "log": { "level": "loud" } }"#,
        r#"{ "log": { "level": 3 } }"#,
        r#"{ "mode": "fast" }"#,
        r#"{ "autosave": { "keep": 0 } }"#,
        r#"{ "log": { "max_file_kib": 0 } }"#,
        r#"{ "dev": { "causality": 99999999999 } }"#,
    ];
    for text in cases {
        let mut config = EngineConfig::default();
        let error = config.apply_jsonc(text, "c.jsonc").unwrap_err();
        assert_eq!(error.code(), "config.invalid_value", "{text}: {error}");
        assert!(
            error.to_string().starts_with("c.jsonc:1:"),
            "{text}: {error}"
        );
    }
}

#[test]
fn flag_values_are_parsed_strictly() {
    let mut config = EngineConfig::default();
    for (key, value) in [
        ("host.speed", ""),
        ("host.speed", "+5"),
        ("host.speed", "-5"),
        ("host.speed", "0x10"),
        ("host.speed", "1e3"),
        ("host.speed", " 5"),
        ("host.speed", "99999999999999999999999"),
        ("host.time_systems", "yes"),
        ("host.time_systems", "1"),
        ("log.level", "LOUD"),
        ("mode", ""),
    ] {
        let error = config.set(key, value).unwrap_err();
        assert_eq!(error.code(), "config.invalid_value", "{key}={value}");
    }
    config.set("host.speed", "7").unwrap();
    config.set("host.time_systems", "false").unwrap();
    config.set("log.level", "error").unwrap();
    assert_eq!(config.host.speed, 7);
    assert!(!config.host.time_systems);
    assert_eq!(config.log.level, LogLevel::Error);
}

#[test]
fn text_that_is_not_a_configuration_is_invalid() {
    for text in [
        "",
        "{",
        r#"{ "host": { "speed": 1, "speed": 2 } }"#,
        "[]",
        "5",
        r#"{ "mode": 'dev' }"#,
    ] {
        let mut config = EngineConfig::default();
        let error = config.apply_jsonc(text, "c.jsonc").unwrap_err();
        assert_eq!(error.code(), "config.invalid_value", "{text:?}: {error}");
    }
}

// --- the file is untrusted ------------------------------------------------------

#[test]
fn a_file_over_the_ceiling_is_refused_unread() {
    let dir = TestDir::new("big");
    let path = dir.path().join("config.jsonc");
    let padding = " ".repeat(usize::try_from(MAX_CONFIG_BYTES).unwrap());
    std::fs::write(&path, format!("{{{padding}}}")).unwrap();
    let mut config = EngineConfig::default();
    let error = config.apply_file(&path).unwrap_err();
    assert!(matches!(error, ConfigError::TooLarge { .. }), "{error:?}");
    assert_eq!(error.code(), "config.invalid_value");

    // At the ceiling it is read.
    let room = usize::try_from(MAX_CONFIG_BYTES).unwrap() - 2;
    std::fs::write(&path, format!("{{{}}}", " ".repeat(room))).unwrap();
    assert!(config.apply_file(&path).unwrap());
}

#[test]
fn a_directory_or_invalid_utf8_in_place_of_the_file_is_an_error() {
    let dir = TestDir::new("notfile");
    let mut config = EngineConfig::default();

    let as_directory = dir.path().join("config.jsonc");
    std::fs::create_dir(&as_directory).unwrap();
    let error = config.apply_file(&as_directory).unwrap_err();
    assert_eq!(error.code(), "config.io_failed", "{error}");

    let bad = dir.path().join("bad.jsonc");
    std::fs::write(&bad, [b'{', 0xff, 0xfe, b'}']).unwrap();
    let error = config.apply_file(&bad).unwrap_err();
    assert_eq!(error.code(), "config.invalid_value", "{error}");
}

#[test]
fn the_configuration_has_no_paths_to_point_somewhere_else() {
    // A file cannot name a directory: the places come from the user directories only.
    for field in EngineConfig::fields() {
        let name = field.path;
        assert!(
            !["dir", "path", "directory", "file_name"]
                .iter()
                .any(|word| name
                    .rsplit('.')
                    .next()
                    .is_some_and(|last| last.contains(word))),
            "{name} looks like a path"
        );
    }
    let mut config = EngineConfig::default();
    for text in [
        r#"{ "autosave": { "directory": "/etc" } }"#,
        r#"{ "log": { "path": "../../x" } }"#,
    ] {
        let error = config.apply_jsonc(text, "c").unwrap_err();
        assert_eq!(error.code(), "config.unknown_key", "{text}");
    }
}

// --- the schema --------------------------------------------------------------

#[test]
fn the_schema_describes_every_setting_and_refuses_the_rest() {
    let schema = EngineConfig::schema_json();
    let root = jsonc::parse(&schema, 0, &Limits::default()).expect("the schema is valid JSON");
    assert_eq!(
        root.get("additionalProperties")
            .map(|n| n.to_json().to_string())
            .as_deref(),
        Some("false")
    );
    for field in EngineConfig::fields() {
        let mut node = &root;
        for part in field.path.split('.') {
            let properties = node.get("properties").expect("properties");
            assert_eq!(
                node.get("additionalProperties")
                    .map(|n| n.to_json().to_string())
                    .as_deref(),
                Some("false"),
                "{}",
                field.path
            );
            node = properties
                .get(part)
                .unwrap_or_else(|| panic!("{} is not in the schema", field.path));
        }
        let kind = node.get("type").and_then(|n| n.as_str()).unwrap();
        match field.kind {
            FieldKind::Bool => assert_eq!(kind, "boolean"),
            FieldKind::Uint { min, max } => {
                assert_eq!(kind, "integer");
                assert_eq!(
                    node.get("minimum").unwrap().to_json().to_string(),
                    min.to_string()
                );
                assert_eq!(
                    node.get("maximum").unwrap().to_json().to_string(),
                    max.to_string()
                );
            }
            FieldKind::Choice(names) => {
                assert_eq!(kind, "string");
                assert_eq!(
                    node.get("enum").unwrap().items().unwrap().len(),
                    names.len()
                );
            }
        }
        assert_eq!(
            node.get("default").unwrap().to_json().to_string(),
            field.default
        );
        assert_eq!(
            node.get("x-dev-only").is_some(),
            field.dev_only,
            "{}",
            field.path
        );
    }
}

#[test]
fn every_default_is_inside_its_own_range() {
    let mut config = EngineConfig::default();
    for field in EngineConfig::fields() {
        // The default, written as a flag, is accepted.
        let value = field.default.trim_matches('"').to_owned();
        config
            .set(field.path, &value)
            .unwrap_or_else(|error| panic!("{}: {error}", field.path));
    }
    assert_eq!(config, EngineConfig::default());
}

// --- the mode ----------------------------------------------------------------

#[test]
fn a_development_tool_in_release_mode_is_refused() {
    let dir = TestDir::new("mode");
    let dirs = dirs_in(&dir);
    for (key, value) in [
        ("timeline.enabled", "true"),
        ("dev.attribution", "true"),
        ("dev.causality", "100"),
        ("dev.cache_verification_every", "10"),
        ("dev.shuffle", "systems"),
        ("dev.hot_reload", "true"),
    ] {
        let error = EngineConfig::load(&dirs, &[("mode", "release"), (key, value)]).unwrap_err();
        assert_eq!(error.code(), "mode.dev_only", "{key}");
        assert!(error.to_string().contains(key), "{error}");
        // The same setting is fine in development mode, whichever order the layers come in.
        EngineConfig::load(&dirs, &[(key, value), ("mode", "dev")]).unwrap();
    }
    // The tunables of a tool that stays off are harmless.
    EngineConfig::load(&dirs, &[("mode", "release"), ("timeline.interval", "5")]).unwrap();
}

#[test]
fn the_mode_in_the_file_is_checked_against_the_tools_in_the_file() {
    let dir = TestDir::new("modefile");
    let dirs = dirs_in(&dir);
    write_config(
        &dirs,
        r#"{ "mode": "release", "dev": { "hot_reload": true } }"#,
    );
    let error = EngineConfig::load(&dirs, &[]).unwrap_err();
    assert_eq!(error.code(), "mode.dev_only");
    // A flag can lift the mode.
    assert!(EngineConfig::load(&dirs, &[("mode", "dev")]).is_ok());
}

#[test]
fn the_mode_defaults_to_the_build_and_names_roundtrip() {
    assert_eq!(Mode::default().is_dev(), cfg!(debug_assertions));
    for mode in [Mode::Dev, Mode::Release] {
        assert_eq!(Mode::parse(mode.as_str()), Some(mode));
    }
    assert_eq!(Mode::parse("Dev"), None);
    assert!(Mode::Dev.require_dev("x").is_ok());
    assert_eq!(
        Mode::Release
            .require_dev("--inject-fault")
            .unwrap_err()
            .code(),
        "mode.dev_only"
    );
}

#[test]
fn a_release_host_refuses_the_timeline() {
    let mut host = Host::new(sim(1), HostConfig::default()).unwrap();
    assert_eq!(
        host.mode(),
        Mode::for_build(),
        "a bare host has the mode of its build"
    );
    host.enable_timeline(Default::default()).unwrap();
    host.set_mode(Mode::Release);
    assert!(matches!(
        host.enable_timeline(Default::default()),
        Err(HostError::DevOnly(_))
    ));
    assert!(host.require_dev("--inject-fault").is_err());
}

// --- applying it to a host ------------------------------------------------------

fn run(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
        host.wait_for_saves();
    }
}

#[test]
fn no_configuration_changes_the_world_hash() {
    let dir = TestDir::new("hash");
    let dirs = dirs_in(&dir);
    let build = BuildId::current("0.0.1");
    let reference = reference_hash(41, 120);

    let mut busy = EngineConfig {
        mode: Mode::Dev,
        ..EngineConfig::default()
    };
    busy.host.time_systems = false;
    busy.host.max_ticks_per_frame = 3;
    busy.autosave.interval_ticks = 10;
    busy.timeline.enabled = true;
    busy.timeline.interval = 7;
    busy.dev.attribution = true;
    busy.dev.causality = 1000;
    busy.dev.cache_verification_every = 5;
    busy.dev.shuffle = ShuffleMode::Systems;
    busy.dev.shuffle_seed = 9;

    let mut quiet = EngineConfig {
        mode: Mode::Release,
        ..EngineConfig::default()
    };
    quiet.autosave.enabled = false;
    quiet.recovery.enabled = false;

    for (name, config) in [
        ("busy", busy),
        ("quiet", quiet),
        ("default", EngineConfig::default()),
    ] {
        let mut host = Host::new(sim(41), config.host_config()).unwrap();
        host.set_save_context(save_context());
        host.configure(&config, &dirs, &build).unwrap();
        run(&mut host, 120);
        assert_eq!(host.sim().world().hash(), reference, "{name}");
    }
}

#[test]
fn configure_switches_on_what_the_configuration_asks_for() {
    let dir = TestDir::new("configure");
    let dirs = dirs_in(&dir);
    let build = BuildId::current("0.0.1");
    let mut config = EngineConfig {
        mode: Mode::Dev,
        ..EngineConfig::default()
    };
    config.autosave.interval_ticks = 5;
    config.autosave.keep = 2;
    config.timeline.enabled = true;
    config.dev.attribution = true;
    config.dev.causality = 64;
    config.dev.cache_verification_every = 3;

    let mut host = Host::new(sim(5), config.host_config()).unwrap();
    host.set_save_context(save_context());
    host.configure(&config, &dirs, &build).unwrap();
    assert!(host.timeline().is_some());
    assert!(host.sim().attribution_enabled());
    assert!(host.sim().causality().is_some());
    assert_eq!(host.sim().cache_verification(), 3);

    for _ in 0..20 {
        run(&mut host, 1);
    }
    // The autosaves went where the user directories say, and only `keep` of them stay.
    let saved = list_autosaves(&dirs.autosave_dir());
    assert_eq!(saved.len(), 2, "{saved:?}");

    // Applying a quieter configuration switches the tools of the simulation off again.
    let mut quiet = config.clone();
    quiet.dev.attribution = false;
    quiet.dev.causality = 0;
    quiet.dev.cache_verification_every = 0;
    quiet.timeline.enabled = false;
    host.configure(&quiet, &dirs, &build).unwrap();
    assert!(!host.sim().attribution_enabled());
    assert!(host.sim().causality().is_none());
    assert_eq!(host.sim().cache_verification(), 0);
}

#[test]
fn configure_refuses_a_missing_context_and_a_release_tool() {
    let dir = TestDir::new("configure-errors");
    let dirs = dirs_in(&dir);
    let build = BuildId::current("0.0.1");

    // Autosave and recovery are on by default and need a save context.
    let mut host = Host::new(sim(1), HostConfig::default()).unwrap();
    assert!(matches!(
        host.configure(&EngineConfig::default(), &dirs, &build),
        Err(HostError::InvalidConfig(_))
    ));
    assert!(
        !dirs.autosave_dir().exists(),
        "a refused configuration makes nothing"
    );

    let mut release = EngineConfig {
        mode: Mode::Release,
        ..EngineConfig::default()
    };
    release.timeline.enabled = true;
    host.set_save_context(save_context());
    assert!(matches!(
        host.configure(&release, &dirs, &build),
        Err(HostError::DevOnly(_))
    ));
    assert!(host.timeline().is_none());
    assert_eq!(
        host.mode(),
        Mode::Dev,
        "a refused configuration does not change the mode"
    );
}

#[test]
fn the_crash_bundle_names_the_build() {
    let dir = TestDir::new("bundle");
    let dirs = dirs_in(&dir);
    let build = BuildId::current("2.3.4");
    let config = EngineConfig::default();
    let recovery = config.recovery_config(&dirs, &build);
    assert_eq!(recovery.directory, dirs.crash_dir());
    assert_eq!(recovery.build_id, build.to_string());
    assert!(recovery.build_id.contains("game 2.3.4"));
    assert!(recovery.build_id.contains(env!("CARGO_PKG_VERSION")));
    assert_eq!(config.autosave_config(&dirs).directory, dirs.autosave_dir());
}

// --- the build identity -----------------------------------------------------------

#[test]
fn the_build_identity_says_what_is_running() {
    let build = BuildId::current("1.2.3");
    assert_eq!(build.engine, env!("CARGO_PKG_VERSION"));
    assert_eq!(build.game, "1.2.3");
    assert_eq!(build.debug, cfg!(debug_assertions));
    assert_eq!(build.save_format, parva_save::FORMAT_VERSION);
    assert!(!build.target.is_empty());
    let line = build.to_string();
    assert!(line.starts_with("engine "), "{line}");
    assert!(line.contains("save v"), "{line}");
    assert!(!line.contains('\n'));
}

// --- the user directories -----------------------------------------------------------

/// `/a/b` as an absolute path on this platform (Windows wants a drive).
fn native(path: &str) -> String {
    if cfg!(windows) && path.starts_with('/') {
        format!("C:{path}")
    } else {
        path.to_owned()
    }
}

fn p(path: &str) -> PathBuf {
    PathBuf::from(native(path))
}

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), native(value)))
        .collect();
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| OsString::from(value))
    }
}

fn resolve(platform: Platform, pairs: &[(&str, &str)]) -> Result<UserDirs, DirsError> {
    UserDirs::resolve_with("sandbox", None, platform, None, env_of(pairs))
}

#[test]
fn directories_follow_the_platform_conventions() {
    let unix = resolve(Platform::Unix, &[("HOME", "/home/u")]).unwrap();
    assert_eq!(unix.config, p("/home/u/.config/ParvaMachina/sandbox"));
    assert_eq!(unix.data, p("/home/u/.local/share/ParvaMachina/sandbox"));
    assert_eq!(unix.cache, p("/home/u/.cache/ParvaMachina/sandbox"));
    assert_eq!(
        unix.logs,
        p("/home/u/.local/state/ParvaMachina/sandbox/logs")
    );

    let xdg = resolve(
        Platform::Unix,
        &[
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/x/config"),
            ("XDG_DATA_HOME", "/x/data"),
            ("XDG_CACHE_HOME", "/x/cache"),
            ("XDG_STATE_HOME", "/x/state"),
        ],
    )
    .unwrap();
    assert_eq!(xdg.config, p("/x/config/ParvaMachina/sandbox"));
    assert_eq!(xdg.data, p("/x/data/ParvaMachina/sandbox"));
    assert_eq!(xdg.cache, p("/x/cache/ParvaMachina/sandbox"));
    assert_eq!(xdg.logs, p("/x/state/ParvaMachina/sandbox/logs"));

    let mac = resolve(Platform::MacOs, &[("HOME", "/Users/u")]).unwrap();
    assert_eq!(
        mac.config,
        p("/Users/u/Library/Application Support/ParvaMachina/sandbox/config")
    );
    assert_eq!(
        mac.data,
        p("/Users/u/Library/Application Support/ParvaMachina/sandbox/data")
    );
    assert_eq!(mac.cache, p("/Users/u/Library/Caches/ParvaMachina/sandbox"));
    assert_eq!(mac.logs, p("/Users/u/Library/Logs/ParvaMachina/sandbox"));

    let windows = resolve(
        Platform::Windows,
        &[("APPDATA", "/r/Roaming"), ("LOCALAPPDATA", "/r/Local")],
    )
    .unwrap();
    assert_eq!(windows.config, p("/r/Roaming/ParvaMachina/sandbox/config"));
    assert_eq!(windows.data, p("/r/Local/ParvaMachina/sandbox/data"));
    assert_eq!(windows.cache, p("/r/Local/ParvaMachina/sandbox/cache"));
    assert_eq!(windows.logs, p("/r/Local/ParvaMachina/sandbox/logs"));
}

#[test]
fn a_relative_xdg_variable_is_ignored_and_a_missing_home_is_an_error() {
    let dirs = resolve(
        Platform::Unix,
        &[("HOME", "/home/u"), ("XDG_DATA_HOME", "relative/dir")],
    )
    .unwrap();
    assert_eq!(dirs.data, p("/home/u/.local/share/ParvaMachina/sandbox"));

    for (platform, pairs) in [
        (Platform::Unix, vec![]),
        (Platform::Unix, vec![("HOME", "home/u")]),
        (Platform::MacOs, vec![("HOME", "")]),
        (Platform::Windows, vec![("APPDATA", "/r")]),
    ] {
        let error = resolve(platform, &pairs).unwrap_err();
        assert!(
            matches!(error, DirsError::NoHome(_)),
            "{platform:?}: {error}"
        );
        assert_eq!(error.code(), "config.invalid_value");
    }
    // Every directory may have its own variable: all four are found.
    resolve(
        Platform::Unix,
        &[
            ("XDG_CONFIG_HOME", "/c"),
            ("XDG_DATA_HOME", "/d"),
            ("XDG_CACHE_HOME", "/a"),
            ("XDG_STATE_HOME", "/s"),
        ],
    )
    .unwrap();
}

#[test]
fn the_game_id_becomes_a_path_segment_so_it_is_checked() {
    for good in ["sandbox", "a", "my-game_2", "9lives"] {
        assert!(is_valid_game_id(good), "{good}");
    }
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "..",
        ".",
        "a/b",
        "a\\b",
        "../x",
        "Sandbox",
        "-lead",
        "_lead",
        "sp ace",
        "ü",
        "a\0b",
        too_long.as_str(),
    ] {
        assert!(!is_valid_game_id(bad), "{bad:?}");
        let error =
            UserDirs::resolve_with(bad, None, Platform::Unix, None, env_of(&[("HOME", "/h")]))
                .unwrap_err();
        assert!(matches!(error, DirsError::InvalidGameId(_)), "{bad:?}");
    }
    assert!(is_valid_game_id(&"a".repeat(64)));
}

#[test]
fn a_data_dir_puts_everything_under_it_and_cannot_climb() {
    let dirs = UserDirs::resolve_with(
        "sandbox",
        Some(p("/srv/game").as_path()),
        Platform::Unix,
        None,
        env_of(&[]),
    )
    .unwrap();
    assert_eq!(dirs.config, p("/srv/game/config"));
    assert_eq!(dirs.data, p("/srv/game/data"));
    assert_eq!(dirs.cache, p("/srv/game/cache"));
    assert_eq!(dirs.logs, p("/srv/game/logs"));
    assert_eq!(dirs.config_file(), p("/srv/game/config/config.jsonc"));
    assert_eq!(dirs.autosave_dir(), p("/srv/game/data/autosaves"));
    assert_eq!(dirs.crash_dir(), p("/srv/game/data/crashes"));
    assert_eq!(dirs.saves_dir(), p("/srv/game/data/saves"));
    assert_eq!(dirs.content_cache_dir(), p("/srv/game/cache/content"));

    for bad in ["", "..", "../x", "a/../../b", "/srv/../etc"] {
        let error = UserDirs::resolve_with(
            "sandbox",
            Some(Path::new(bad)),
            Platform::Unix,
            None,
            env_of(&[("HOME", "/h")]),
        )
        .unwrap_err();
        assert!(
            matches!(error, DirsError::InvalidDataDir { .. }),
            "{bad:?}: {error}"
        );
    }
    // A name that merely contains dots is a name.
    assert!(
        UserDirs::resolve_with(
            "sandbox",
            Some(p("/srv/a..b").as_path()),
            Platform::Unix,
            None,
            env_of(&[])
        )
        .is_ok()
    );
}

#[test]
fn a_portable_marker_moves_everything_next_to_the_executable() {
    let dir = TestDir::new("portable");
    let exe_dir = dir.path();
    let env = env_of(&[("HOME", "/h")]);

    // No marker: the platform's places.
    let plain =
        UserDirs::resolve_with("sandbox", None, Platform::Unix, Some(exe_dir), &env).unwrap();
    assert!(plain.data.starts_with(p("/h")));

    std::fs::write(exe_dir.join("portable"), b"").unwrap();
    let portable =
        UserDirs::resolve_with("sandbox", None, Platform::Unix, Some(exe_dir), &env).unwrap();
    assert_eq!(portable.data, exe_dir.join("userdata").join("data"));
    assert_eq!(portable.logs, exe_dir.join("userdata").join("logs"));

    // The command line wins over the marker.
    let explicit = UserDirs::resolve_with(
        "sandbox",
        Some(p("/srv/game").as_path()),
        Platform::Unix,
        Some(exe_dir),
        &env,
    )
    .unwrap();
    assert_eq!(explicit.data, p("/srv/game/data"));

    // A directory called `portable` is not the marker.
    std::fs::remove_file(exe_dir.join("portable")).unwrap();
    std::fs::create_dir(exe_dir.join("portable")).unwrap();
    let dir_marker =
        UserDirs::resolve_with("sandbox", None, Platform::Unix, Some(exe_dir), &env).unwrap();
    assert!(dir_marker.data.starts_with(p("/h")));
}

#[test]
fn directories_are_made_only_when_asked() {
    let dir = TestDir::new("create");
    let root = dir.path().join("nested").join("root");
    let dirs = UserDirs::resolve("sandbox", Some(&root)).unwrap();
    assert!(!root.exists());
    dirs.create_all().unwrap();
    for path in [&dirs.config, &dirs.data, &dirs.cache, &dirs.logs] {
        assert!(path.is_dir(), "{}", path.display());
    }
    dirs.create_all().unwrap();

    // Over a file the directory cannot be made.
    let blocked = dir.path().join("file");
    std::fs::write(&blocked, b"x").unwrap();
    let dirs = UserDirs::resolve("sandbox", Some(&blocked)).unwrap();
    let error = dirs.create_all().unwrap_err();
    assert!(matches!(error, DirsError::Create { .. }));
    assert_eq!(error.code(), "config.io_failed");
}
