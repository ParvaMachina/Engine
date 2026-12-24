//! The replay format: a start, the command log and the tick hashes (ADR-018).
//!
//! Determinism makes a replay small: it is a **start** (a save, or a scenario
//! the game can build again), the **command log** exactly as the simulation
//! recorded it, and the **world hash after every tick** (or every n-th). Playing
//! it is feeding the same commands to the same start and comparing hashes; the
//! first tick whose hash differs is where a run diverged.
//!
//! A replay is a container of its own kind (`PRVR`) with these sections:
//! `replay/meta`, `replay/start` (the embedded save, when the start is a save),
//! `replay/commands`, `replay/hashes` and, when the run had any, `replay/derived`
//! (and `replay/origin`, when the recorder said which build and mode it was).
//!
//! The command log has two lanes (ADR-011). The **external** commands (players,
//! peers, scripts) are what a replay *feeds*: they sit in `commands`. The
//! **internal** ones, which decide systems asked for (the AI's orders), are
//! *derived* by the simulation itself, so a replay never feeds them; it keeps them
//! in `derived` with the system that asked, and checks that the simulation derives
//! exactly those again. A replay without internal commands has no `derived`
//! section and is byte for byte what it was before the lane existed.

use std::collections::BTreeSet;
use std::path::Path;

use parva_sim::{
    CONTENT_SWAP_KIND, CommandOutcome, CommandRecord, CommandSource, ContentSwap, Issuer, Sim,
    SubmitError, SwapError, TickError, parse_content_swap_payload,
};
use serde::{Deserialize, Serialize};

use crate::atomic::write_atomic;
use crate::codec::Codec;
use crate::container::{
    Container, Count, SectionReader, VALUES_PER_COMMAND, VALUES_PER_HASH, encode_container,
};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::limits::Limits;
use crate::section::{Section, names};
use crate::state::{SaveIdentity, SaveOptions, check_payload_len, encode_payload};

/// Where a replay starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayStart {
    /// A save container, embedded whole.
    Save(Vec<u8>),
    /// A scenario the game builds from its content; `id` names it.
    Scenario {
        /// Scenario identifier.
        id: String,
    },
}

/// What happened to a recorded command.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplayOutcome {
    /// It validated and applied.
    Applied,
    /// The authoritative check refused it with this localisation key.
    Rejected(String),
}

/// One command of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayCommand {
    /// Tick boundary it ran at.
    pub tick: u64,
    /// Who issued it.
    pub issuer: u32,
    /// The issuer's sequence number.
    pub seq: u64,
    /// The command's `KIND`.
    pub kind: String,
    /// Its canonical payload.
    pub payload: Vec<u8>,
    /// Applied or refused.
    pub outcome: ReplayOutcome,
}

impl ReplayCommand {
    fn from_record(record: &CommandRecord) -> ReplayCommand {
        ReplayCommand {
            tick: record.tick,
            issuer: record.issuer.0,
            seq: record.seq,
            kind: record.kind.clone(),
            payload: record.payload.clone(),
            outcome: match &record.outcome {
                CommandOutcome::Applied => ReplayOutcome::Applied,
                CommandOutcome::Rejected { key } => ReplayOutcome::Rejected(key.clone()),
            },
        }
    }

    fn to_record(&self) -> CommandRecord {
        CommandRecord {
            tick: self.tick,
            issuer: Issuer(self.issuer),
            seq: self.seq,
            kind: self.kind.clone(),
            payload: self.payload.clone(),
            outcome: match &self.outcome {
                ReplayOutcome::Applied => CommandOutcome::Applied,
                ReplayOutcome::Rejected(key) => CommandOutcome::Rejected { key: key.clone() },
            },
        }
    }
}

/// An internal-lane command of the log: what the simulation derived, and the
/// system that asked for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCommand {
    /// Registration index of the system that asked for the command.
    pub system: u32,
    /// The command as logged.
    pub command: ReplayCommand,
}

/// A content swap of the run: the boundary it happened at and what it switched to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaySwap {
    /// The tick boundary the swap was applied at, before that tick's commands.
    pub tick: u64,
    /// The fingerprint of the content it switched to.
    pub fingerprint: [u8; 32],
}

/// The canonical source bundle of one content a run swapped to, kept once however
/// often the run switched to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayContent {
    /// The fingerprint of the content the bundle builds to.
    pub fingerprint: [u8; 32],
    /// The bundle, as the host that recorded it encoded it.
    pub bundle: Vec<u8>,
}

/// What recorded a replay: the build, and the run mode it was in. Written for
/// whoever reads the file later; it never takes part in verifying it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayOrigin {
    /// The identity of the build that recorded the replay (free text, one line).
    pub build_id: String,
    /// The run mode of the recorder (`dev` or `release`), when it knew one.
    pub mode: Option<String>,
}

/// Longest `build_id` of a [`ReplayOrigin`], in bytes.
pub const MAX_ORIGIN_LEN: usize = 1024;

/// Name of the section that holds the origin.
const REPLAY_ORIGIN: &str = "replay/origin";
/// Name of the section that holds the derived commands.
const REPLAY_DERIVED: &str = "replay/derived";
/// Name of the section that holds the content swaps.
const REPLAY_SWAPS: &str = "replay/swaps";
/// Name of the section that holds the embedded content bundles.
const REPLAY_CONTENT: &str = "replay/content";

/// A recorded run. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    /// Who recorded it.
    pub identity: SaveIdentity,
    /// World seed of the run.
    pub seed: u64,
    /// The start state.
    pub start: ReplayStart,
    /// The tick the run starts at.
    pub start_tick: u64,
    /// The tick the run ended at (ticks `start_tick..end_tick` ran).
    pub end_tick: u64,
    /// Every external command that reached a tick boundary, in execution order:
    /// the ones a replay feeds.
    pub commands: Vec<ReplayCommand>,
    /// Every internal command that reached a tick boundary, in execution order:
    /// the ones the simulation derives and a replay only checks.
    pub derived: Vec<DerivedCommand>,
    /// Every content swap of the run, in order. Re-applied, not fed.
    pub swaps: Vec<ReplaySwap>,
    /// The content the swaps switched to, one bundle per fingerprint. A swap
    /// without a bundle here is found by its fingerprint (a local cache).
    pub contents: Vec<ReplayContent>,
    /// The build and mode that recorded it, when the recorder said
    /// ([`Replay::with_origin`]). A replay without one is byte for byte what it
    /// was before the section existed.
    pub origin: Option<ReplayOrigin>,
    /// `(tick, world hash after the tick)`, in tick order.
    pub tick_hashes: Vec<(u64, u64)>,
}

impl Replay {
    /// Records what `sim` ran since it was built at `start`/`start_tick`.
    ///
    /// Keeps the hash of every `hash_interval`-th tick, and always the last one
    /// (`hash_interval` of `0` or `1` keeps them all).
    pub fn record(
        sim: &Sim,
        identity: SaveIdentity,
        start: ReplayStart,
        start_tick: u64,
        hash_interval: u64,
    ) -> Replay {
        let interval = hash_interval.max(1);
        let entries = sim.hash_log().entries();
        let last = entries.last().map(|entry| entry.tick);
        let mut commands = Vec::new();
        let mut derived = Vec::new();
        let mut swaps = Vec::new();
        for (record, source) in sim.command_log().sourced() {
            let command = ReplayCommand::from_record(record);
            match source {
                CommandSource::Internal { system } => {
                    derived.push(DerivedCommand { system, command })
                }
                CommandSource::Engine => {
                    if record.kind == CONTENT_SWAP_KIND
                        && let Some(fingerprint) = parse_content_swap_payload(&record.payload)
                    {
                        swaps.push(ReplaySwap {
                            tick: record.tick,
                            fingerprint,
                        });
                    }
                }
                // External, and any lane that is fed rather than derived.
                _ => commands.push(command),
            }
        }
        Replay {
            identity,
            seed: sim.config().seed,
            start,
            start_tick,
            end_tick: sim.tick(),
            commands,
            derived,
            swaps,
            contents: Vec::new(),
            origin: None,
            tick_hashes: entries
                .iter()
                .filter(|entry| entry.tick % interval == 0 || Some(entry.tick) == last)
                .map(|entry| (entry.tick, entry.hash))
                .collect(),
        }
    }

    /// Notes what recorded the replay.
    #[must_use]
    pub fn with_origin(mut self, build_id: impl Into<String>, mode: Option<&str>) -> Replay {
        self.origin = Some(ReplayOrigin {
            build_id: build_id.into(),
            mode: mode.map(str::to_owned),
        });
        self
    }

    /// Embeds the source bundle of the content with `fingerprint`, once however
    /// many swaps switched to it. A bundle is kept only for a content a swap of
    /// this replay switched to; for any other it does nothing and says `false`.
    pub fn embed_content(&mut self, fingerprint: [u8; 32], bundle: Vec<u8>) -> bool {
        let used = self
            .swaps
            .iter()
            .any(|swap| swap.fingerprint == fingerprint);
        let kept = self
            .contents
            .iter()
            .any(|content| content.fingerprint == fingerprint);
        if used && !kept {
            self.contents.push(ReplayContent {
                fingerprint,
                bundle,
            });
        }
        used && !kept
    }
}

#[derive(Serialize, Deserialize)]
struct ReplayMetaPayload {
    scenario: Option<String>,
    start_tick: u64,
    end_tick: u64,
}

/// Encodes `replay` as a replay container.
pub fn encode_replay(replay: &Replay, options: &SaveOptions) -> Result<Vec<u8>, SaveError> {
    let limits = &options.limits;
    check_replay(replay, limits)?;
    let meta = ReplayMetaPayload {
        scenario: match &replay.start {
            ReplayStart::Scenario { id } => Some(id.clone()),
            ReplayStart::Save(_) => None,
        },
        start_tick: replay.start_tick,
        end_tick: replay.end_tick,
    };
    let meta_bytes = encode_payload(names::REPLAY_META, &meta)?;
    check_payload_len(names::REPLAY_META, &meta_bytes, limits.max_meta_len)?;
    let mut sections = vec![Section::new(names::REPLAY_META, Codec::Raw, meta_bytes)];
    if let ReplayStart::Save(bytes) = &replay.start {
        // A save is compressed already.
        sections.push(Section::new(names::REPLAY_START, Codec::Raw, bytes.clone()));
    }
    sections.push(Section::new(
        names::REPLAY_COMMANDS,
        options.codec,
        encode_payload(names::REPLAY_COMMANDS, &replay.commands)?,
    ));
    if !replay.derived.is_empty() {
        sections.push(Section::new(
            REPLAY_DERIVED,
            options.codec,
            encode_payload(REPLAY_DERIVED, &replay.derived)?,
        ));
    }
    if let Some(origin) = &replay.origin {
        let bytes = encode_payload(REPLAY_ORIGIN, origin)?;
        check_payload_len(REPLAY_ORIGIN, &bytes, limits.max_meta_len)?;
        sections.push(Section::new(REPLAY_ORIGIN, Codec::Raw, bytes));
    }
    if !replay.swaps.is_empty() {
        sections.push(Section::new(
            REPLAY_SWAPS,
            options.codec,
            encode_payload(REPLAY_SWAPS, &replay.swaps)?,
        ));
    }
    if !replay.contents.is_empty() {
        sections.push(Section::new(
            REPLAY_CONTENT,
            options.codec,
            encode_payload(REPLAY_CONTENT, &replay.contents)?,
        ));
    }
    let mut hashes = Vec::with_capacity(8 + replay.tick_hashes.len() * 16);
    hashes.extend_from_slice(&(replay.tick_hashes.len() as u64).to_le_bytes());
    for (tick, hash) in &replay.tick_hashes {
        hashes.extend_from_slice(&tick.to_le_bytes());
        hashes.extend_from_slice(&hash.to_le_bytes());
    }
    sections.push(Section::new(names::REPLAY_HASHES, options.codec, hashes));

    let mut header = Header::new(
        ContainerKind::Replay,
        &replay.identity.game_id,
        &replay.identity.game_version,
    );
    header.content_fingerprint = replay.identity.content_fingerprint;
    header.map_fingerprint = replay.identity.map_fingerprint;
    header.tick = replay.start_tick;
    header.seed = replay.seed;
    header.world_hash = replay.tick_hashes.last().map_or(0, |(_, hash)| *hash);
    encode_container(header, sections, limits)
}

/// Decodes a replay container.
pub fn decode_replay(bytes: Vec<u8>, limits: &Limits) -> Result<Replay, SaveError> {
    let container = Container::parse(bytes, ContainerKind::Replay, limits)?;
    decode_replay_container(&container)
}

/// Decodes an opened replay container.
pub fn decode_replay_container(container: &Container) -> Result<Replay, SaveError> {
    decode_replay_with(container, &container.reader())
}

/// Decodes a replay, reading every section through `reader` (a dump passes a
/// reader that also charges its JSON budget).
pub(crate) fn decode_replay_with(
    container: &Container,
    reader: &SectionReader<'_>,
) -> Result<Replay, SaveError> {
    let limits = container.limits();
    let header = container.header();
    for entry in &header.sections {
        if !matches!(
            entry.name.as_str(),
            names::REPLAY_META
                | names::REPLAY_START
                | names::REPLAY_COMMANDS
                | names::REPLAY_HASHES
                | REPLAY_DERIVED
                | REPLAY_SWAPS
                | REPLAY_CONTENT
                | REPLAY_ORIGIN
        ) {
            return Err(SaveError::UnknownSection(entry.name.clone()));
        }
    }
    let meta: ReplayMetaPayload = reader.postcard(names::REPLAY_META, limits.max_meta_len, None)?;
    let start = match (&meta.scenario, reader.has(names::REPLAY_START)) {
        (Some(id), false) => ReplayStart::Scenario { id: id.clone() },
        // The embedded save is carried, not rendered: a dump prints only its
        // length, so it is read with a loading reader and costs no dump budget.
        (None, true) => ReplayStart::Save(
            container
                .reader()
                .bytes(names::REPLAY_START, limits.max_file_len)?,
        ),
        _ => {
            return Err(SaveError::malformed(
                names::REPLAY_META,
                "the start must be either a scenario or an embedded save",
            ));
        }
    };
    let commands: Vec<ReplayCommand> = reader.postcard(
        names::REPLAY_COMMANDS,
        limits.max_section_len,
        Some(Count {
            max: limits.max_records,
            dump_values_each: VALUES_PER_COMMAND,
        }),
    )?;
    let derived: Vec<DerivedCommand> = if reader.has(REPLAY_DERIVED) {
        reader.postcard(
            REPLAY_DERIVED,
            limits.max_section_len,
            // Both lanes share the record ceiling.
            Some(Count {
                max: limits.max_records.saturating_sub(commands.len() as u64),
                dump_values_each: VALUES_PER_COMMAND,
            }),
        )?
    } else {
        Vec::new()
    };
    let origin: Option<ReplayOrigin> = if reader.has(REPLAY_ORIGIN) {
        Some(reader.postcard(REPLAY_ORIGIN, limits.max_meta_len, None)?)
    } else {
        None
    };
    let swaps: Vec<ReplaySwap> = if reader.has(REPLAY_SWAPS) {
        reader.postcard(
            REPLAY_SWAPS,
            limits.max_section_len,
            Some(Count {
                max: limits.max_records,
                dump_values_each: VALUES_PER_COMMAND,
            }),
        )?
    } else {
        Vec::new()
    };
    let contents: Vec<ReplayContent> = if reader.has(REPLAY_CONTENT) {
        reader.postcard(
            REPLAY_CONTENT,
            limits.max_section_len,
            Some(Count {
                max: limits.max_records,
                dump_values_each: VALUES_PER_COMMAND,
            }),
        )?
    } else {
        Vec::new()
    };
    let hash_bytes = reader.bytes(
        names::REPLAY_HASHES,
        limits.max_records.saturating_mul(16).saturating_add(8),
    )?;
    reader.charge(hash_count(&hash_bytes).saturating_mul(VALUES_PER_HASH))?;
    let tick_hashes = decode_hashes(&hash_bytes, limits)?;
    let replay = Replay {
        identity: SaveIdentity {
            game_id: header.game_id.clone(),
            game_version: header.game_version.clone(),
            content_fingerprint: header.content_fingerprint,
            map_fingerprint: header.map_fingerprint,
        },
        seed: header.seed,
        start,
        start_tick: meta.start_tick,
        end_tick: meta.end_tick,
        commands,
        derived,
        swaps,
        contents,
        origin,
        tick_hashes,
    };
    if header.tick != replay.start_tick {
        return Err(SaveError::Replay(
            "the header's start tick differs from the replay's".into(),
        ));
    }
    check_replay(&replay, limits)?;
    Ok(replay)
}

/// Reads and decodes the replay at `path`.
pub fn read_replay_file(path: &Path, limits: &Limits) -> Result<Replay, SaveError> {
    let container = Container::read_file(path, ContainerKind::Replay, limits)?;
    decode_replay_container(&container)
}

/// Encodes `replay` and writes it to `path` atomically.
pub fn write_replay_file(
    path: &Path,
    replay: &Replay,
    options: &SaveOptions,
) -> Result<(), SaveError> {
    write_atomic(path, &encode_replay(replay, options)?)
}

/// The record count a hashes section declares (`0` when it is too short to say).
fn hash_count(bytes: &[u8]) -> u64 {
    bytes
        .first_chunk::<8>()
        .map_or(0, |count| u64::from_le_bytes(*count))
}

fn decode_hashes(bytes: &[u8], limits: &Limits) -> Result<Vec<(u64, u64)>, SaveError> {
    let bad = |reason: &str| SaveError::malformed(names::REPLAY_HASHES, reason);
    let Some((count, rest)) = bytes.split_first_chunk::<8>() else {
        return Err(bad("the section ends before its count"));
    };
    let count = u64::from_le_bytes(*count);
    if count > limits.max_records {
        return Err(SaveError::limit("tick hashes", limits.max_records, count));
    }
    if count.checked_mul(16) != Some(rest.len() as u64) {
        return Err(bad("the length does not match the count"));
    }
    Ok(rest
        .as_chunks::<16>()
        .0
        .iter()
        .map(|pair| {
            let (tick, hash) = pair.split_at(8);
            (
                u64::from_le_bytes(tick.try_into().unwrap_or_default()),
                u64::from_le_bytes(hash.try_into().unwrap_or_default()),
            )
        })
        .collect())
}

/// Checks one lane of the command log: each record fits the limits, and the
/// ticks are ordered and inside the replay.
fn check_lane<'a>(
    replay: &Replay,
    limits: &Limits,
    what: &str,
    commands: impl Iterator<Item = &'a ReplayCommand>,
) -> Result<(), SaveError> {
    let bad = |reason: String| SaveError::Replay(reason);
    let mut previous_tick = replay.start_tick;
    for (index, command) in commands.enumerate() {
        if command.payload.len() as u64 > limits.max_payload_len {
            return Err(SaveError::limit(
                "command payload length",
                limits.max_payload_len,
                command.payload.len() as u64,
            ));
        }
        if command.kind.len() > usize::from(limits.max_name_len) {
            return Err(SaveError::limit(
                "command kind length",
                u64::from(limits.max_name_len),
                command.kind.len() as u64,
            ));
        }
        if command.tick < previous_tick || command.tick >= replay.end_tick {
            return Err(bad(format!(
                "{what} {index} is at tick {}, outside the ordered range {previous_tick}..{}",
                command.tick, replay.end_tick
            )));
        }
        previous_tick = command.tick;
    }
    Ok(())
}

/// Checks the content swaps and the bundles embedded for them: swaps in order
/// and inside the run (a swap may sit on the boundary the run ends at), every
/// bundle within the ceiling, one per fingerprint, and each for a swap that is there.
fn check_swaps(replay: &Replay, limits: &Limits) -> Result<(), SaveError> {
    let bad = |reason: String| SaveError::Replay(reason);
    if replay.swaps.len() as u64 > limits.max_records {
        return Err(SaveError::limit(
            "content swaps",
            limits.max_records,
            replay.swaps.len() as u64,
        ));
    }
    let mut previous = replay.start_tick;
    for (index, swap) in replay.swaps.iter().enumerate() {
        if swap.tick < previous || swap.tick > replay.end_tick {
            return Err(bad(format!(
                "content swap {index} is at tick {}, outside the ordered range {previous}..={}",
                swap.tick, replay.end_tick
            )));
        }
        previous = swap.tick;
    }
    // Sets, not scans: both lists come from the file and may hold `max_records`
    // entries each.
    let wanted: BTreeSet<[u8; 32]> = replay.swaps.iter().map(|swap| swap.fingerprint).collect();
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    for (index, content) in replay.contents.iter().enumerate() {
        if !seen.insert(content.fingerprint) {
            return Err(bad(format!("content {index} is embedded twice")));
        }
        if !wanted.contains(&content.fingerprint) {
            return Err(bad(format!("content {index} belongs to no content swap")));
        }
        total = total.saturating_add(content.bundle.len() as u64);
        if content.bundle.len() as u64 > limits.max_file_len {
            return Err(SaveError::limit(
                "embedded content bundle length",
                limits.max_file_len,
                content.bundle.len() as u64,
            ));
        }
        if total > limits.max_section_len {
            return Err(SaveError::limit(
                "embedded content bytes",
                limits.max_section_len,
                total,
            ));
        }
    }
    Ok(())
}

/// Structural checks shared by writing and reading.
fn check_replay(replay: &Replay, limits: &Limits) -> Result<(), SaveError> {
    let bad = |reason: String| SaveError::Replay(reason);
    if replay.end_tick < replay.start_tick {
        return Err(bad("the replay ends before it starts".into()));
    }
    let logged = replay.commands.len() as u64 + replay.derived.len() as u64;
    if logged > limits.max_records {
        return Err(SaveError::limit(
            "command log records",
            limits.max_records,
            logged,
        ));
    }
    if replay.tick_hashes.len() as u64 > limits.max_records {
        return Err(SaveError::limit(
            "tick hashes",
            limits.max_records,
            replay.tick_hashes.len() as u64,
        ));
    }
    check_lane(replay, limits, "command", replay.commands.iter())?;
    check_lane(
        replay,
        limits,
        "derived command",
        replay.derived.iter().map(|derived| &derived.command),
    )?;
    check_swaps(replay, limits)?;
    if let Some(origin) = &replay.origin
        && (origin.build_id.len() > MAX_ORIGIN_LEN
            || origin
                .mode
                .as_ref()
                .is_some_and(|mode| mode.len() > MAX_ORIGIN_LEN))
    {
        return Err(bad("the origin text is too long".into()));
    }
    let mut previous_hash_tick: Option<u64> = None;
    for (tick, _) in &replay.tick_hashes {
        if *tick < replay.start_tick
            || *tick >= replay.end_tick
            || previous_hash_tick.is_some_and(|previous| previous >= *tick)
        {
            return Err(bad(format!(
                "tick hash for tick {tick} is out of order or range"
            )));
        }
        previous_hash_tick = Some(*tick);
    }
    if let ReplayStart::Save(bytes) = &replay.start {
        let (header, _) = Header::read(&mut bytes.as_slice(), ContainerKind::Save, limits)?;
        if header.tick != replay.start_tick {
            return Err(bad(format!(
                "the embedded save is at tick {}, the replay starts at {}",
                header.tick, replay.start_tick
            )));
        }
    }
    Ok(())
}

/// Why a replay did not reproduce.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// The simulation is not at the replay's start tick.
    #[error("the simulation is at tick {found}, the replay starts at {expected}")]
    StartMismatch {
        /// The replay's start tick.
        expected: u64,
        /// The simulation's tick.
        found: u64,
    },
    /// The simulation was built with another seed.
    #[error("the simulation's seed {found} differs from the replay's {expected}")]
    SeedMismatch {
        /// The replay's seed.
        expected: u64,
        /// The simulation's seed.
        found: u64,
    },
    /// A recorded command could not be queued.
    #[error("command {index} of the log could not be queued: {source}")]
    Submit {
        /// Index in the log.
        index: usize,
        /// Why.
        source: SubmitError,
    },
    /// A tick failed.
    #[error("tick failed: {0}")]
    Tick(#[from] TickError),
    /// A tick produced a different hash than recorded.
    #[error("diverged at tick {tick}: recorded hash {expected:#018x}, got {actual:#018x}")]
    Diverged {
        /// The first tick whose hash differs.
        tick: u64,
        /// Recorded hash.
        expected: u64,
        /// Hash of the replayed tick.
        actual: u64,
    },
    /// A command ran differently than recorded (payload, order or outcome).
    /// `index` counts the external commands first, then the derived ones.
    #[error("command {index} of the log ran differently than recorded")]
    CommandMismatch {
        /// Index in the log.
        index: usize,
    },
}

/// What a successful replay checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplayReport {
    /// Ticks run.
    pub ticks_run: u64,
    /// Tick hashes compared.
    pub hashes_checked: u64,
    /// External commands replayed (fed to the simulation).
    pub commands_replayed: u64,
    /// Internal commands the simulation derived again, exactly as recorded.
    pub derived_commands: u64,
}

/// Turns a content swap of a replay into resources.
///
/// It is given the fingerprint the recorded run switched to and, when the replay
/// embeds it, the content's bundle. It must return a swap whose
/// [`fingerprint`](ContentSwap::fingerprint) is that fingerprint; the replay
/// checks. The error text says why the content could not be had (a bundle that
/// does not build, a fingerprint no cache holds).
pub trait SwapSource {
    /// The resources of the content with `fingerprint`.
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String>;
}

/// Why a replay with content swaps did not reproduce.
#[derive(Debug, thiserror::Error)]
pub enum SwapReplayError {
    /// The replay itself failed, as [`verify_replay`] reports.
    #[error(transparent)]
    Replay(#[from] ReplayError),
    /// A content swap of the recording could not be redone.
    #[error("content swap {index} (tick {tick}) could not be redone: {reason}")]
    Swap {
        /// Index among the swaps of the replay.
        index: usize,
        /// The tick boundary it belongs at.
        tick: u64,
        /// Why.
        reason: String,
    },
}

/// A source for replays that have no swaps; it refuses every request.
struct NoSwaps;

impl SwapSource for NoSwaps {
    fn swap(&mut self, _: &[u8; 32], _: Option<&[u8]>) -> Result<ContentSwap, String> {
        Err("no content source was given".to_owned())
    }
}

/// Replays `replay` on `sim`, which must be built from the replay's start (same
/// seed, same tick) with the game's systems and commands registered.
///
/// Every recorded external command is queued at its tick boundary (the internal
/// ones are derived by the simulation, not fed); after every tick the
/// world hash is compared with the recorded one, and the first difference is
/// reported as [`ReplayError::Diverged`]. At the end the commands the run
/// actually executed must equal the recorded log, outcomes included, in each lane.
///
/// A replay with content swaps needs a [`SwapSource`]: see [`verify_replay_with`].
/// Here it is refused as a command of kind `engine.content_swap` that cannot be
/// queued ([`ReplayError::Submit`], at the index of the swap).
pub fn verify_replay(sim: &mut Sim, replay: &Replay) -> Result<ReplayReport, ReplayError> {
    if !replay.swaps.is_empty() {
        return Err(ReplayError::Submit {
            index: 0,
            source: SubmitError::UnregisteredKind(CONTENT_SWAP_KIND.to_owned()),
        });
    }
    match verify_replay_with(sim, replay, &mut NoSwaps) {
        Ok(report) => Ok(report),
        Err(SwapReplayError::Replay(error)) => Err(error),
        // `NoSwaps` is only asked when the replay has swaps, which returned above.
        Err(SwapReplayError::Swap { index, .. }) => Err(ReplayError::Submit {
            index,
            source: SubmitError::UnregisteredKind(CONTENT_SWAP_KIND.to_owned()),
        }),
    }
}

/// As [`verify_replay`], re-applying the content swaps of the recording at the
/// boundaries they happened at, before that tick's commands, with the resources
/// `source` makes of each fingerprint (and bundle). A replay without swaps never
/// asks `source`, and runs exactly as [`verify_replay`] does.
///
/// At the end the swaps the run applied must equal the recorded ones.
pub fn verify_replay_with(
    sim: &mut Sim,
    replay: &Replay,
    source: &mut dyn SwapSource,
) -> Result<ReplayReport, SwapReplayError> {
    if sim.tick() != replay.start_tick {
        return Err(ReplayError::StartMismatch {
            expected: replay.start_tick,
            found: sim.tick(),
        }
        .into());
    }
    if sim.config().seed != replay.seed {
        return Err(ReplayError::SeedMismatch {
            expected: replay.seed,
            found: sim.config().seed,
        }
        .into());
    }
    let mut next_swap = 0usize;
    let mut apply_swaps = |sim: &mut Sim, tick: u64| -> Result<(), SwapReplayError> {
        while let Some(recorded) = replay.swaps.get(next_swap) {
            if recorded.tick != tick {
                break;
            }
            let fail = |reason: String| SwapReplayError::Swap {
                index: next_swap,
                tick,
                reason,
            };
            let bundle = replay
                .contents
                .iter()
                .find(|content| content.fingerprint == recorded.fingerprint)
                .map(|content| content.bundle.as_slice());
            let swap = source.swap(&recorded.fingerprint, bundle).map_err(&fail)?;
            if swap.fingerprint() != recorded.fingerprint {
                return Err(fail(
                    "the content it was rebuilt from has another fingerprint".to_owned(),
                ));
            }
            sim.apply_content_swap(swap)
                .map_err(|error: SwapError| fail(error.to_string()))?;
            next_swap += 1;
        }
        Ok(())
    };
    let mut next_command = 0usize;
    let mut next_hash = 0usize;
    let mut hashes_checked = 0u64;
    for tick in replay.start_tick..replay.end_tick {
        apply_swaps(sim, tick)?;
        while let Some(command) = replay.commands.get(next_command) {
            if command.tick != tick {
                break;
            }
            sim.submit_record(&command.to_record())
                .map_err(|source| ReplayError::Submit {
                    index: next_command,
                    source,
                })?;
            next_command += 1;
        }
        let report = sim.step().map_err(ReplayError::from)?;
        if let Some((hash_tick, expected)) = replay.tick_hashes.get(next_hash)
            && *hash_tick == tick
        {
            next_hash += 1;
            hashes_checked += 1;
            if *expected != report.hash {
                return Err(ReplayError::Diverged {
                    tick,
                    expected: *expected,
                    actual: report.hash,
                }
                .into());
            }
        }
    }
    // A swap on the boundary the run ended at has no tick after it to come first.
    apply_swaps(sim, replay.end_tick)?;
    // What the run executed, by lane, must equal what was recorded, outcomes
    // included. A mismatch among the derived commands is reported after the
    // external ones, at `commands.len() + position`.
    let mut external = Vec::new();
    let mut internal = Vec::new();
    let mut engine = Vec::new();
    for (record, source) in sim.command_log().sourced() {
        match source {
            CommandSource::Internal { system } => internal.push((system, record)),
            CommandSource::Engine => engine.push(record),
            _ => external.push(record),
        }
    }
    if external.len() != replay.commands.len() {
        return Err(ReplayError::CommandMismatch {
            index: external.len().min(replay.commands.len()),
        }
        .into());
    }
    for (index, (ran, recorded)) in external.iter().zip(&replay.commands).enumerate() {
        if **ran != recorded.to_record() {
            return Err(ReplayError::CommandMismatch { index }.into());
        }
    }
    let offset = replay.commands.len();
    if internal.len() != replay.derived.len() {
        return Err(ReplayError::CommandMismatch {
            index: offset + internal.len().min(replay.derived.len()),
        }
        .into());
    }
    for (index, ((system, ran), recorded)) in internal.iter().zip(&replay.derived).enumerate() {
        if *system != recorded.system || **ran != recorded.command.to_record() {
            return Err(ReplayError::CommandMismatch {
                index: offset + index,
            }
            .into());
        }
    }
    // The swaps the run applied are the recorded ones, in the same boundaries.
    let offset = offset + replay.derived.len();
    if engine.len() != replay.swaps.len() {
        return Err(ReplayError::CommandMismatch {
            index: offset + engine.len().min(replay.swaps.len()),
        }
        .into());
    }
    for (index, (ran, recorded)) in engine.iter().zip(&replay.swaps).enumerate() {
        if ran.tick != recorded.tick
            || ran.kind != CONTENT_SWAP_KIND
            || parse_content_swap_payload(&ran.payload) != Some(recorded.fingerprint)
        {
            return Err(ReplayError::CommandMismatch {
                index: offset + index,
            }
            .into());
        }
    }
    Ok(ReplayReport {
        ticks_run: replay.end_tick - replay.start_tick,
        hashes_checked,
        commands_replayed: replay.commands.len() as u64,
        derived_commands: replay.derived.len() as u64,
    })
}
