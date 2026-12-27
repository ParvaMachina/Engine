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
//!
//! The system is named by the key of its name
//! ([`SystemKey`]), so a build that added or moved systems
//! checks the same lane. Schema version 2 of `replay/derived` says so; version 1
//! holds registration indexes and is still read ([`SystemNaming`]).
//!
//! In memory both lanes and the hashes are held **encoded**, one buffer each,
//! and read front to back ([`CommandLane`], [`DerivedLane`], [`TickHashes`]).
//!
//! A replay needs the whole history. One recorded from a bounded command log
//! that dropped records ([`CommandLog::dropped`](parva_sim::CommandLog::dropped))
//! says so ([`Replay::dropped_records`]) and can be neither written nor verified.

use std::collections::BTreeSet;
use std::path::Path;

use parva_sim::{
    CONTENT_SWAP_KIND, CommandSource, ContentSwap, Sim, SubmitError, SwapError, SystemKey,
    TickError, parse_content_swap_payload,
};
use serde::{Deserialize, Serialize};

use crate::atomic::write_atomic;
use crate::codec::Codec;
use crate::container::{
    Container, Count, PREFIX_LEN, SectionReader, VALUES_PER_COMMAND, VALUES_PER_HASH,
    encode_container,
};
use crate::error::SaveError;
use crate::header::{ContainerKind, Header};
use crate::lanes::{
    CommandLane, DerivedCommandRef, DerivedLane, LaneCursor, ReplayCommandRef, TickHashes,
};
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

/// An internal-lane command of the log: what the simulation derived, and the
/// system that asked for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedCommand {
    /// The system that asked for the command, named as
    /// [`Replay::derived_naming`] says.
    pub system: u32,
    /// The command as logged.
    pub command: ReplayCommand,
}

/// How the derived commands of a replay name the system that asked. It is the
/// schema version of the `replay/derived` section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SystemNaming {
    /// By its key ([`SystemKey`]): what this build
    /// records, schema version 2.
    #[default]
    Key,
    /// By its registration index: a replay recorded before the keys, schema
    /// version 1.
    RegistrationIndex,
}

impl SystemNaming {
    fn section_version(self) -> u16 {
        match self {
            SystemNaming::Key => 2,
            SystemNaming::RegistrationIndex => 1,
        }
    }

    /// The naming of the derived section of `header`; a replay without the
    /// section is one this build would write.
    fn of(header: &Header) -> Result<SystemNaming, SaveError> {
        match header
            .section(REPLAY_DERIVED)
            .map(|entry| entry.schema_version)
        {
            None | Some(2) => Ok(SystemNaming::Key),
            Some(1) => Ok(SystemNaming::RegistrationIndex),
            Some(found) => Err(SaveError::UnsupportedVersion {
                what: format!("section `{REPLAY_DERIVED}`"),
                found: u32::from(found),
                supported: u32::from(SystemNaming::Key.section_version()),
            }),
        }
    }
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
    pub commands: CommandLane,
    /// Every internal command that reached a tick boundary, in execution order:
    /// the ones the simulation derives and a replay only checks.
    pub derived: DerivedLane,
    /// How the commands of `derived` name their system.
    pub derived_naming: SystemNaming,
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
    pub tick_hashes: TickHashes,
    /// Records the command log this was recorded from had dropped.
    dropped: u64,
}

impl Replay {
    /// Records what `sim` ran since it was built at `start`/`start_tick`.
    ///
    /// Keeps the hash of every `hash_interval`-th tick, and always the last one
    /// (`hash_interval` of `0` or `1` keeps them all).
    ///
    /// A command log that dropped records
    /// ([`SimConfig::command_log_limit`](parva_sim::SimConfig::command_log_limit))
    /// does not make a replay of the run: what is recorded from it says so
    /// ([`Replay::dropped_records`]) and is refused when written or verified.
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
        let mut commands = CommandLane::new();
        let mut derived = DerivedLane::new();
        let mut swaps = Vec::new();
        for (record, source) in sim.command_log().sourced() {
            let command = ReplayCommandRef::of_record(record);
            match source {
                CommandSource::Internal { system } => derived.push(DerivedCommandRef {
                    system: system.0,
                    command,
                }),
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
            derived_naming: SystemNaming::Key,
            swaps,
            contents: Vec::new(),
            origin: None,
            tick_hashes: entries
                .iter()
                .filter(|entry| entry.tick % interval == 0 || Some(entry.tick) == last)
                .map(|entry| (entry.tick, entry.hash))
                .collect(),
            dropped: sim.command_log().dropped(),
        }
    }

    /// Records the command log had dropped when the replay was recorded from
    /// it. Not zero means this is not the whole run: it cannot be written or
    /// verified. A replay read from a file always says zero.
    pub fn dropped_records(&self) -> u64 {
        self.dropped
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
        replay.commands.to_section(),
    ));
    if !replay.derived.is_empty() {
        let mut section = Section::new(REPLAY_DERIVED, options.codec, replay.derived.to_section());
        section.schema_version = replay.derived_naming.section_version();
        sections.push(section);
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
    sections.push(Section::new(
        names::REPLAY_HASHES,
        options.codec,
        replay.tick_hashes.to_section(),
    ));

    let mut header = Header::new(
        ContainerKind::Replay,
        &replay.identity.game_id,
        &replay.identity.game_version,
    );
    header.content_fingerprint = replay.identity.content_fingerprint;
    header.map_fingerprint = replay.identity.map_fingerprint;
    header.tick = replay.start_tick;
    header.seed = replay.seed;
    header.world_hash = replay.tick_hashes.last().map_or(0, |(_, hash)| hash);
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
    let commands = CommandLane::from_section(
        reader,
        names::REPLAY_COMMANDS,
        limits.max_section_len,
        limits.max_records,
    )?;
    let derived_naming = SystemNaming::of(header)?;
    let derived = if reader.has(REPLAY_DERIVED) {
        DerivedLane::from_section(
            reader,
            REPLAY_DERIVED,
            limits.max_section_len,
            // Both lanes share the record ceiling.
            limits.max_records.saturating_sub(commands.len() as u64),
        )?
    } else {
        DerivedLane::new()
    };
    let origin: Option<ReplayOrigin> = if reader.has(REPLAY_ORIGIN) {
        Some(reader.postcard(REPLAY_ORIGIN, limits.max_meta_len, None)?)
    } else {
        None
    };
    let swaps: Vec<ReplaySwap> = if reader.has(REPLAY_SWAPS) {
        // The declared length is held to what `max_swaps` records can take, so
        // that a longer list is refused before it is inflated.
        let max_len = limits
            .max_swaps
            .saturating_mul(MAX_SWAP_LEN)
            .saturating_add(MAX_VARINT_LEN);
        reader.postcard(
            REPLAY_SWAPS,
            max_len,
            Some(Count {
                max: limits.max_swaps,
                dump_values_each: VALUES_PER_COMMAND,
            }),
        )?
    } else {
        Vec::new()
    };
    let contents: Vec<ReplayContent> = if reader.has(REPLAY_CONTENT) {
        // Every content belongs to a swap and is embedded once, so there are
        // never more of them than swaps.
        reader.postcard(
            REPLAY_CONTENT,
            limits.max_section_len,
            Some(Count {
                max: limits.max_swaps,
                dump_values_each: VALUES_PER_COMMAND,
            }),
        )?
    } else {
        Vec::new()
    };
    let mut replay = Replay {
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
        derived_naming,
        swaps,
        contents,
        origin,
        tick_hashes: TickHashes::new(),
        dropped: 0,
    };
    if header.tick != replay.start_tick {
        return Err(SaveError::Replay(
            "the header's start tick differs from the replay's".into(),
        ));
    }
    // Everything else is checked before the hashes, the largest list of a long
    // run, are read: a file refused for another reason never holds them.
    check_replay(&replay, limits)?;
    replay.tick_hashes = read_hashes(reader, replay.start_tick, replay.end_tick, limits)?;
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

/// The hashes section, checked. A run has at most one hash a tick, so a longer
/// list is refused on the count it declares, before the section is inflated; a
/// dump pays for the records there too. The ticks of the records are then
/// checked as the section streams by, and only a list that passes is held.
fn read_hashes(
    reader: &SectionReader<'_>,
    start: u64,
    end: u64,
    limits: &Limits,
) -> Result<TickHashes, SaveError> {
    let head = reader.head(names::REPLAY_HASHES)?;
    let Some(count) = head.as_ref().and_then(|head| head.first_chunk()) else {
        // Too short to hold a record.
        return decode_hashes(
            reader.bytes(names::REPLAY_HASHES, PREFIX_LEN as u64)?,
            limits,
        );
    };
    let count = u64::from_le_bytes(*count);
    let most = limits.max_records.min(end.saturating_sub(start));
    if count > most {
        return Err(SaveError::limit("tick hashes", most, count));
    }
    reader.charge(count.saturating_mul(VALUES_PER_HASH))?;
    let len = count.saturating_mul(16).saturating_add(8);
    check_hash_records(reader, len, start, end)?;
    decode_hashes(reader.exact_bytes(names::REPLAY_HASHES, len)?, limits)
}

/// Holds every record of a hashes section of `len` bytes to the tick rule,
/// without keeping the section.
fn check_hash_records(
    reader: &SectionReader<'_>,
    len: u64,
    start: u64,
    end: u64,
) -> Result<(), SaveError> {
    let mut count_left = 8;
    let mut record = [0; 16];
    let mut filled = 0;
    let mut previous = None;
    reader.scan(names::REPLAY_HASHES, len, |mut piece| {
        let skipped = piece.len().min(count_left);
        count_left -= skipped;
        piece = &piece[skipped..];
        while !piece.is_empty() {
            let taken = piece.len().min(record.len() - filled);
            record[filled..filled + taken].copy_from_slice(&piece[..taken]);
            filled += taken;
            piece = &piece[taken..];
            if filled == record.len() {
                filled = 0;
                if let Some(tick) = record.first_chunk() {
                    let tick = u64::from_le_bytes(*tick);
                    check_hash_tick(tick, previous, start, end)?;
                    previous = Some(tick);
                }
            }
        }
        Ok(())
    })
}

/// A tick hash belongs to a tick of the run, after the one of the hash before.
fn check_hash_tick(
    tick: u64,
    previous: Option<u64>,
    start: u64,
    end: u64,
) -> Result<(), SaveError> {
    if tick < start || tick >= end || previous.is_some_and(|previous| previous >= tick) {
        return Err(SaveError::Replay(format!(
            "tick hash for tick {tick} is out of order or range"
        )));
    }
    Ok(())
}

/// The longest encoding of a `u64` count.
const MAX_VARINT_LEN: u64 = 10;
/// The longest encoding of a [`ReplaySwap`]: a tick and a fingerprint.
const MAX_SWAP_LEN: u64 = MAX_VARINT_LEN + 32;

fn decode_hashes(bytes: Vec<u8>, limits: &Limits) -> Result<TickHashes, SaveError> {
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
    Ok(TickHashes::from_section(bytes))
}

/// Checks one lane of the command log: each record fits the limits, and the
/// ticks are ordered and inside the replay.
fn check_lane<'a>(
    replay: &Replay,
    limits: &Limits,
    what: &str,
    commands: impl Iterator<Item = ReplayCommandRef<'a>>,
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
    if replay.swaps.len() as u64 > limits.max_swaps {
        return Err(SaveError::limit(
            "content swaps",
            limits.max_swaps,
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
    // Sets, not scans: both lists come from the file and may hold `max_swaps`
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
    if replay.dropped > 0 {
        return Err(SaveError::IncompleteCommandLog {
            dropped: replay.dropped,
        });
    }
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
        replay.derived.iter().map(|derived| derived.command),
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
    for (tick, _) in replay.tick_hashes.iter() {
        check_hash_tick(tick, previous_hash_tick, replay.start_tick, replay.end_tick)?;
        previous_hash_tick = Some(tick);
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
    /// The replay was recorded from a command log that had dropped records
    /// ([`Replay::dropped_records`]): it is not the whole run.
    #[error(
        "the replay was recorded from a command log that had dropped {dropped} record(s); it is not the whole run"
    )]
    Incomplete {
        /// Records the log had dropped.
        dropped: u64,
    },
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
/// For that the command log of `sim` is not bounded while the replay runs; its
/// limit is put back afterwards.
///
/// A replay recorded from a log that had dropped records is refused
/// ([`ReplayError::Incomplete`]).
///
/// A replay with content swaps needs a [`SwapSource`]: see [`verify_replay_with`].
/// Here it is refused as a command of kind `engine.content_swap` that cannot be
/// queued ([`ReplayError::Submit`], at the index of the swap).
pub fn verify_replay(sim: &mut Sim, replay: &Replay) -> Result<ReplayReport, ReplayError> {
    if replay.dropped > 0 {
        return Err(ReplayError::Incomplete {
            dropped: replay.dropped,
        });
    }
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
    if replay.dropped > 0 {
        return Err(ReplayError::Incomplete {
            dropped: replay.dropped,
        }
        .into());
    }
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
    // What the run executes is compared at the end: a bounded log would have
    // dropped part of it by then.
    let limit = sim.config().command_log_limit;
    sim.set_command_log_limit(None);
    let verified = run_and_compare(sim, replay, source);
    sim.set_command_log_limit(limit);
    verified
}

/// Plays `replay` on `sim`, which is at its start, and compares the two.
fn run_and_compare(
    sim: &mut Sim,
    replay: &Replay,
    source: &mut dyn SwapSource,
) -> Result<ReplayReport, SwapReplayError> {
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
    let mut next_command = LaneCursor::default();
    let mut next_hash = 0usize;
    let mut hashes_checked = 0u64;
    for tick in replay.start_tick..replay.end_tick {
        apply_swaps(sim, tick)?;
        while let Some((command, after)) = replay.commands.read(next_command) {
            if command.tick != tick {
                break;
            }
            sim.submit_record(&command.to_record())
                .map_err(|source| ReplayError::Submit {
                    index: next_command.index(),
                    source,
                })?;
            next_command = after;
        }
        let report = sim.step().map_err(ReplayError::from)?;
        if let Some((hash_tick, expected)) = replay.tick_hashes.get(next_hash)
            && hash_tick == tick
        {
            next_hash += 1;
            hashes_checked += 1;
            if expected != report.hash {
                return Err(ReplayError::Diverged {
                    tick,
                    expected,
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
    let log = sim.command_log();
    let external = || {
        log.sourced().filter_map(|(record, source)| {
            (!matches!(
                source,
                CommandSource::Internal { .. } | CommandSource::Engine
            ))
            .then_some(record)
        })
    };
    let internal = || {
        log.sourced().filter_map(|(record, source)| match source {
            CommandSource::Internal { system } => Some((system, record)),
            _ => None,
        })
    };
    let engine: Vec<_> = log
        .sourced()
        .filter(|(_, source)| *source == CommandSource::Engine)
        .map(|(record, _)| record)
        .collect();
    let ran = external().count();
    if ran != replay.commands.len() {
        return Err(ReplayError::CommandMismatch {
            index: ran.min(replay.commands.len()),
        }
        .into());
    }
    for (index, (ran, recorded)) in external().zip(&replay.commands).enumerate() {
        if !recorded.matches(ran) {
            return Err(ReplayError::CommandMismatch { index }.into());
        }
    }
    let offset = replay.commands.len();
    let ran = internal().count();
    if ran != replay.derived.len() {
        return Err(ReplayError::CommandMismatch {
            index: offset + ran.min(replay.derived.len()),
        }
        .into());
    }
    let asked_by = |system: SystemKey, recorded: u32| match replay.derived_naming {
        SystemNaming::Key => system.0 == recorded,
        SystemNaming::RegistrationIndex => sim
            .systems()
            .by_key(system)
            .is_some_and(|system| system.id() == recorded),
    };
    for (index, ((system, ran), recorded)) in internal().zip(&replay.derived).enumerate() {
        if !asked_by(system, recorded.system) || !recorded.command.matches(ran) {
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
