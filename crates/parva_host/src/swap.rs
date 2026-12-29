//! Content swaps: a development run that picks up changed content without a restart.
//!
//! A swap puts new compiled content under a running simulation **at a tick
//! boundary**, before the commands of that tick, and writes it to the command log
//! so that a replay can do the same thing at the same boundary
//! ([`Sim::apply_content_swap`](parva_sim::Sim::apply_content_swap)). The simulation only knows resources and an
//! opaque fingerprint; this module is where compiled content meets them.
//!
//! # The path of a swap
//!
//! 1. [`PendingSwap::prepare`] builds the candidate content
//!    ([`LiveContent::prepare`]). Nothing changes while it does: a build that
//!    fails ([`SwapError::Build`]) leaves the old content in place, and so does
//!    every refusal after it. A candidate that adds, removes or reorders rows
//!    ([`ContentDiff::changes_shape`](parva_content::ContentDiff::changes_shape)) is refused as
//!    [`SwapError::NeedsRestart`]: a running world has rows that refer to the
//!    old ones. The game's [`ContentBinder`] turns the database into the
//!    resources its systems read ([`ContentSwap`]).
//! 2. [`Host::swap_content`] checks that the host is in development mode and
//!    not halted, that the resources fit what the simulation runs with, commits
//!    the candidate to the [`LiveContent`] and applies the swap. Applying
//!    cannot fail once the checks passed, so the live content and the simulation
//!    never disagree.
//! 3. The host then makes the files it writes say what the simulation runs
//!    with: the [`SaveContext`](crate::SaveContext) takes the new content
//!    fingerprint (a save, an autosave or a crash bundle written from now on
//!    carries it), the timeline is restarted (its keyframes were taken with the
//!    old resources, and [`Sim::rewind_to`](parva_sim::Sim::rewind_to) refuses them), and a snapshot with
//!    the new resources is published.
//!
//! Commands that are queued and not yet run are left alone; they run at their
//! ticks with the new resources.
//!
//! # Replays
//!
//! A swap leaves a record in the command log, and [`Host::record_replay`] turns the
//! log into a replay with the source bundle of each content the run switched to
//! embedded once ([`ReplayContentPolicy::Embed`], the default), so the replay runs
//! on another machine. With [`ReplayContentPolicy::Fingerprint`] only the
//! fingerprint is written and the content is found in a local cache when the
//! replay runs: a smaller file that cannot be replayed elsewhere. [`ReplaySwapSource`]
//! is the other direction: it rebuilds the content of a recorded swap.
//!
//! A run without swaps is unaffected: it writes no record, so its log, its hashes
//! and its replays are what they always were.

use std::sync::Arc;

use parva_content::{
    BuildStore, ContentBundle, ContentCompiler, ContentDb, ContentError, Fingerprint, Limits,
    LiveContent, PreparedSwap, StaleSwap, Vfs,
};
use parva_save::replay::SwapSource;
use parva_save::{Replay, ReplayStart, SaveIdentity};
use parva_sim::{ContentSwap, SwapError as SimSwapError};

use crate::mode::ModeError;
use crate::session::Host;
use crate::timeline::Timeline;

/// Error code of a swap refused because the content changes its shape (exit code 4).
pub const CODE_SWAP_NEEDS_RESTART: &str = "swap.needs_restart";
/// Error code of a swap whose content does not build (exit code 4).
pub const CODE_SWAP_BUILD_FAILED: &str = "swap.build_failed";
/// Error code of a swap prepared against content that is not current any more (exit code 4).
pub const CODE_SWAP_STALE: &str = "swap.stale";
/// Error code of a swap that could not be turned into resources or a bundle (exit code 4).
pub const CODE_SWAP_BIND_FAILED: &str = "swap.bind_failed";
/// Error code of a swap the simulation refused, or a halted host (exit code 1).
pub const CODE_SWAP_REJECTED: &str = "swap.rejected";

/// What a replay of a run with swaps carries of the content it switched to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReplayContentPolicy {
    /// The canonical source bundle of each content, once: the replay runs anywhere.
    #[default]
    Embed,
    /// Only the fingerprint: the content is found in a local cache.
    Fingerprint,
}

impl ReplayContentPolicy {
    pub(crate) const NAMES: &'static [&'static str] = &["embed", "fingerprint"];

    /// `embed` or `fingerprint`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ReplayContentPolicy::Embed => "embed",
            ReplayContentPolicy::Fingerprint => "fingerprint",
        }
    }

    /// The policy called `name`.
    pub fn parse(name: &str) -> Option<ReplayContentPolicy> {
        match name {
            "embed" => Some(ReplayContentPolicy::Embed),
            "fingerprint" => Some(ReplayContentPolicy::Fingerprint),
            _ => None,
        }
    }
}

/// Why a content swap did not happen. Whatever the reason, the content and the
/// simulation are as they were.
#[derive(Debug, thiserror::Error)]
pub enum SwapError {
    /// A swap is a development tool and the host is in release mode.
    #[error(transparent)]
    DevOnly(#[from] ModeError),
    /// The host halted; a stopped simulation takes no swap.
    #[error("the host is halted; it takes no content swap")]
    Halted,
    /// The candidate adds, removes or reorders rows (`SwapNeedsRestart`): a
    /// running world refers to the old ones. Restart with the new content.
    #[error("the new content changes which rows exist ({}); restart to use it", .kinds.join(", "))]
    NeedsRestart {
        /// The kinds whose rows changed.
        kinds: Vec<String>,
    },
    /// The candidate content does not build.
    #[error(transparent)]
    Build(#[from] ContentError),
    /// The candidate was prepared against content that is not current any more.
    #[error(transparent)]
    Stale(#[from] StaleSwap),
    /// The game could not make resources of the candidate, or its source bundle
    /// could not be made (the files changed while it was prepared, a ceiling).
    #[error("{0}")]
    Bind(String),
    /// The simulation refused the resources (a name or type it does not run with).
    #[error(transparent)]
    Rejected(#[from] SimSwapError),
}

impl SwapError {
    /// The stable error code of this refusal.
    pub fn code(&self) -> &'static str {
        match self {
            SwapError::DevOnly(_) => ModeError::CODE,
            SwapError::Halted | SwapError::Rejected(_) => CODE_SWAP_REJECTED,
            SwapError::NeedsRestart { .. } => CODE_SWAP_NEEDS_RESTART,
            SwapError::Build(_) => CODE_SWAP_BUILD_FAILED,
            SwapError::Stale(_) => CODE_SWAP_STALE,
            SwapError::Bind(_) => CODE_SWAP_BIND_FAILED,
        }
    }
}

/// What the game does to turn compiled content into the resources its systems read.
///
/// The returned swap must carry the database's fingerprint
/// (`ContentSwap::new(*db.fingerprint().as_bytes())`) and a value for every
/// resource that depends on content. Any `Fn(&ContentDb) -> Result<ContentSwap,
/// String>` is a binder.
pub trait ContentBinder: Send + Sync {
    /// The resources of `db`.
    ///
    /// # Errors
    ///
    /// Text saying why `db` cannot be bound.
    fn bind(&self, db: &ContentDb) -> Result<ContentSwap, String>;
}

impl<F> ContentBinder for F
where
    F: Fn(&ContentDb) -> Result<ContentSwap, String> + Send + Sync,
{
    fn bind(&self, db: &ContentDb) -> Result<ContentSwap, String> {
        self(db)
    }
}

/// A swap made ready, not yet applied: the resources, what the diff says about
/// them, and the source bundle a replay will embed.
///
/// [`PendingSwap`] makes one from a [`LiveContent`]; a host that has its own way to
/// get content builds one directly and calls [`Host::swap_content_with`].
#[derive(Debug)]
pub struct SwapRequest {
    swap: ContentSwap,
    changed_shape: Option<Vec<String>>,
    unchanged: bool,
    bundle: Option<Vec<u8>>,
}

impl SwapRequest {
    /// A request to apply `swap`.
    pub fn new(swap: ContentSwap) -> SwapRequest {
        SwapRequest {
            swap,
            changed_shape: None,
            unchanged: false,
            bundle: None,
        }
    }

    /// Says that the content adds, removes or reorders rows of `kinds`: the host
    /// refuses it as [`SwapError::NeedsRestart`].
    #[must_use]
    pub fn changing_shape(mut self, kinds: Vec<String>) -> SwapRequest {
        self.changed_shape = Some(kinds);
        self
    }

    /// Says that the content is what the simulation already runs with: the host
    /// applies nothing and reports it.
    #[must_use]
    pub fn unchanged(mut self) -> SwapRequest {
        self.unchanged = true;
        self
    }

    /// The canonical source bundle of the content, for a replay to embed.
    #[must_use]
    pub fn with_bundle(mut self, bundle: Vec<u8>) -> SwapRequest {
        self.bundle = Some(bundle);
        self
    }

    /// The identity of the content the request switches to.
    pub fn fingerprint(&self) -> [u8; 32] {
        self.swap.fingerprint()
    }
}

/// A candidate that built, was checked and bound: everything a swap needs
/// except the host. See the [module docs](self).
#[derive(Debug)]
pub struct PendingSwap {
    request: SwapRequest,
    prepared: PreparedSwap,
}

impl PendingSwap {
    /// Builds the layers of `vfs` against `live` and binds the result with
    /// `binder`. With [`ReplayContentPolicy::Embed`] the sources are bundled
    /// as well.
    ///
    /// Nothing changes: not `live`, not any simulation.
    ///
    /// # Errors
    ///
    /// [`SwapError::Build`] when the content does not build,
    /// [`SwapError::NeedsRestart`] when it changes which rows exist,
    /// [`SwapError::Bind`] when the binder, or the bundling, fails.
    pub fn prepare(
        live: &LiveContent,
        compiler: &ContentCompiler,
        vfs: &Vfs,
        store: Option<&dyn BuildStore>,
        binder: &dyn ContentBinder,
        policy: ReplayContentPolicy,
    ) -> Result<PendingSwap, SwapError> {
        let prepared = live.prepare(compiler, vfs, store)?;
        let fingerprint = *prepared.db().fingerprint().as_bytes();
        if prepared.is_unchanged() {
            let request = SwapRequest::new(ContentSwap::new(fingerprint)).unchanged();
            return Ok(PendingSwap { request, prepared });
        }
        let diff = prepared.diff();
        if diff.changes_shape() {
            let kinds = diff
                .kinds()
                .iter()
                .filter(|kind| !kind.added.is_empty() || !kind.removed.is_empty() || kind.reordered)
                .map(|kind| kind.kind.clone())
                .collect();
            return Err(SwapError::NeedsRestart { kinds });
        }
        let swap = binder.bind(prepared.db()).map_err(SwapError::Bind)?;
        if swap.fingerprint() != fingerprint {
            return Err(SwapError::Bind(
                "the binder made a swap with another fingerprint than the content's".to_owned(),
            ));
        }
        let mut request = SwapRequest::new(swap);
        if policy == ReplayContentPolicy::Embed {
            let bundle = ContentBundle::from_vfs(vfs)
                .map_err(|error| SwapError::Bind(format!("cannot bundle the sources: {error}")))?;
            // The files may have been edited again since they were built.
            if bundle.source_fingerprint() != prepared.db().source_fingerprint() {
                return Err(SwapError::Bind(
                    "the content sources changed while the swap was prepared; try again".to_owned(),
                ));
            }
            request = request.with_bundle(bundle.encode());
        }
        Ok(PendingSwap { request, prepared })
    }

    /// The identity of the content this swaps to.
    pub fn fingerprint(&self) -> [u8; 32] {
        self.request.fingerprint()
    }

    /// Whether the candidate is what is current already.
    pub fn is_unchanged(&self) -> bool {
        self.request.unchanged
    }

    /// The candidate database.
    pub fn db(&self) -> &ContentDb {
        self.prepared.db()
    }

    pub(crate) fn into_parts(self) -> (SwapRequest, PreparedSwap) {
        (self.request, self.prepared)
    }
}

/// What a swap did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapReport {
    /// The content the simulation runs with now.
    pub fingerprint: [u8; 32],
    /// The tick boundary it was applied at (the tick that runs next).
    pub tick: u64,
    /// `false` when the content was what the simulation already ran with.
    pub applied: bool,
    /// Whether a running timeline was restarted: its earlier keyframes are gone,
    /// and a seek to before the swap answers `NoKeyframe`.
    pub timeline_restarted: bool,
}

/// The most bytes of content source bundles a host keeps for replays.
///
/// Every content the run swapped to adds its whole source bundle, and a host that
/// reloads on every file save sees a new content each time. Past this ceiling the
/// bundle kept longest is let go; a replay then carries the fingerprint of that
/// content only, and finds it in a local cache ([`ReplayContentPolicy::Fingerprint`]
/// for that content). A single bundle over the ceiling is not kept at all.
pub const MAX_KEPT_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;

/// What a host remembers of the swaps it applied, for replays.
#[derive(Debug, Default)]
pub(crate) struct SwapLog {
    pub(crate) policy: ReplayContentPolicy,
    /// The bundles kept, oldest first.
    bundles: Vec<([u8; 32], Arc<[u8]>)>,
    kept_bytes: u64,
}

impl SwapLog {
    pub(crate) fn remember(&mut self, fingerprint: [u8; 32], bundle: Option<Vec<u8>>) {
        if self.policy != ReplayContentPolicy::Embed {
            return;
        }
        let Some(bundle) = bundle else {
            return;
        };
        if self.bundles.iter().any(|(kept, _)| *kept == fingerprint) {
            return;
        }
        let len = bundle.len() as u64;
        if len > MAX_KEPT_BUNDLE_BYTES {
            tracing::warn!(
                bytes = len,
                "a content bundle is over the ceiling and is not kept for replays"
            );
            return;
        }
        self.bundles.push((fingerprint, bundle.into()));
        self.kept_bytes += len;
        while self.kept_bytes > MAX_KEPT_BUNDLE_BYTES && self.bundles.len() > 1 {
            let (_, dropped) = self.bundles.remove(0);
            self.kept_bytes -= dropped.len() as u64;
            tracing::warn!(
                bytes = dropped.len(),
                "an older content bundle was let go; replays carry its fingerprint only"
            );
        }
    }

    /// The bundles kept, oldest first.
    pub(crate) fn bundles(&self) -> Vec<([u8; 32], Arc<[u8]>)> {
        self.bundles.clone()
    }
}

impl Host {
    /// How replays recorded by [`Host::record_replay`] carry swapped content.
    pub fn replay_content_policy(&self) -> ReplayContentPolicy {
        self.swaps.policy
    }

    /// Sets how replays carry swapped content. It applies to the swaps made after
    /// this call (a bundle is kept when the swap happens).
    pub fn set_replay_content_policy(&mut self, policy: ReplayContentPolicy) {
        self.swaps.policy = policy;
    }

    /// Applies a prepared swap: see the [module docs](self).
    ///
    /// # Errors
    ///
    /// [`SwapError`]; nothing changes. [`SwapError::Stale`] means another swap was
    /// committed to `live` after this one was prepared: prepare it again.
    pub fn swap_content(
        &mut self,
        live: &LiveContent,
        pending: PendingSwap,
    ) -> Result<SwapReport, SwapError> {
        let (request, prepared) = pending.into_parts();
        self.swap_content_with(request, move || {
            live.commit(prepared)?;
            Ok(())
        })
    }

    /// Applies `request`. `commit` makes the content current wherever the game
    /// keeps it (it is [`LiveContent::commit`] for [`Host::swap_content`]); it
    /// runs after every check that can refuse the swap and before the simulation
    /// changes, and a failure from it leaves everything as it was.
    ///
    /// # Errors
    ///
    /// [`SwapError`]; nothing changes.
    pub fn swap_content_with(
        &mut self,
        request: SwapRequest,
        commit: impl FnOnce() -> Result<(), SwapError>,
    ) -> Result<SwapReport, SwapError> {
        self.mode.require_dev("a content swap")?;
        if self.is_halted() {
            return Err(SwapError::Halted);
        }
        let fingerprint = request.swap.fingerprint();
        let tick = self.sim.tick();
        if request.unchanged {
            return Ok(SwapReport {
                fingerprint,
                tick,
                applied: false,
                timeline_restarted: false,
            });
        }
        if let Some(kinds) = request.changed_shape {
            return Err(SwapError::NeedsRestart { kinds });
        }
        self.sim.check_content_swap(&request.swap)?;
        commit()?;
        self.sim.apply_content_swap(request.swap)?;
        tracing::info!(tick, "content swapped");
        self.swaps.remember(fingerprint, request.bundle);

        // Files written from now on say what the simulation runs with.
        if let Some(context) = self.context.as_ref() {
            let mut next = (**context).clone();
            next.identity.content_fingerprint = fingerprint;
            self.context = Some(Arc::new(next));
        }
        // Keyframes carry the old resources; the timeline starts over from here.
        let mut timeline_restarted = false;
        if let Some(old) = self.timeline.take() {
            match Timeline::new(&self.sim, *old.config()) {
                Ok(timeline) => {
                    self.timeline = Some(timeline);
                    timeline_restarted = true;
                }
                Err(error) => {
                    tracing::error!(%error, "the timeline could not restart after a content swap");
                }
            }
        }
        // Readers get a snapshot with the new resources, and a crash bundle
        // recovers to a state the new content produced.
        self.publish();
        Ok(SwapReport {
            fingerprint,
            tick,
            applied: true,
            timeline_restarted,
        })
    }

    /// Records the run so far as a replay ([`Replay::record`]) with the source
    /// bundle of each content the run swapped to embedded once, as far as the
    /// host kept them ([`ReplayContentPolicy::Embed`] when the swap happened).
    /// `identity` is that of the start of the run.
    pub fn record_replay(
        &self,
        identity: SaveIdentity,
        start: ReplayStart,
        start_tick: u64,
        hash_interval: u64,
    ) -> Replay {
        let mut replay = Replay::record(&self.sim, identity, start, start_tick, hash_interval);
        for (fingerprint, bundle) in &self.swaps.bundles {
            replay.embed_content(*fingerprint, bundle.to_vec());
        }
        // A host that was configured knows what it is: say so in the file.
        match &self.build_id {
            Some(build_id) => replay.with_origin(build_id.clone(), Some(self.mode.as_str())),
            None => replay,
        }
    }
}

/// Looks content up by fingerprint.
type FindContent<'a> = Box<dyn FnMut(&Fingerprint) -> Option<Arc<ContentDb>> + 'a>;

/// Rebuilds the content of a recorded swap while a replay runs.
///
/// A bundle the replay embeds is decoded and compiled; without one the content
/// is looked up by fingerprint (`find`, typically [`LiveContent::find`] or a
/// local cache). Either way the database must have the fingerprint the recording
/// switched to, or the swap is refused.
pub struct ReplaySwapSource<'a> {
    compiler: &'a ContentCompiler,
    binder: &'a dyn ContentBinder,
    limits: Limits,
    find: FindContent<'a>,
}

impl<'a> ReplaySwapSource<'a> {
    /// A source that compiles bundles with `compiler` under `limits`, binds the
    /// databases with `binder` and looks fingerprints up with `find`.
    pub fn new(
        compiler: &'a ContentCompiler,
        binder: &'a dyn ContentBinder,
        limits: Limits,
        find: impl FnMut(&Fingerprint) -> Option<Arc<ContentDb>> + 'a,
    ) -> ReplaySwapSource<'a> {
        ReplaySwapSource {
            compiler,
            binder,
            limits,
            find: Box::new(find),
        }
    }
}

impl SwapSource for ReplaySwapSource<'_> {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
        let wanted = Fingerprint::from_bytes(*fingerprint);
        let db: Arc<ContentDb> = match bundle {
            Some(bytes) => {
                let bundle = ContentBundle::decode(bytes, &self.limits)
                    .map_err(|error| format!("the embedded content is not a bundle: {error}"))?;
                let build = self
                    .compiler
                    .build_bundle(&bundle, &self.limits)
                    .map_err(|error| format!("the embedded content does not build: {error}"))?;
                Arc::new(build.db)
            }
            None => (self.find)(&wanted).ok_or_else(|| {
                format!(
                    "content {} is not embedded in the replay and not in the local cache",
                    wanted.to_hex()
                )
            })?,
        };
        if db.fingerprint() != wanted {
            return Err(format!(
                "the content builds to {}, not to the recorded {}",
                db.fingerprint().to_hex(),
                wanted.to_hex()
            ));
        }
        let swap = self.binder.bind(&db)?;
        if swap.fingerprint() != *fingerprint {
            return Err("the binder made a swap with another fingerprint".to_owned());
        }
        Ok(swap)
    }
}
