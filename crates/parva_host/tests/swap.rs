//! Content swaps: applied at a tick boundary, logged, replayed, and refused in release mode.

mod common;

use std::sync::Arc;
use std::time::Duration;

use parva_content::{
    ContentCompiler, ContentDb, Fingerprint, KindRegistry, LiveContent, MemorySource, StaleSwap,
    Vfs, jsonc,
};
use parva_host::{
    AutosaveConfig, CrashBundle, EngineConfig, HeadlessError, HeadlessOptions, Host, HostConfig,
    Mode, PendingSwap, RecoveryConfig, ReplayContentPolicy, ReplaySwapSource, SeekError, Session,
    Stopwatch, SwapError, SwapRequest, Until, list_autosaves, run_headless, write_headless_bundle,
};
use parva_save::replay::{ReplaySwap, verify_replay_with as verify_with};
use parva_save::replay::{SwapReplayError, SwapSource, verify_replay_with};
use parva_save::{
    Expect, Limits, Replay, ReplayError, ReplayStart, SaveOptions, decode_replay, encode_replay,
    load_save_file, read_replay_file, read_save_header,
};
use parva_sim::{
    Access, CommandSource, ContentSwap, DecideCtx, EffectSink, Fx, Issuer, Resource, Schedule, Sim,
    SwapError as SimSwapError, SystemError, SystemSpec,
};

use common::*;

const SEED: u64 = 77;

/// What content is, here: the bonus region 0 earns every day.
#[derive(Debug)]
struct Rates {
    bonus: i64,
}

impl Resource for Rates {
    const NAME: &'static str = "test.rates";

    fn fingerprint(&self) -> [u8; 32] {
        [u8::try_from(self.bonus).unwrap(); 32]
    }
}

struct Stranger;

impl Resource for Stranger {
    const NAME: &'static str = "test.stranger";

    fn fingerprint(&self) -> [u8; 32] {
        [0; 32]
    }
}

fn pay_bonus(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let bonus = ctx.resource::<Rates>()?.bonus;
    out.emit(
        1_000,
        AddWealth {
            region: RegionId::new(0, 0),
            amount: Fx::from_int(bonus),
        },
    );
    Ok(())
}

fn rates_builder(seed: u64, bonus: i64, fault: Fault) -> parva_sim::SimBuilder {
    let mut builder = builder(seed, fault);
    builder
        .resource(Arc::new(Rates { bonus }))
        .unwrap()
        .add_system(SystemSpec::decide(
            "pay_bonus",
            Schedule::daily(),
            Access::new().resource::<Rates>().write::<RegionTable>(),
            pay_bonus,
        ))
        .unwrap();
    builder
}

fn rates_sim_with(bonus: i64, fault: Fault) -> Sim {
    rates_builder(SEED, bonus, fault)
        .build(test_world())
        .unwrap()
}

fn rates_sim(bonus: i64) -> Sim {
    rates_sim_with(bonus, Fault::None)
}

fn fingerprint_of(bonus: i64) -> [u8; 32] {
    Rates { bonus }.fingerprint()
}

fn swap_to(bonus: i64) -> ContentSwap {
    ContentSwap::new(fingerprint_of(bonus)).with_resource(Arc::new(Rates { bonus }))
}

fn bundle_of(bonus: i64) -> Vec<u8> {
    bonus.to_string().into_bytes()
}

/// A request that carries the bundle a replay would embed.
fn request(bonus: i64) -> SwapRequest {
    SwapRequest::new(swap_to(bonus)).with_bundle(bundle_of(bonus))
}

fn host_with(sim: Sim) -> Host {
    let mut host = Host::new(sim, HostConfig::default()).unwrap();
    host.set_save_context(save_context());
    host
}

fn run(host: &mut Host, ticks: u64) {
    host.step(ticks);
    while host.has_work() {
        host.frame(Duration::ZERO);
    }
}

fn bonus_of(host: &Host) -> i64 {
    host.sim().world().resource::<Rates>().unwrap().bonus
}

fn engine_records(sim: &Sim) -> Vec<(u64, u64)> {
    sim.command_log()
        .sourced()
        .filter(|(_, source)| *source == CommandSource::Engine)
        .map(|(record, _)| (record.tick, record.seq))
        .collect()
}

/// Rebuilds a content from its bundle (here, the bonus as text) or from a cache.
struct Source {
    cached: Vec<i64>,
}

impl SwapSource for Source {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
        let bonus = match bundle {
            Some(bytes) => std::str::from_utf8(bytes)
                .map_err(|error| error.to_string())?
                .parse::<i64>()
                .map_err(|error| error.to_string())?,
            None => *self
                .cached
                .iter()
                .find(|bonus| fingerprint_of(**bonus) == *fingerprint)
                .ok_or("not embedded and not cached")?,
        };
        Ok(swap_to(bonus))
    }
}

// --- the swap -----------------------------------------------------------------

#[test]
fn a_run_with_swaps_replays_to_the_same_final_hash() {
    let mut host = host_with(rates_sim(1));
    run(&mut host, 10);
    let report = host.swap_content_with(request(5), || Ok(())).unwrap();
    assert!(report.applied);
    assert_eq!(report.tick, 10);
    assert_eq!(report.fingerprint, fingerprint_of(5));
    run(&mut host, 15);
    host.swap_content_with(request(2), || Ok(())).unwrap();
    run(&mut host, 15);
    host.swap_content_with(request(5), || Ok(())).unwrap();
    run(&mut host, 5);
    let final_hash = host.sim().world().hash();
    assert_eq!(bonus_of(&host), 5);

    // The swaps changed what the run computed: it is not the run without them.
    let mut plain = rates_sim(1);
    plain.run(45).unwrap();
    assert_ne!(plain.world().hash(), final_hash);

    let replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.swaps.len(), 3);
    // One bundle for each content, not for each swap.
    assert_eq!(replay.contents.len(), 2);

    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    assert_eq!(decoded, replay);

    let mut fresh = rates_sim(1);
    let report = verify_replay_with(&mut fresh, &decoded, &mut Source { cached: vec![] }).unwrap();
    assert_eq!(report.ticks_run, 45);
    assert_eq!(report.hashes_checked, 45);
    assert_eq!(fresh.world().hash(), final_hash);
    assert_eq!(fresh.command_log().hash(), host.sim().command_log().hash());
}

#[test]
fn only_the_fingerprint_is_written_when_the_policy_says_so() {
    let mut host = host_with(rates_sim(1));
    host.set_replay_content_policy(ReplayContentPolicy::Fingerprint);
    run(&mut host, 8);
    host.swap_content_with(request(3), || Ok(())).unwrap();
    run(&mut host, 8);
    let replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.swaps.len(), 1);
    assert!(replay.contents.is_empty());

    // Rebuilt from a cache.
    let mut fresh = rates_sim(1);
    verify_replay_with(&mut fresh, &replay, &mut Source { cached: vec![3] }).unwrap();
    assert_eq!(fresh.world().hash(), host.sim().world().hash());
    // Without the cache it cannot be, and says so.
    let error =
        verify_replay_with(&mut rates_sim(1), &replay, &mut Source { cached: vec![] }).unwrap_err();
    assert!(
        matches!(&error, SwapReplayError::Swap { reason, .. } if reason.contains("not cached")),
        "{error}"
    );

    // A policy set after the swap does not recall a bundle that was never kept.
    let mut later = host_with(rates_sim(1));
    later.set_replay_content_policy(ReplayContentPolicy::Fingerprint);
    later.swap_content_with(request(3), || Ok(())).unwrap();
    later.set_replay_content_policy(ReplayContentPolicy::Embed);
    let replay = later.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert!(replay.contents.is_empty());
}

#[test]
fn the_swap_comes_before_the_commands_of_its_tick_and_leaves_queued_ones_alone() {
    let mut host = host_with(rates_sim(1));
    let view = host.view();
    run(&mut host, 3);
    // Accepted, handed to the simulation, waiting for the boundary of tick 3.
    view.submit(
        Issuer(1),
        1,
        Grant {
            region: 2,
            amount: 4,
        },
    )
    .unwrap();
    host.frame(Duration::ZERO);
    assert_eq!(host.sim().pending_commands(), 1);

    host.swap_content_with(request(6), || Ok(())).unwrap();
    assert_eq!(
        host.sim().pending_commands(),
        1,
        "the swap leaves the queue alone"
    );
    run(&mut host, 2);

    let order: Vec<(CommandSource, u64, String)> = host
        .sim()
        .command_log()
        .sourced()
        .map(|(record, source)| (source, record.tick, record.kind.clone()))
        .collect();
    assert_eq!(
        order,
        [
            (CommandSource::Engine, 3, "engine.content_swap".to_owned()),
            (CommandSource::External, 3, "test.grant".to_owned()),
        ]
    );
    assert_eq!(engine_records(host.sim()), [(3, 0)]);
}

#[test]
fn a_run_without_swaps_is_what_it_was() {
    let mut host = host_with(sim(SEED));
    run(&mut host, 40);
    assert_eq!(host.sim().world().hash(), reference_hash(SEED, 40));
    assert!(engine_records(host.sim()).is_empty());
    let replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    let plain = Replay::record(
        host.sim(),
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay, plain);
    assert!(replay.swaps.is_empty() && replay.contents.is_empty());
    let options = SaveOptions::default();
    assert_eq!(
        encode_replay(&replay, &options).unwrap(),
        encode_replay(&plain, &options).unwrap()
    );
}

// --- refusals --------------------------------------------------------------------

/// What a refused swap must not have touched.
fn assert_untouched(host: &Host) {
    assert_eq!(bonus_of(host), 1);
    assert!(engine_records(host.sim()).is_empty());
    assert_eq!(
        host.sim().world().resource_fingerprints(),
        rates_sim(1).world().resource_fingerprints()
    );
}

#[test]
fn a_refused_swap_leaves_the_old_content_and_says_why() {
    let mut host = host_with(rates_sim(1));
    run(&mut host, 4);
    let hash = host.sim().world().hash();
    let committed = std::cell::Cell::new(false);
    let commit = || {
        committed.set(true);
        Ok(())
    };

    // The content adds rows: restart instead.
    let error = host
        .swap_content_with(
            request(5).changing_shape(vec!["country".to_owned()]),
            commit,
        )
        .unwrap_err();
    assert!(
        matches!(&error, SwapError::NeedsRestart { kinds } if kinds == &["country"]),
        "{error}"
    );
    assert_eq!(error.code(), "swap.needs_restart");
    assert!(!committed.get(), "the live content is not touched");
    assert_untouched(&host);

    // The simulation does not run with a resource of this name or type.
    let stranger = SwapRequest::new(ContentSwap::new([9; 32]).with_resource(Arc::new(Stranger)));
    let error = host.swap_content_with(stranger, commit).unwrap_err();
    assert!(
        matches!(
            error,
            SwapError::Rejected(SimSwapError::Unknown("test.stranger"))
        ),
        "{error}"
    );
    assert_eq!(error.code(), "swap.rejected");
    assert!(!committed.get());
    assert_untouched(&host);

    // The content could not be made current (another swap got there first).
    let stale = || {
        Err(SwapError::Stale(StaleSwap {
            prepared_against: Fingerprint::from_bytes([1; 32]),
            current: Fingerprint::from_bytes([2; 32]),
        }))
    };
    let error = host.swap_content_with(request(5), stale).unwrap_err();
    assert_eq!(error.code(), "swap.stale");
    assert_untouched(&host);

    // After all that the host runs on, undisturbed.
    run(&mut host, 4);
    let mut expected = rates_sim(1);
    expected.run(8).unwrap();
    assert_eq!(host.sim().world().hash(), expected.world().hash());
    assert_ne!(hash, host.sim().world().hash());
}

#[test]
fn a_swap_in_release_mode_is_refused() {
    let mut host = host_with(rates_sim(1));
    host.set_mode(Mode::Release);
    let error = host.swap_content_with(request(5), || Ok(())).unwrap_err();
    assert!(matches!(error, SwapError::DevOnly(_)), "{error}");
    assert_eq!(error.code(), "mode.dev_only");
    assert_untouched(&host);

    // The same host takes it once it is in development mode.
    host.set_mode(Mode::Dev);
    host.swap_content_with(request(5), || Ok(())).unwrap();
    assert_eq!(bonus_of(&host), 5);
}

#[test]
fn a_halted_host_takes_no_swap() {
    let mut host = host_with(rates_sim_with(1, Fault::Error));
    run(&mut host, 10);
    assert!(host.is_halted());
    let error = host.swap_content_with(request(5), || Ok(())).unwrap_err();
    assert!(matches!(error, SwapError::Halted), "{error}");
    assert_untouched(&host);
}

#[test]
fn content_that_is_what_runs_already_applies_nothing() {
    let mut host = host_with(rates_sim(1));
    run(&mut host, 3);
    let report = host
        .swap_content_with(SwapRequest::new(swap_to(1)).unchanged(), || {
            panic!("an unchanged swap commits nothing")
        })
        .unwrap();
    assert!(!report.applied);
    assert_untouched(&host);
}

#[test]
fn the_release_mode_flag_of_the_configuration_reaches_the_swap() {
    use parva_host::{BuildId, UserDirs};
    let dir = TestDir::new("swap-config");
    let dirs = UserDirs::resolve("sandbox", Some(dir.path())).unwrap();
    let mut config = EngineConfig {
        mode: Mode::Release,
        ..EngineConfig::default()
    };
    config.autosave.enabled = false;
    config.recovery.enabled = false;
    let mut host = host_with(rates_sim(1));
    host.configure(&config, &dirs, &BuildId::current("0.0.1"))
        .unwrap();
    assert!(matches!(
        host.swap_content_with(request(5), || Ok(())),
        Err(SwapError::DevOnly(_))
    ));

    // The replay policy comes from the configuration as well.
    config.mode = Mode::Dev;
    config.dev.replay_content = ReplayContentPolicy::Fingerprint;
    host.configure(&config, &dirs, &BuildId::current("0.0.1"))
        .unwrap();
    assert_eq!(
        host.replay_content_policy(),
        ReplayContentPolicy::Fingerprint
    );
    config.set("dev.replay_content", "embed").unwrap();
    assert_eq!(config.dev.replay_content, ReplayContentPolicy::Embed);
}

// --- what the host keeps in step -----------------------------------------------------

#[test]
fn files_written_after_a_swap_carry_the_new_content_fingerprint() {
    let dir = TestDir::new("swap-save");
    let mut host = host_with(rates_sim(1));
    run(&mut host, 4);
    host.save_in_background(dir.path().join("before.prvs"))
        .unwrap();
    host.wait_for_saves();
    host.swap_content_with(request(7), || Ok(())).unwrap();
    run(&mut host, 2);
    host.save_in_background(dir.path().join("after.prvs"))
        .unwrap();
    host.wait_for_saves();

    let header = |name: &str| read_save_header(&dir.path().join(name), &Limits::default()).unwrap();
    assert_eq!(header("before.prvs").content_fingerprint, [0x11; 32]);
    assert_eq!(header("after.prvs").content_fingerprint, fingerprint_of(7));
}

#[test]
fn a_swap_restarts_the_timeline_and_earlier_ticks_cannot_be_sought() {
    let mut host = host_with(rates_sim(1));
    host.enable_timeline(parva_host::TimelineConfig {
        interval: 4,
        ..Default::default()
    })
    .unwrap();
    run(&mut host, 12);
    let report = host.swap_content_with(request(3), || Ok(())).unwrap();
    assert!(report.timeline_restarted);
    run(&mut host, 9);

    // Before the swap the keyframes were taken with the old resources: gone.
    assert!(matches!(host.seek(6), Err(SeekError::NoKeyframe { .. })));
    // From the swap on, seeking works and reaches what a direct run reached.
    let direct = {
        let mut sim = rates_sim(1);
        sim.run(12).unwrap();
        sim.apply_content_swap(swap_to(3)).unwrap();
        sim.run_until(15).unwrap();
        sim.world().hash()
    };
    host.seek(15).unwrap();
    assert_eq!(host.sim().world().hash(), direct);
}

#[test]
fn a_swap_publishes_a_snapshot_with_the_new_resources() {
    let mut host = host_with(rates_sim(1));
    let view = host.view();
    run(&mut host, 2);
    let before = view.latest();
    host.swap_content_with(request(4), || Ok(())).unwrap();
    let after = view.latest();
    assert_eq!(before.snapshot.resource::<Rates>().unwrap().bonus, 1);
    assert_eq!(after.snapshot.resource::<Rates>().unwrap().bonus, 4);
}

#[test]
fn a_session_takes_a_swap_and_reports_what_came_of_it() {
    let session = Session::spawn_host(host_with(rates_sim(1))).unwrap();
    session.step(5).unwrap();
    session.swap_content_with(request(6), || Ok(())).unwrap();
    session
        .swap_content_with(
            request(9).changing_shape(vec!["province".to_owned()]),
            || Ok(()),
        )
        .unwrap();

    let view = session.view().clone();
    let mut results = Vec::new();
    let waited = Stopwatch::start();
    while results.len() < 2 && waited.elapsed() < Duration::from_secs(10) {
        results.extend(view.take_swap_results());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(results.len(), 2);
    assert!(results[0].as_ref().unwrap().applied);
    assert_eq!(
        results[1].as_ref().unwrap_err().code(),
        "swap.needs_restart"
    );

    let sim = session.stop().unwrap();
    assert_eq!(sim.world().resource::<Rates>().unwrap().bonus, 6);
    assert_eq!(engine_records(&sim).len(), 1);
}

// --- with a real content compiler -------------------------------------------------

/// What compiled content turns into: the bonus of the `daily` definition, and the
/// fingerprint of the database it came from (what the resource's identity is).
#[derive(Debug)]
struct Tuned {
    bonus: i64,
    content: [u8; 32],
}

impl Resource for Tuned {
    const NAME: &'static str = "test.tuned";

    fn fingerprint(&self) -> [u8; 32] {
        self.content
    }
}

fn pay_tuned(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    let bonus = ctx.resource::<Tuned>()?.bonus;
    out.emit(
        1_000,
        AddWealth {
            region: RegionId::new(0, 0),
            amount: Fx::from_int(bonus),
        },
    );
    Ok(())
}

/// The game's binder: reads the `daily` rate out of the database.
fn bind(db: &ContentDb) -> Result<ContentSwap, String> {
    let bonus = db
        .kind("rates")
        .and_then(|kind| kind.by_id("daily"))
        .and_then(|definition| definition.data().get("bonus"))
        .and_then(|value| value.as_i64())
        .ok_or("the content has no `daily` rate")?;
    let content = *db.fingerprint().as_bytes();
    Ok(ContentSwap::new(content).with_resource(Arc::new(Tuned { bonus, content })))
}

fn tuned_sim(db: &ContentDb) -> Sim {
    let swap = bind(db).unwrap();
    let mut builder = builder(SEED, Fault::None);
    // The simulation starts with what the same binder makes of the first content.
    let content = swap.fingerprint();
    let bonus = db
        .kind("rates")
        .and_then(|kind| kind.by_id("daily"))
        .and_then(|definition| definition.data().get("bonus"))
        .and_then(|value| value.as_i64())
        .unwrap();
    builder
        .resource(Arc::new(Tuned { bonus, content }))
        .unwrap()
        .add_system(SystemSpec::decide(
            "pay_tuned",
            Schedule::daily(),
            Access::new().resource::<Tuned>().write::<RegionTable>(),
            pay_tuned,
        ))
        .unwrap();
    builder.build(test_world()).unwrap()
}

fn compiler() -> ContentCompiler {
    let schema = r#"{
        "type": "object",
        "properties": { "bonus": { "type": "integer" } },
        "required": ["bonus"],
        "additionalProperties": false
    }"#;
    let schema = jsonc::parse(schema, 0, &parva_content::Limits::default())
        .unwrap()
        .to_json();
    let kinds = KindRegistry::new()
        .register_schema("rates", schema)
        .unwrap();
    ContentCompiler::new(kinds, parva_rules::Schema::new(&[]).unwrap()).unwrap()
}

/// A layer of definitions: `("daily", 3)` is a rate of 3 a day.
fn vfs_of(rates: &[(&str, &str)]) -> Vfs {
    let definitions: Vec<String> = rates
        .iter()
        .map(|(id, bonus)| {
            format!(r#"{{ "kind": "rates", "id": "{id}", "data": {{ "bonus": {bonus} }} }}"#)
        })
        .collect();
    let text = format!(r#"{{ "definitions": [{}] }}"#, definitions.join(", "));
    let mut source = MemorySource::new();
    source
        .insert_file("rates.jsonc", text.into_bytes())
        .unwrap();
    let mut vfs = Vfs::new();
    vfs.add_layer("base", source).unwrap();
    vfs
}

fn live_of(compiler: &ContentCompiler, vfs: &Vfs) -> LiveContent {
    LiveContent::new(compiler.build(vfs).unwrap().db, 8)
}

fn prepare(
    live: &LiveContent,
    compiler: &ContentCompiler,
    vfs: &Vfs,
    policy: ReplayContentPolicy,
) -> Result<PendingSwap, SwapError> {
    PendingSwap::prepare(live, compiler, vfs, None, &bind, policy)
}

fn tuned_bonus(host: &Host) -> i64 {
    host.sim().world().resource::<Tuned>().unwrap().bonus
}

#[test]
fn rebuilt_content_swaps_in_at_a_tick_boundary_and_replays_from_the_embedded_bundle() {
    let compiler = compiler();
    let first = vfs_of(&[("daily", "1")]);
    let live = live_of(&compiler, &first);
    let start = live.current();
    let mut host = host_with(tuned_sim(&start));

    run(&mut host, 10);
    let second = vfs_of(&[("daily", "5")]);
    let pending = prepare(&live, &compiler, &second, ReplayContentPolicy::Embed).unwrap();
    assert!(!pending.is_unchanged());
    let report = host.swap_content(&live, pending).unwrap();
    assert!(report.applied);
    assert_eq!(report.tick, 10);
    assert_eq!(report.fingerprint, *live.current().fingerprint().as_bytes());
    assert_eq!(tuned_bonus(&host), 5);

    run(&mut host, 10);
    let third = vfs_of(&[("daily", "2")]);
    host.swap_content(
        &live,
        prepare(&live, &compiler, &third, ReplayContentPolicy::Embed).unwrap(),
    )
    .unwrap();
    run(&mut host, 10);
    assert_eq!(tuned_bonus(&host), 2);
    let final_hash = host.sim().world().hash();

    // The swaps changed what the run computed.
    let mut plain = tuned_sim(&start);
    plain.run(30).unwrap();
    assert_ne!(plain.world().hash(), final_hash);

    let replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.swaps.len(), 2);
    assert_eq!(replay.contents.len(), 2, "each content is embedded once");

    // Through the file format, then rebuilt from the embedded bundles alone:
    // the source has nothing else to look content up in.
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    let mut source =
        ReplaySwapSource::new(&compiler, &bind, parva_content::Limits::default(), |_| None);
    let mut fresh = tuned_sim(&start);
    let report = verify_replay_with(&mut fresh, &decoded, &mut source).unwrap();
    assert_eq!(report.ticks_run, 30);
    assert_eq!(report.hashes_checked, 30);
    assert_eq!(fresh.world().hash(), final_hash);
    assert_eq!(fresh.command_log().hash(), host.sim().command_log().hash());
}

#[test]
fn content_that_does_not_build_is_an_error_and_the_old_content_stays() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let before = live.current();
    let mut host = host_with(tuned_sim(&before));
    run(&mut host, 5);

    // A rate that is not a number: the build fails, the diagnostics say where.
    let broken = vfs_of(&[("daily", r#""lots""#)]);
    let error = prepare(&live, &compiler, &broken, ReplayContentPolicy::Embed).unwrap_err();
    assert!(matches!(error, SwapError::Build(_)), "{error}");
    assert_eq!(error.code(), "swap.build_failed");
    assert!(error.to_string().contains("rates.jsonc"), "{error}");

    // Content that builds but is a different set of rows is refused too.
    let other = vfs_of(&[("other", "1")]);
    let error = prepare(&live, &compiler, &other, ReplayContentPolicy::Embed).unwrap_err();
    assert!(matches!(error, SwapError::NeedsRestart { .. }), "{error}");

    assert!(Arc::ptr_eq(&live.current(), &before));
    assert_eq!(tuned_bonus(&host), 1);
    assert!(engine_records(host.sim()).is_empty());
    // The run is the plain one.
    run(&mut host, 5);
    let mut plain = tuned_sim(&before);
    plain.run(10).unwrap();
    assert_eq!(host.sim().world().hash(), plain.world().hash());
}

#[test]
fn content_that_changes_which_rows_exist_needs_a_restart() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let before = live.current();
    let more = vfs_of(&[("daily", "1"), ("weekly", "7")]);
    let error = prepare(&live, &compiler, &more, ReplayContentPolicy::Embed).unwrap_err();
    assert!(
        matches!(&error, SwapError::NeedsRestart { kinds } if kinds == &["rates"]),
        "{error}"
    );
    assert_eq!(error.code(), "swap.needs_restart");
    assert!(Arc::ptr_eq(&live.current(), &before));

    // A value that changed in place is a swap; a definition that went away is not.
    assert!(
        prepare(
            &live,
            &compiler,
            &vfs_of(&[("daily", "9")]),
            ReplayContentPolicy::Embed
        )
        .is_ok()
    );
}

#[test]
fn a_swap_in_release_mode_leaves_the_live_content_alone() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let before = live.current();
    let mut host = host_with(tuned_sim(&before));
    host.set_mode(Mode::Release);
    let pending = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "4")]),
        ReplayContentPolicy::Embed,
    )
    .unwrap();
    let error = host.swap_content(&live, pending).unwrap_err();
    assert!(matches!(error, SwapError::DevOnly(_)), "{error}");
    assert_eq!(error.code(), "mode.dev_only");
    // Refused before the content was committed.
    assert!(Arc::ptr_eq(&live.current(), &before));
    assert_eq!(tuned_bonus(&host), 1);
    assert!(engine_records(host.sim()).is_empty());
}

#[test]
fn a_candidate_prepared_before_another_swap_is_stale_and_unchanged_content_applies_nothing() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let mut host = host_with(tuned_sim(&live.current()));
    let one = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "2")]),
        ReplayContentPolicy::Embed,
    )
    .unwrap();
    let two = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "3")]),
        ReplayContentPolicy::Embed,
    )
    .unwrap();
    host.swap_content(&live, one).unwrap();
    let error = host.swap_content(&live, two).unwrap_err();
    assert_eq!(error.code(), "swap.stale");
    assert_eq!(tuned_bonus(&host), 2);
    assert_eq!(engine_records(host.sim()).len(), 1);

    // Preparing what is current already: nothing to apply.
    let same = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "2")]),
        ReplayContentPolicy::Embed,
    )
    .unwrap();
    assert!(same.is_unchanged());
    let report = host.swap_content(&live, same).unwrap();
    assert!(!report.applied);
    assert_eq!(engine_records(host.sim()).len(), 1);
}

#[test]
fn a_replay_that_wrote_only_fingerprints_needs_a_content_source_and_says_so() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let start = live.current();
    let mut host = host_with(tuned_sim(&start));
    host.set_replay_content_policy(ReplayContentPolicy::Fingerprint);
    run(&mut host, 6);
    let pending = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "8")]),
        ReplayContentPolicy::Fingerprint,
    )
    .unwrap();
    host.swap_content(&live, pending).unwrap();
    run(&mut host, 6);
    let replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    assert_eq!(replay.swaps.len(), 1);
    assert!(
        replay.contents.is_empty(),
        "only the fingerprint is written"
    );

    // Nothing to find the content in: the replay says what is missing.
    let mut nowhere =
        ReplaySwapSource::new(&compiler, &bind, parva_content::Limits::default(), |_| None);
    let error = verify_replay_with(&mut tuned_sim(&start), &replay, &mut nowhere).unwrap_err();
    match &error {
        SwapReplayError::Swap {
            index: 0,
            tick: 6,
            reason,
        } => {
            assert!(
                reason.contains("not embedded in the replay and not in the local cache"),
                "{reason}"
            );
            assert!(
                reason.contains(&Fingerprint::from_bytes(replay.swaps[0].fingerprint).to_hex()),
                "{reason}"
            );
        }
        other => panic!("{other}"),
    }

    // With the content in a local cache (here the live content's history) it replays.
    let mut cached = ReplaySwapSource::new(
        &compiler,
        &bind,
        parva_content::Limits::default(),
        |fingerprint| live.find(fingerprint),
    );
    let mut fresh = tuned_sim(&start);
    verify_replay_with(&mut fresh, &replay, &mut cached).unwrap();
    assert_eq!(fresh.world().hash(), host.sim().world().hash());
}

#[test]
fn an_embedded_bundle_that_builds_to_another_content_is_refused() {
    let compiler = compiler();
    let live = live_of(&compiler, &vfs_of(&[("daily", "1")]));
    let start = live.current();
    let mut host = host_with(tuned_sim(&start));
    run(&mut host, 4);
    let pending = prepare(
        &live,
        &compiler,
        &vfs_of(&[("daily", "6")]),
        ReplayContentPolicy::Embed,
    )
    .unwrap();
    host.swap_content(&live, pending).unwrap();
    run(&mut host, 4);
    let mut replay = host.record_replay(
        identity(),
        ReplayStart::Scenario {
            id: "test-world".into(),
        },
        0,
        1,
    );
    // Swap the embedded bundle for the bundle of other content.
    let other = parva_content::ContentBundle::from_vfs(&vfs_of(&[("daily", "7")])).unwrap();
    replay.contents[0].bundle = other.encode();
    let mut source =
        ReplaySwapSource::new(&compiler, &bind, parva_content::Limits::default(), |_| None);
    let error = verify_replay_with(&mut tuned_sim(&start), &replay, &mut source).unwrap_err();
    assert!(
        matches!(&error, SwapReplayError::Swap { reason, .. } if reason.contains("not to the recorded")),
        "{error}"
    );
    // And bytes that are no bundle at all.
    replay.contents[0].bundle = vec![1, 2, 3];
    let error = verify_replay_with(&mut tuned_sim(&start), &replay, &mut source).unwrap_err();
    assert!(
        matches!(&error, SwapReplayError::Swap { reason, .. } if reason.contains("not a bundle")),
        "{error}"
    );
}

// --- everything that touches the swap record ----------------------------------------
//
// A swap is part of the command log and of the replay. Each way the host moves the
// simulation after one (rewinding it, forking the timeline, recovering from a
// failure, saving, recording) must keep it, and the replay from there must reach
// the hash the run did.

fn scenario() -> ReplayStart {
    ReplayStart::Scenario {
        id: "test-world".into(),
    }
}

/// The replay of `host`'s run so far, played on a fresh simulation: the hash it ends at.
fn replayed_hash(host: &Host) -> u64 {
    let replay = host.record_replay(identity(), scenario(), 0, 1);
    let mut fresh = rates_sim(1);
    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    let decoded = decode_replay(bytes, &Limits::default()).unwrap();
    verify_with(&mut fresh, &decoded, &mut Source { cached: vec![] }).unwrap();
    fresh.world().hash()
}

#[test]
fn a_seek_after_a_swap_keeps_the_swap_in_the_log_and_the_replay_reaches_the_same_hash() {
    let mut host = host_with(rates_sim(1));
    host.enable_timeline(parva_host::TimelineConfig {
        interval: 4,
        ..Default::default()
    })
    .unwrap();
    run(&mut host, 12);
    host.swap_content_with(request(3), || Ok(())).unwrap();
    run(&mut host, 10);
    assert_eq!(engine_records(host.sim()), [(12, 0)]);

    // Back to a keyframe after the swap, and on from there.
    host.seek(15).unwrap();
    assert_eq!(
        engine_records(host.sim()),
        [(12, 0)],
        "the seek keeps the swap"
    );
    run(&mut host, 7);
    assert_eq!(replayed_hash(&host), host.sim().world().hash());

    // Back to the very boundary of the swap: the state there carries it.
    host.seek(12).unwrap();
    assert_eq!(engine_records(host.sim()), [(12, 0)]);
    assert_eq!(bonus_of(&host), 3);
    run(&mut host, 4);
    assert_eq!(replayed_hash(&host), host.sim().world().hash());

    // A new command at the boundary forks the timeline there; the swap stays.
    let view = host.view();
    host.seek(12).unwrap();
    view.submit(
        Issuer(1),
        1,
        Grant {
            region: 2,
            amount: 4,
        },
    )
    .unwrap();
    run(&mut host, 8);
    host.seek(14).unwrap();
    assert_eq!(
        engine_records(host.sim()),
        [(12, 0)],
        "{:?}",
        host.sim().command_log()
    );
    run(&mut host, 6);
    assert_eq!(replayed_hash(&host), host.sim().world().hash());

    // And the next swap is the second, however many seeks came between.
    host.swap_content_with(request(2), || Ok(())).unwrap();
    assert_eq!(engine_records(host.sim()).len(), 2);
    assert_eq!(engine_records(host.sim())[1].1, 1);
    run(&mut host, 3);
    host.seek(host.sim().tick() - 1).unwrap();
    assert_eq!(engine_records(host.sim()).len(), 2);
    assert_eq!(replayed_hash(&host), host.sim().world().hash());
}

#[test]
fn recovering_from_a_halt_with_a_seek_keeps_the_swap() {
    let mut host = host_with(rates_sim_with(1, Fault::Error));
    host.enable_timeline(parva_host::TimelineConfig {
        interval: 1,
        ..Default::default()
    })
    .unwrap();
    run(&mut host, 2);
    host.swap_content_with(request(4), || Ok(())).unwrap();
    run(&mut host, 10);
    assert!(host.is_halted());
    host.seek(3).unwrap();
    assert!(!host.is_halted());
    assert_eq!(engine_records(host.sim()), [(2, 0)]);
}

fn recovered(bundle: &CrashBundle, fault: Fault) -> Sim {
    let loaded = load_save_file(
        &bundle.recovery_path(),
        &registry(),
        &Expect::default(),
        &Limits::default(),
    )
    .unwrap();
    // Built the way the game would: with the content it starts from.
    let mut sim = rates_builder(loaded.resume.seed, 1, fault)
        .build(loaded.world)
        .unwrap();
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn a_failure_after_a_swap_leaves_a_bundle_whose_replay_brings_the_content_and_the_failure() {
    for settle in [false, true] {
        let dir = TestDir::new("swap-crash");
        let mut host = host_with(rates_sim_with(1, Fault::Error));
        host.enable_recovery(RecoveryConfig::new(dir.path(), "test-build"))
            .unwrap();
        let view = host.view();
        run(&mut host, 2);
        host.swap_content_with(request(5), || Ok(())).unwrap();
        if settle {
            // A frame after the swap publishes: the recovery point is past the swap.
            run(&mut host, 1);
        }
        run(&mut host, 100);
        assert!(host.is_halted());

        let bundle = view
            .take_crash_report()
            .expect("a bundle was attempted")
            .unwrap_or_else(|error| panic!("settle={settle}: {error}"));
        assert_eq!(bundle.recovery_tick, if settle { 3 } else { 2 });
        let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
        // The content current at the recovery point opens the replay, with its bundle.
        assert_eq!(
            replay.swaps,
            [ReplaySwap {
                tick: bundle.recovery_tick,
                fingerprint: fingerprint_of(5)
            }]
        );
        assert_eq!(replay.contents.len(), 1);

        // Replayed from the recovery save by a game that starts with other content:
        // the swap brings the content, and the tick fails the way it did.
        let mut sim = recovered(&bundle, Fault::Error);
        assert_eq!(bonus_of_sim(&sim), 1);
        match verify_with(&mut sim, &replay, &mut Source { cached: vec![] }) {
            Err(SwapReplayError::Replay(ReplayError::Tick(error))) => {
                assert!(error.to_string().contains("scripted failure"), "{error}");
            }
            other => panic!("settle={settle}: expected the tick error, got {other:?}"),
        }
        assert_eq!(bonus_of_sim(&sim), 5);
    }
}

fn bonus_of_sim(sim: &Sim) -> i64 {
    sim.world().resource::<Rates>().unwrap().bonus
}

#[test]
fn a_failure_after_a_swap_of_a_later_boundary_keeps_that_swap_in_the_replay() {
    let dir = TestDir::new("swap-crash-late");
    let mut host = host_with(rates_sim_with(1, Fault::Error));
    host.enable_recovery(RecoveryConfig::new(dir.path(), "test-build"))
        .unwrap();
    let view = host.view();
    run(&mut host, 1);
    // The next frame publishes tick 2 before the swap at tick 2 is asked for.
    host.swap_content_with(request(6), || Ok(())).unwrap();
    run(&mut host, 100);
    let bundle = view.take_crash_report().unwrap().unwrap();
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert!(
        replay
            .swaps
            .iter()
            .all(|swap| swap.tick >= bundle.recovery_tick)
    );
    assert_eq!(replay.swaps.len(), 1);
}

#[test]
fn a_headless_failure_after_a_swap_writes_a_bundle_with_the_swap() {
    let dir = TestDir::new("swap-headless");
    let mut sim = rates_sim_with(1, Fault::Error);
    sim.run(2).unwrap();
    sim.apply_content_swap(swap_to(5)).unwrap();
    let start_hash = sim.world().hash();
    let error = run_headless(&mut sim, &HeadlessOptions::new(Until::Tick(50))).unwrap_err();
    assert!(matches!(error, HeadlessError::Tick { .. }));
    let bundle = write_headless_bundle(
        &RecoveryConfig::new(dir.path(), "test-build"),
        &save_context(),
        &sim,
        scenario(),
        0,
        start_hash,
        &error,
    )
    .unwrap();
    let replay = read_replay_file(&bundle.replay_path(), &Limits::default()).unwrap();
    assert_eq!(
        replay.swaps,
        [ReplaySwap {
            tick: 2,
            fingerprint: fingerprint_of(5)
        }]
    );
    // Only the fingerprint: this run never had a bundle to embed.
    assert!(replay.contents.is_empty());
}

#[test]
fn saves_after_a_swap_load_and_continue_to_the_same_hash() {
    let dir = TestDir::new("swap-autosave");
    let mut host = host_with(rates_sim(1));
    host.enable_autosave(AutosaveConfig::new(dir.path(), 8, 5))
        .unwrap();
    let settle = |host: &mut Host, ticks: u64| {
        for _ in 0..ticks {
            run(host, 1);
            host.wait_for_saves();
        }
    };
    settle(&mut host, 8);
    host.swap_content_with(request(7), || Ok(())).unwrap();
    settle(&mut host, 12);
    let exit = host.write_exit_save().unwrap();

    let saved = list_autosaves(dir.path());
    assert!(saved.len() >= 3, "{saved:?}");
    let fingerprints: Vec<[u8; 32]> = saved
        .iter()
        .map(|(_, path)| {
            read_save_header(path, &Limits::default())
                .unwrap()
                .content_fingerprint
        })
        .collect();
    // The autosave of tick 5 came before the swap, the later ones after it.
    assert_eq!(fingerprints[0], [0x11; 32]);
    assert!(fingerprints[1..].iter().all(|fp| *fp == fingerprint_of(7)));
    assert_eq!(
        read_save_header(&exit, &Limits::default())
            .unwrap()
            .content_fingerprint,
        fingerprint_of(7)
    );

    // Load the newest autosave with the content it names, and run on: the run it
    // came from reaches the same hash.
    let (_, newest) = saved.last().unwrap().clone();
    let loaded = load_save_file(
        &newest,
        &registry(),
        &Expect {
            content_fingerprint: Some(fingerprint_of(7)),
            ..Expect::default()
        },
        &Limits::default(),
    )
    .unwrap();
    let from = loaded.header.tick;
    let mut resumed = rates_builder(loaded.resume.seed, 7, Fault::None)
        .build(loaded.world)
        .unwrap();
    loaded.resume.apply_to(&mut resumed);
    let mut original = rates_sim(1);
    original.run(8).unwrap();
    original.apply_content_swap(swap_to(7)).unwrap();
    original.run_until(from + 10).unwrap();
    resumed.run_until(from + 10).unwrap();
    assert_eq!(resumed.world().hash(), original.world().hash());
    // The content the old content was can no longer open it.
    assert!(
        load_save_file(
            &newest,
            &registry(),
            &Expect {
                content_fingerprint: Some([0x11; 32]),
                ..Expect::default()
            },
            &Limits::default(),
        )
        .is_err()
    );
}

#[test]
fn a_run_stopped_after_a_swap_hands_back_the_swap_in_its_log() {
    let mut host = host_with(rates_sim(1));
    run(&mut host, 4);
    host.swap_content_with(request(2), || Ok(())).unwrap();
    run(&mut host, 4);
    let sim = host.into_sim();
    assert_eq!(engine_records(&sim), [(4, 0)]);
}

#[test]
fn the_bundles_a_host_keeps_for_replays_are_bounded() {
    // Many contents, each one's bundle over a tenth of the ceiling: the oldest are let go.
    let size = usize::try_from(parva_host::MAX_KEPT_BUNDLE_BYTES / 10).unwrap() + 1;
    let mut host = host_with(rates_sim(1));
    for bonus in 2..=20i64 {
        run(&mut host, 1);
        let bundle = vec![u8::try_from(bonus).unwrap(); size];
        host.swap_content_with(SwapRequest::new(swap_to(bonus)).with_bundle(bundle), || {
            Ok(())
        })
        .unwrap();
    }
    let replay = host.record_replay(identity(), scenario(), 0, 1);
    assert_eq!(replay.swaps.len(), 19);
    let kept = u64::try_from(replay.contents.len()).unwrap();
    assert!(
        kept >= 1 && kept * (size as u64) <= parva_host::MAX_KEPT_BUNDLE_BYTES,
        "{kept}"
    );
    // The newest are the ones kept.
    assert!(
        replay
            .contents
            .iter()
            .any(|c| c.fingerprint == fingerprint_of(20))
    );
    assert!(
        replay
            .contents
            .iter()
            .all(|c| c.fingerprint != fingerprint_of(2))
    );

    // A bundle over the ceiling on its own is not kept at all.
    let mut other = host_with(rates_sim(1));
    let huge = vec![0u8; usize::try_from(parva_host::MAX_KEPT_BUNDLE_BYTES).unwrap() + 1];
    other
        .swap_content_with(SwapRequest::new(swap_to(3)).with_bundle(huge), || Ok(()))
        .unwrap();
    assert!(
        other
            .record_replay(identity(), scenario(), 0, 1)
            .contents
            .is_empty()
    );
}

#[test]
fn a_configured_host_writes_its_build_and_mode_into_its_replays() {
    use parva_host::{BuildId, UserDirs};
    let dir = TestDir::new("swap-origin");
    let dirs = UserDirs::resolve("sandbox", Some(dir.path())).unwrap();
    let mut config = EngineConfig::default();
    config.autosave.enabled = false;
    config.recovery.enabled = false;
    let mut host = host_with(rates_sim(1));

    // Unconfigured: nothing is said, and the bytes are the plain replay's.
    run(&mut host, 3);
    let plain = host.record_replay(identity(), scenario(), 0, 1);
    assert!(plain.origin.is_none());

    host.configure(&config, &dirs, &BuildId::current("1.2.3"))
        .unwrap();
    let replay = host.record_replay(identity(), scenario(), 0, 1);
    let origin = replay.origin.clone().expect("the origin is written");
    assert!(origin.build_id.contains("game 1.2.3"), "{origin:?}");
    assert_eq!(origin.mode.as_deref(), Some(config.mode.as_str()));

    let bytes = encode_replay(&replay, &SaveOptions::default()).unwrap();
    assert_eq!(decode_replay(bytes, &Limits::default()).unwrap(), replay);
    // It takes no part in verifying the replay.
    verify_with(&mut rates_sim(1), &replay, &mut Source { cached: vec![] }).unwrap();
}
