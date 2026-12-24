//! Harness of the save and replay containers (`parva_save`).
//!
//! An input is one mode byte followed by a body. The container is checksummed twice over (header
//! and every section), so plain mutation rarely gets past the first check; the mode says how the
//! body becomes a container:
//!
//! | bits of the mode | body |
//! |---|---|
//! | low two = 0 | the container as it is |
//! | low two = 1 | a container whose header and section checksums are recomputed first |
//! | low two = 2 | a description of a header and sections, written out by the real encoder |
//! | bit 2 | saves only: the header's world hash is made to match the tables |
//!
//! The description of mode 2 is, all integers little-endian: `tick u64`, `seed u64`,
//! `world_hash u64`, `save_schema u8`, `content_fingerprint u8` (repeated 32 times), then
//! sections until the input ends: `name_len u8`, name, `codec u8` (modulo 3), `schema_version u8`,
//! `len u16`, `len` bytes of payload (fewer if the input ends first).
//!
//! The readers run under small [`limits`], so that an allocation which ignores them stands out
//! under libFuzzer's memory ceilings.
//!
//! The game of the harness has content a run can swap ([`Tuning`]) and a system that derives a
//! command from it, so a replay can carry content swaps, an embedded bundle and derived commands.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use parva_save::{
    Codec, Container, ContainerKind, Expect, Header, Limits, LoadedSave, MigrationOp,
    MigrationStep, Replay, ReplayStart, SaveDoc, SaveIdentity, SaveOptions, Section, SimResume,
    TableRegistry, decode_replay, dump_json, encode_container, encode_replay, encode_sim,
    encode_snapshot, load_container, load_save,
    replay::{SwapSource, verify_replay_with},
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, Chosen, Command, ContentSwap, DayCalendar,
    DecideCtx, DecodeError, Denial, EVENT_NONE_OPTION, EffectSink, EventHandler, EventHandlers,
    EventHistory, EventHistoryTable, EventKind, FieldKind, Fx, HistoryEvery, HistoryTable, Issuer,
    KeyHalf, PayloadLayout, PendingChoice, PendingChoiceTable, Resource, RowId, RowTable, Schedule,
    Sim, SimBuilder, Snapshot, SystemError, SystemSpec, Table, World, chosen_layout, encode_chosen,
    row_columns, timeout_layout,
};

const MODE_RESEAL: u8 = 1;
const MODE_COMPOSE: u8 = 2;
const FIX_WORLD_HASH: u8 = 4;

/// Magic, version and header length in front of the header bytes.
const PREFIX_LEN: usize = 10;
/// Most sections a composed container gets.
const MAX_COMPOSED_SECTIONS: usize = 96;
/// Longest run a decoded replay is verified for; a longer one is only decoded.
const MAX_VERIFIED_TICKS: u64 = 32;
/// Ticks a loaded save is run for.
const TICKS_AFTER_LOAD: u32 = 4;

const SEED: u64 = 0x5EED;
const CONTENT: [u8; 32] = [7; 32];
const MAP: [u8; 32] = [9; 32];

const NOTE: EventKind = EventKind(21);
/// A kind whose payload and order key hold every kind of field there is.
const ORDER: EventKind = EventKind(22);

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    key: u32,
    #[relation]
    owner: CountryId,
    wealth: Fx,
    coastal: bool,
}

#[derive(Table)]
#[table(name = "agent", id = AgentId, kind = Dynamic)]
struct Agent {
    #[relation]
    home: ProvinceId,
    #[history(len = 4, every = "monthly")]
    gold: Fx,
    flags: u8,
    mood: i32,
    stamp: i64,
    building: u32,
}

/// Sets an agent's gold.
struct SetGold {
    agent: u64,
    amount: Fx,
}

fn agent_id(raw: u64) -> AgentId {
    AgentId::new((raw & 0xFFFF_FFFF) as u32, (raw >> 32) as u32)
}

impl Command for SetGold {
    const KIND: &'static str = "fuzz.set_gold";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.agent).write_fx(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(SetGold {
            agent: input.read_u64()?,
            amount: input.read_fx()?,
        })
    }

    fn validate(&self, view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        let agents = view
            .table::<AgentTable>()
            .ok_or_else(|| Denial::new("fuzz.no_agent_table"))?;
        if !agents.contains(agent_id(self.agent)) {
            return Err(Denial::new("fuzz.no_such_agent"));
        }
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let agents = ctx
            .table_mut::<AgentTable>()
            .map_err(|_| Denial::new("fuzz.no_agent_table"))?;
        if agents.set_gold(agent_id(self.agent), self.amount) {
            Ok(())
        } else {
            Err(Denial::new("fuzz.no_such_agent"))
        }
    }
}

/// The content a swap of the harness game changes.
struct Tuning {
    bonus: u8,
}

impl Resource for Tuning {
    const NAME: &'static str = "fuzz.tuning";

    fn fingerprint(&self) -> [u8; 32] {
        [self.bonus; 32]
    }
}

/// Every third tick asks for the first agent's gold to be set to the tuned amount: a command the
/// simulation derives, whose payload says which content was in force.
fn tune(ctx: &DecideCtx<'_>, out: &mut EffectSink) -> Result<(), SystemError> {
    if ctx.tick() % 3 == 2 {
        let bonus = ctx.resource::<Tuning>()?.bonus;
        out.command(
            Issuer(3),
            SetGold {
                agent: raw(0, 0),
                amount: Fx::from_int(i64::from(bonus)),
            },
        );
    }
    Ok(())
}

fn swap_of(fingerprint: [u8; 32], bonus: u8) -> ContentSwap {
    ContentSwap::new(fingerprint).with_resource(Arc::new(Tuning { bonus }))
}

/// Rebuilds a swapped content: from the embedded bundle (its first byte is the tuned amount),
/// else from the fingerprint, as a host which has that content cached would.
struct Rebuild;

impl SwapSource for Rebuild {
    fn swap(
        &mut self,
        fingerprint: &[u8; 32],
        bundle: Option<&[u8]>,
    ) -> Result<ContentSwap, String> {
        Ok(match bundle {
            Some(bytes) => {
                let bonus = *bytes.first().ok_or("an empty bundle")?;
                swap_of(Tuning { bonus }.fingerprint(), bonus)
            }
            None => swap_of(*fingerprint, fingerprint[0]),
        })
    }
}

fn noop(_: &mut ApplyCtx<'_>, _: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

fn handlers(scope_tables: &[&'static str]) -> Vec<EventHandler> {
    let order = PayloadLayout::plain(vec![
        FieldKind::Content("building"),
        FieldKind::RowSlot(RowTable::Fixed("province")),
        FieldKind::RowRaw(RowTable::Fixed("country")),
        FieldKind::U8,
        FieldKind::U16,
        FieldKind::U32,
        FieldKind::U64,
        FieldKind::I32,
        FieldKind::I64,
        FieldKind::Bool,
        FieldKind::Fx,
        FieldKind::Bytes,
    ])
    .with_order_key(KeyHalf::Content("building"), KeyHalf::Row("province"));
    let note = PayloadLayout::plain(vec![FieldKind::U32, FieldKind::Fx]);
    [
        (
            EventKind::CHOICE_CHOSEN,
            "chosen",
            chosen_layout("event", scope_tables.to_vec()),
        ),
        (EventKind::CHOICE_TIMEOUT, "timeout", timeout_layout()),
        (NOTE, "note", note),
        (ORDER, "order", order),
    ]
    .into_iter()
    .map(|(kind, name, layout)| {
        EventHandler::new(kind, name, Access::new(), noop).with_payload(layout)
    })
    .collect()
}

/// The registry of a game whose content has `events` and `buildings` in this order, and `options`
/// in this order in every event. Without `options` it saves no option id table, as games did
/// before there was one.
fn registry_for(
    events: &[&str],
    scope_tables: &[&'static str],
    buildings: &[&str],
    options: Option<&[&str]>,
) -> TableRegistry {
    let owned = |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| (*id).to_owned()).collect() };
    let mut declared = EventHandlers::new();
    for handler in handlers(scope_tables) {
        declared.add(handler).unwrap();
    }
    for column in row_columns("event", scope_tables.to_vec()) {
        declared.declare_row_column(column).unwrap();
    }
    let mut registry = TableRegistry::new();
    registry
        .register::<CountryTable>()
        .unwrap()
        .register::<ProvinceTable>()
        .unwrap()
        .register::<AgentTable>()
        .unwrap()
        .register::<EventHistoryTable>()
        .unwrap()
        .register::<PendingChoiceTable>()
        .unwrap()
        .set_content_ids("event", owned(events), BTreeMap::new())
        .unwrap()
        .set_content_ids("building", owned(buildings), BTreeMap::new())
        .unwrap()
        .declare_content_ref("agent", "building", "building")
        .unwrap()
        .declare_event_payloads(&declared)
        .unwrap();
    if let Some(options) = options {
        registry
            .set_option_ids("event", vec![owned(options); events.len()])
            .unwrap();
    }
    registry
}

/// The game the seeds are saved by.
static CURRENT: LazyLock<TableRegistry> = LazyLock::new(|| {
    registry_for(
        &["fire", "flood"],
        &["country", "province"],
        &["farm", "mine", "port"],
        Some(&["a", "b"]),
    )
});

/// The same game before it gave option ids, for the save that has no table of them.
static UNLABELLED: LazyLock<TableRegistry> = LazyLock::new(|| {
    registry_for(
        &["fire", "flood"],
        &["country", "province"],
        &["farm", "mine", "port"],
        None,
    )
});

/// The same game after its content changed order: a load remaps the references.
static REORDERED: LazyLock<TableRegistry> = LazyLock::new(|| {
    registry_for(
        &["flood", "fire"],
        &["province", "country"],
        &["port", "farm", "mine"],
        Some(&["b", "a"]),
    )
});

/// The next version of the game: new content order and a migration that moves rows.
static MIGRATED: LazyLock<TableRegistry> = LazyLock::new(|| {
    let mut registry = registry_for(
        &["flood", "fire"],
        &["province", "country"],
        &["port", "farm", "mine"],
        Some(&["b", "a"]),
    );
    let step = MigrationStep {
        from: 1,
        to: 2,
        ops: vec![
            MigrationOp::RemapRows {
                table: "country".into(),
                key_column: "key".into(),
                keys: vec![3, 1, 2],
            },
            MigrationOp::RemapRows {
                table: "province".into(),
                key_column: "key".into(),
                keys: vec![20, 30, 10],
            },
            MigrationOp::AcceptFingerprints {
                content: vec![CONTENT],
                map: vec![MAP],
            },
        ],
    };
    registry
        .set_save_schema(2)
        .unwrap()
        .add_migration(step)
        .unwrap();
    registry
});

/// The ceilings the readers under test run with.
pub fn limits() -> Limits {
    Limits {
        max_file_len: 1 << 20,
        max_header_len: 1 << 14,
        max_sections: 256,
        max_stored_section_len: 1 << 18,
        max_section_len: 1 << 18,
        max_total_len: 1 << 20,
        max_rows: 1 << 12,
        max_events: 1 << 10,
        max_event_seq: 1 << 32,
        max_records: 1 << 10,
        max_payload_len: 1 << 12,
        max_meta_len: 1 << 14,
        max_dump_cells: 1 << 16,
        ..Limits::default()
    }
}

// --- input to container ----------------------------------------------------------------------

/// Recomputes the header checksum, then every section checksum, leaving anything that does not
/// add up as it is.
fn reseal(input: &[u8], kind: ContainerKind) -> Vec<u8> {
    let mut bytes = input.to_vec();
    if let Some(&[a, b, c, d]) = bytes.get(6..PREFIX_LEN) {
        let end = PREFIX_LEN.saturating_add(u32::from_le_bytes([a, b, c, d]) as usize);
        if bytes.len() >= end.saturating_add(4) {
            let crc = crc32fast::hash(&bytes[..end]);
            bytes[end..end + 4].copy_from_slice(&crc.to_le_bytes());
        }
    }
    let limits = limits();
    let Ok((mut header, body_start)) = Header::read(&mut bytes.as_slice(), kind, &limits) else {
        return bytes;
    };
    for entry in &mut header.sections {
        let stored = usize::try_from(entry.offset)
            .ok()
            .zip(usize::try_from(entry.stored_len).ok())
            .and_then(|(start, len)| bytes.get(start..start.checked_add(len)?));
        if let Some(stored) = stored {
            entry.crc32 = crc32fast::hash(stored);
        }
    }
    replace_header(&mut bytes, &header, body_start);
    bytes
}

/// Writes `header` over the one in `bytes`, if it takes the same room.
fn replace_header(bytes: &mut [u8], header: &Header, body_start: u64) {
    if let Ok(prefix) = header.encode(&limits())
        && prefix.len() as u64 == body_start
    {
        bytes[..prefix.len()].copy_from_slice(&prefix);
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> &'a [u8] {
        let (head, tail) = self.0.split_at(len.min(self.0.len()));
        self.0 = tail;
        head
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N).try_into().ok()
    }

    fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|bytes| bytes[0])
    }
}

/// Writes the container a description (mode 2) names, or nothing if the encoder refuses it.
fn compose(body: &[u8], kind: ContainerKind) -> Option<Vec<u8>> {
    let mut input = Input(body);
    let mut header = Header::new(kind, "fuzz", "0.1.0");
    header.tick = u64::from_le_bytes(input.array()?);
    header.seed = u64::from_le_bytes(input.array()?);
    header.world_hash = u64::from_le_bytes(input.array()?);
    header.save_schema = u32::from(input.u8()?.max(1));
    header.content_fingerprint = [input.u8()?; 32];
    header.map_fingerprint = MAP;
    let mut sections = Vec::new();
    while sections.len() < MAX_COMPOSED_SECTIONS {
        let Some(name_len) = input.u8() else { break };
        let name = String::from_utf8_lossy(input.take(usize::from(name_len))).into_owned();
        let codec = match input.u8().unwrap_or(0) % 3 {
            0 => Codec::Raw,
            1 => Codec::Zstd,
            _ => Codec::Lz4,
        };
        let schema_version = u16::from(input.u8().unwrap_or(1));
        let len = u16::from_le_bytes(input.array().unwrap_or_default());
        let mut section = Section::new(name, codec, input.take(usize::from(len)).to_vec());
        section.schema_version = schema_version;
        sections.push(section);
    }
    encode_container(header, sections, &limits()).ok()
}

/// The reverse of [`compose`], for seeding: a real container written as a description.
fn describe(bytes: &[u8], kind: ContainerKind) -> Vec<u8> {
    let container = Container::parse(bytes.to_vec(), kind, &limits()).unwrap();
    let header = container.header();
    let mut out = Vec::new();
    out.extend_from_slice(&header.tick.to_le_bytes());
    out.extend_from_slice(&header.seed.to_le_bytes());
    out.extend_from_slice(&header.world_hash.to_le_bytes());
    out.push(u8::try_from(header.save_schema).unwrap());
    out.push(header.content_fingerprint[0]);
    for entry in &header.sections {
        let raw = container.reader().bytes(&entry.name, u64::MAX).unwrap();
        out.push(u8::try_from(entry.name.len()).unwrap());
        out.extend_from_slice(entry.name.as_bytes());
        out.push(entry.codec.to_byte());
        out.push(u8::try_from(entry.schema_version).unwrap());
        out.extend_from_slice(&u16::try_from(raw.len()).unwrap().to_le_bytes());
        out.extend_from_slice(&raw);
    }
    out
}

fn container_bytes(data: &[u8], kind: ContainerKind) -> Option<(u8, Vec<u8>)> {
    let (&mode, body) = data.split_first()?;
    let bytes = match mode & 3 {
        MODE_RESEAL => reseal(body, kind),
        MODE_COMPOSE => compose(body, kind)?,
        _ => body.to_vec(),
    };
    Some((mode, bytes))
}

fn input(mode: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![mode];
    out.extend_from_slice(body);
    out
}

// --- saves -----------------------------------------------------------------------------------

/// Which of the games opened the input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SaveOutcome {
    /// Loaded by the game the seeds are saved by.
    pub current: bool,
    /// Loaded after a change of content order.
    pub reordered: bool,
    /// Loaded through the migration.
    pub migrated: bool,
}

/// Sets the header's world hash to the hash of the tables the save holds, when they can be read.
fn fix_world_hash(mut bytes: Vec<u8>) -> Vec<u8> {
    let Ok(container) = Container::parse(bytes.clone(), ContainerKind::Save, &limits()) else {
        return bytes;
    };
    let Ok(hash) = SaveDoc::read(&container).and_then(|doc| doc.world_hash()) else {
        return bytes;
    };
    let mut header = container.header().clone();
    header.world_hash = hash;
    let Ok((_, body_start)) = Header::read(&mut bytes.as_slice(), ContainerKind::Save, &limits())
    else {
        return bytes;
    };
    replace_header(&mut bytes, &header, body_start);
    bytes
}

/// A save that loaded must be a world that can be saved and loaded again, unchanged.
fn check_loaded(loaded: &LoadedSave, registry: &TableRegistry) {
    let hash = loaded.world.hash();
    assert_eq!(
        hash,
        loaded.world.hash_from_scratch(),
        "the cached world hash is stale"
    );
    assert_eq!(hash, loaded.header.world_hash, "loaded past its world hash");
    let identity = SaveIdentity {
        game_id: loaded.header.game_id.clone(),
        game_version: loaded.header.game_version.clone(),
        content_fingerprint: loaded.header.content_fingerprint,
        map_fingerprint: loaded.header.map_fingerprint,
    };
    let written = encode_snapshot(
        &loaded.world.snapshot(),
        &loaded.resume,
        &identity,
        registry,
        &SaveOptions::default(),
    )
    .expect("a loaded save can be written again");
    let again = load_save(written, registry, &Expect::default(), &Limits::default())
        .expect("what was written loads");
    assert_eq!(
        again.world.hash(),
        hash,
        "a save round trip changed the world"
    );
    assert_eq!(
        again.resume, loaded.resume,
        "a save round trip changed the resume state"
    );
}

/// Whatever the loader accepts, the simulation must be able to run: a tick may fail, not panic.
fn run_on(loaded: LoadedSave) {
    let Some(mut sim) = simulation(loaded.resume.seed, loaded.world) else {
        return;
    };
    loaded.resume.apply_to(&mut sim);
    for _ in 0..TICKS_AFTER_LOAD {
        if sim.step().is_err() {
            break;
        }
    }
}

/// Reads `data` as a save through every reader: header, loader, migration, document and dump.
pub fn run_save(data: &[u8]) -> SaveOutcome {
    let mut outcome = SaveOutcome::default();
    let Some((mode, mut bytes)) = container_bytes(data, ContainerKind::Save) else {
        return outcome;
    };
    if mode & FIX_WORLD_HASH != 0 {
        bytes = fix_world_hash(bytes);
    }
    let limits = limits();
    let _ = Header::read(&mut bytes.as_slice(), ContainerKind::Save, &limits);
    let _ = dump_json(bytes.clone(), &limits);
    let Ok(container) = Container::parse(bytes, ContainerKind::Save, &limits) else {
        return outcome;
    };
    if let Ok(doc) = SaveDoc::read(&container) {
        let _ = doc.world_hash();
        let _ = doc.column_roots();
        for table in doc.tables.values() {
            for column in table.columns() {
                let _ = table.values(column.name());
            }
        }
    }
    // The game the seeds are saved by knows its content, so it says so: only then are the indices
    // of a save without id tables taken as written. The reordered game expects nothing, and the
    // migrated one expects other content than the save names.
    let own_content = Expect {
        game_id: None,
        content_fingerprint: Some(CONTENT),
        map_fingerprint: Some(MAP),
    };
    if let Ok(loaded) = load_container(&container, &CURRENT, &own_content) {
        check_loaded(&loaded, &CURRENT);
        outcome.current = true;
        run_on(loaded);
    }
    if let Ok(loaded) = load_container(&container, &REORDERED, &Expect::default()) {
        check_loaded(&loaded, &REORDERED);
        outcome.reordered = true;
    }
    let expect = Expect {
        game_id: None,
        content_fingerprint: Some([8; 32]),
        map_fingerprint: Some(MAP),
    };
    if let Ok(loaded) = load_container(&container, &MIGRATED, &expect) {
        check_loaded(&loaded, &MIGRATED);
        outcome.migrated = true;
    }
    outcome
}

/// A packed raw id: generation in the high half, slot in the low one.
fn raw(slot: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(slot)
}

/// A small world with a free slot, history rings, the engine's event tables and a queue that
/// holds every kind of event.
fn world() -> World {
    let mut countries = CountryTable::new();
    for key in [1, 2, 3] {
        countries.insert(Country { key }).unwrap();
    }
    let mut provinces = ProvinceTable::new();
    for (row, key) in [10, 20, 30].into_iter().enumerate() {
        provinces
            .insert(Province {
                key,
                owner: CountryId::new(row as u32, 0),
                wealth: Fx::from_int(i64::from(key)),
                coastal: row == 1,
            })
            .unwrap();
    }
    let mut agents = AgentTable::new();
    let ids: Vec<AgentId> = (0..24u32)
        .map(|n| {
            agents
                .insert(Agent {
                    home: ProvinceId::new(n % 3, 0),
                    gold: Fx::from_int(i64::from(n)),
                    flags: n as u8,
                    mood: -(n as i32),
                    stamp: i64::from(n) * 1000,
                    building: n % 3,
                })
                .unwrap()
        })
        .collect();
    agents.sample_history(HistoryEvery::Monthly);
    agents.remove(ids[5]).unwrap();
    let mut history = EventHistoryTable::new();
    let mut fired = |def, scope, option| {
        history
            .insert(EventHistory {
                seq: 0,
                tick: 0,
                def,
                scope,
                option,
            })
            .unwrap()
    };
    let _fire = fired(0, raw(2, 0), EVENT_NONE_OPTION);
    let flood = fired(1, raw(0, 0), 1);
    let mut pending = PendingChoiceTable::new();
    let open = pending
        .insert(PendingChoice {
            owner: 1,
            def: 1,
            scope: raw(1, 0),
            history: flood,
            options: 0b11,
            deadline: 100,
            default_option: 0,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(provinces).unwrap();
    world.insert(agents).unwrap();
    world.insert(history).unwrap();
    world.insert(pending).unwrap();
    let chosen = encode_chosen(Chosen {
        def: 0,
        scope: raw(1, 0),
        history: flood.to_raw(),
        option: 0,
    });
    world.schedule_event(50, 0, EventKind::CHOICE_CHOSEN, chosen);
    world.schedule_event(
        60,
        open.to_raw(),
        EventKind::CHOICE_TIMEOUT,
        open.to_raw().to_le_bytes().to_vec(),
    );
    let mut note = 7u32.to_le_bytes().to_vec();
    note.extend_from_slice(&5i64.to_le_bytes());
    world.schedule_event(70, 3, NOTE, note);
    let mut order = CanonWriter::new_vec();
    order
        .write_u32(2)
        .write_u32(1)
        .write_u64(raw(2, 0))
        .write_u8(1)
        .write_u16(2)
        .write_u32(3)
        .write_u64(4)
        .write_i32(-5)
        .write_i64(-6)
        .write_bool(true)
        .write_fx(Fx::ONE)
        .write_bytes_prefixed(b"payload");
    world.schedule_event(80, raw(0, 1), ORDER, order.into_inner());
    world
}

fn identity() -> SaveIdentity {
    SaveIdentity {
        game_id: "fuzz".into(),
        game_version: "0.1.0".into(),
        content_fingerprint: CONTENT,
        map_fingerprint: MAP,
    }
}

fn simulation(seed: u64, world: World) -> Option<Sim> {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar)).seed(seed);
    builder.resource(Arc::new(Tuning { bonus: 1 })).ok()?;
    builder
        .add_system(SystemSpec::decide(
            "tune",
            Schedule::daily(),
            Access::new().resource::<Tuning>(),
            tune,
        ))
        .ok()?;
    for handler in handlers(&["country", "province"]) {
        builder.add_event_handler(handler).ok()?;
    }
    builder.register_command::<SetGold>().ok()?;
    builder.build(world).ok()
}

fn save_bytes(codec: Codec, registry: &TableRegistry) -> Vec<u8> {
    let options = SaveOptions {
        codec,
        ..SaveOptions::default()
    };
    let resume = SimResume {
        seed: SEED,
        applied_seqs: vec![(Issuer(1), 4), (Issuer(7), 2)],
    };
    encode_snapshot(
        &world().snapshot(),
        &resume,
        &identity(),
        registry,
        &options,
    )
    .unwrap()
}

/// Valid inputs of the save target, one per mode and codec.
pub fn save_seeds() -> Vec<(&'static str, Vec<u8>)> {
    let zstd = save_bytes(Codec::Zstd, &CURRENT);
    let lz4 = save_bytes(Codec::Lz4, &CURRENT);
    vec![
        ("seed-zstd", input(0, &zstd)),
        ("seed-lz4-reseal", input(MODE_RESEAL | FIX_WORLD_HASH, &lz4)),
        (
            "seed-described",
            input(
                MODE_COMPOSE | FIX_WORLD_HASH,
                &describe(&zstd, ContainerKind::Save),
            ),
        ),
    ]
}

/// A save without an option id table: the game it was made for loads it, a game whose content
/// lists things differently refuses it.
pub fn save_rejects() -> Vec<(&'static str, Vec<u8>)> {
    let bytes = save_bytes(Codec::Zstd, &UNLABELLED);
    vec![(
        "reject-no-option-ids",
        input(MODE_RESEAL | FIX_WORLD_HASH, &bytes),
    )]
}

// --- replays ---------------------------------------------------------------------------------

/// How far a replay input got.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayOutcome {
    /// The container decoded into a replay.
    pub decoded: bool,
    /// The replay was played and reproduced its hashes.
    pub verified: bool,
}

/// The simulation a replay starts from, as a host would build it.
fn start_of(replay: &Replay) -> Option<Sim> {
    match &replay.start {
        ReplayStart::Scenario { .. } => simulation(replay.seed, world()),
        ReplayStart::Save(bytes) => {
            let loaded = load_save(bytes.clone(), &CURRENT, &Expect::default(), &limits()).ok()?;
            let mut sim = simulation(replay.seed, loaded.world)?;
            loaded.resume.apply_to(&mut sim);
            Some(sim)
        }
    }
}

/// The replay `data` holds, when the reader takes it.
pub fn open_replay(data: &[u8]) -> Option<Replay> {
    let (_, bytes) = container_bytes(data, ContainerKind::Replay)?;
    decode_replay(bytes, &limits()).ok()
}

/// Decodes `data` as a replay, dumps it, writes it back and, when it is short, plays it.
pub fn run_replay(data: &[u8]) -> ReplayOutcome {
    let mut outcome = ReplayOutcome::default();
    let Some((_, bytes)) = container_bytes(data, ContainerKind::Replay) else {
        return outcome;
    };
    let limits = limits();
    let _ = dump_json(bytes.clone(), &limits);
    let Ok(replay) = decode_replay(bytes, &limits) else {
        return outcome;
    };
    outcome.decoded = true;
    let written =
        encode_replay(&replay, &SaveOptions::default()).expect("a decoded replay can be written");
    let again = decode_replay(written, &Limits::default()).expect("what was written decodes");
    assert!(again == replay, "a replay round trip changed it");
    if replay.end_tick.saturating_sub(replay.start_tick) <= MAX_VERIFIED_TICKS
        && let Some(mut sim) = start_of(&replay)
    {
        outcome.verified = verify_replay_with(&mut sim, &replay, &mut Rebuild).is_ok();
    }
    outcome
}

/// A recording of a few ticks from `start`, with commands from outside and derived ones. With
/// `swaps` the content changes twice on the way and once more on the boundary the run ends at; the
/// first content is embedded, the second is left to the cache.
fn record(start: ReplayStart, swaps: bool) -> Vec<u8> {
    let mut sim = simulation(SEED, world()).unwrap();
    let change = |sim: &mut Sim, bonus: u8| {
        sim.apply_content_swap(swap_of(Tuning { bonus }.fingerprint(), bonus))
            .unwrap();
    };
    for tick in 0..8 {
        if swaps && tick == 2 {
            change(&mut sim, 4);
        }
        if swaps && tick == 5 {
            change(&mut sim, 9);
        }
        if tick % 3 == 1 {
            let command = SetGold {
                agent: raw(tick, 0),
                amount: Fx::from_int(i64::from(tick)),
            };
            sim.submit(Issuer(1), u64::from(tick) + 1, command).unwrap();
        }
        sim.step().unwrap();
    }
    if swaps {
        change(&mut sim, 4);
    }
    let mut replay = Replay::record(&sim, identity(), start, 0, 1).with_origin("fuzz", Some("dev"));
    if swaps {
        assert!(replay.embed_content(Tuning { bonus: 4 }.fingerprint(), vec![4]));
    }
    encode_replay(&replay, &SaveOptions::default()).unwrap()
}

/// Valid inputs of the replay target.
pub fn replay_seeds() -> Vec<(&'static str, Vec<u8>)> {
    let scenario = record(ReplayStart::Scenario { id: "fuzz".into() }, false);
    let swapped = record(ReplayStart::Scenario { id: "fuzz".into() }, true);
    let sim = simulation(SEED, world()).unwrap();
    let start = encode_sim(&sim, &identity(), &CURRENT, &SaveOptions::default()).unwrap();
    let from_save = record(ReplayStart::Save(start), false);
    vec![
        ("seed-scenario", input(0, &scenario)),
        ("seed-save-reseal", input(MODE_RESEAL, &from_save)),
        (
            "seed-described",
            input(MODE_COMPOSE, &describe(&scenario, ContainerKind::Replay)),
        ),
        ("seed-swaps-reseal", input(MODE_RESEAL, &swapped)),
        (
            "seed-swaps-described",
            input(MODE_COMPOSE, &describe(&swapped, ContainerKind::Replay)),
        ),
    ]
}
