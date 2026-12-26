//! Commands waiting in the queue of a save follow moved rows and changed
//! content, through the payload layouts their types declared
//! (`TableRegistry::declare_command_payloads`); what cannot be carried over
//! refuses the load and is never dropped.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_save::{
    Expect, Limits, LoadedSave, MigrationOp, MigrationStep, SaveError, SaveOptions, SimResume,
    TableRegistry, encode_snapshot, load_save,
};
use parva_sim::{
    Access, ApplyCtx, ByteReader, CanonWriter, ChooseOption, Command, CommandOutcome,
    CommandRegistry, DayCalendar, DecodeError, Denial, EventHandler, EventHandlers, EventHistory,
    EventHistoryTable, EventKind, FieldKind, Fx, InternalEnvelope, Issuer, PayloadLayout,
    PayloadSchema, PendingChoice, PendingChoiceId, PendingChoiceTable, RefMapper, RowTable, Sim,
    SimBuilder, Snapshot, SystemError, Table, World, row_columns,
};

use common::identity;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    key: u32,
}

#[derive(Table)]
#[table(name = "army", id = ArmyId, kind = Static)]
struct Army {
    key: u32,
}

/// An order to an army on behalf of a country: two rows and a plain value.
struct Order {
    army: u64,
    country: u64,
    amount: Fx,
}

/// A command that holds a content index.
struct Naming {
    event: u32,
}

/// A command that declared nothing about its payload.
struct Silent;

macro_rules! inert {
    () => {
        fn validate(&self, _: &Snapshot, _: Issuer) -> Result<(), Denial> {
            Ok(())
        }

        fn apply(&self, _: &mut ApplyCtx<'_>) -> Result<(), Denial> {
            Ok(())
        }
    };
}

impl Command for Order {
    const KIND: &'static str = "test.order";
    const PAYLOAD: PayloadSchema = PayloadSchema::Declared(PayloadLayout::from_static(&[
        FieldKind::RowRaw(RowTable::Fixed("army")),
        FieldKind::RowRaw(RowTable::Fixed("country")),
        FieldKind::Fx,
    ]));

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.army)
            .write_u64(self.country)
            .write_fx(self.amount);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Order {
            army: input.read_u64()?,
            country: input.read_u64()?,
            amount: input.read_fx()?,
        })
    }

    inert!();
}

impl Command for Naming {
    const KIND: &'static str = "test.naming";
    const PAYLOAD: PayloadSchema =
        PayloadSchema::Declared(PayloadLayout::from_static(&[FieldKind::Content("event")]));

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.event);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Naming {
            event: input.read_u32()?,
        })
    }

    inert!();
}

impl Command for Silent {
    const KIND: &'static str = "test.silent";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u8(1);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        input.read_u8()?;
        Ok(Silent)
    }

    inert!();
}

/// Set in the issuer of a second controller of a country.
const FLAG: u32 = 1 << 31;

/// An issuer speaks for the country whose slot is one less than it.
fn issuer_rows(issuer: Issuer, mapper: &mut dyn RefMapper) -> Result<Issuer, String> {
    let Some(row) = (issuer.0 & !FLAG).checked_sub(1) else {
        return Ok(issuer);
    };
    Ok(Issuer(
        (mapper.row("country", row)? + 1) | (issuer.0 & FLAG),
    ))
}

/// The rows and the content a game has.
#[derive(Clone, Copy)]
struct Setup {
    countries: [u32; 3],
    armies: [u32; 2],
    /// The event ids in index order, with their options in order.
    events: &'static [(&'static str, &'static [&'static str])],
}

const OLD: Setup = Setup {
    countries: [1, 2, 3],
    armies: [10, 20],
    events: &[("fire", &["a", "b", "c"]), ("flood", &["x", "y"])],
};
const MOVED_ROWS: Setup = Setup {
    countries: [3, 1, 2],
    armies: [20, 10],
    ..OLD
};
/// The events swapped, and the options of `fire` turned around.
const TURNED: Setup = Setup {
    events: &[("flood", &["x", "y"]), ("fire", &["c", "b", "a"])],
    ..OLD
};
const WITHOUT_OPTION_A: Setup = Setup {
    events: &[("fire", &["b", "c"]), ("flood", &["x", "y"])],
    ..OLD
};
const WITHOUT_FLOOD: Setup = Setup {
    events: &[("fire", &["a", "b", "c"])],
    ..OLD
};

impl Setup {
    fn index_of(&self, event: &str) -> u32 {
        self.events.iter().position(|(id, _)| *id == event).unwrap() as u32
    }

    fn option(&self, event: &str, option: &str) -> u16 {
        let (_, options) = self.events[self.index_of(event) as usize];
        options.iter().position(|id| *id == option).unwrap() as u16
    }

    fn country(&self, key: u32) -> u32 {
        self.countries.iter().position(|k| *k == key).unwrap() as u32
    }

    fn army(&self, key: u32) -> u32 {
        self.armies.iter().position(|k| *k == key).unwrap() as u32
    }

    fn reorder(&self) -> MigrationStep {
        let keys = |keys: &[u32]| keys.iter().map(|key| u64::from(*key)).collect();
        MigrationStep {
            from: 1,
            to: 2,
            ops: vec![
                MigrationOp::RemapRows {
                    table: "country".into(),
                    key_column: "key".into(),
                    keys: keys(&self.countries),
                },
                MigrationOp::RemapRows {
                    table: "army".into(),
                    key_column: "key".into(),
                    keys: keys(&self.armies),
                },
            ],
        }
    }
}

fn commands() -> CommandRegistry {
    let mut commands = CommandRegistry::new();
    commands.register::<Order>().unwrap();
    commands.register::<Naming>().unwrap();
    commands.register::<Silent>().unwrap();
    commands.register::<ChooseOption>().unwrap();
    commands
}

/// The registry of a game with `setup`; `declared: false` says nothing about
/// command payloads.
fn registry_with(setup: &Setup, step: Option<MigrationStep>, declared: bool) -> TableRegistry {
    let mut registry = TableRegistry::new();
    registry
        .register::<CountryTable>()
        .unwrap()
        .register::<ArmyTable>()
        .unwrap()
        .register::<EventHistoryTable>()
        .unwrap()
        .register::<PendingChoiceTable>()
        .unwrap();
    let mut handlers = EventHandlers::new();
    for column in row_columns("event", vec!["country"; setup.events.len()]) {
        handlers.declare_row_column(column).unwrap();
    }
    registry
        .set_content_ids(
            "event",
            setup
                .events
                .iter()
                .map(|(id, _)| (*id).to_owned())
                .collect(),
            BTreeMap::new(),
        )
        .unwrap()
        .set_option_ids(
            "event",
            setup
                .events
                .iter()
                .map(|(_, options)| options.iter().map(|id| (*id).to_owned()).collect())
                .collect(),
        )
        .unwrap()
        .declare_event_payloads(&handlers)
        .unwrap();
    if declared {
        registry
            .declare_command_payloads(&commands(), issuer_rows)
            .unwrap();
    }
    if let Some(step) = step {
        registry
            .set_save_schema(2)
            .unwrap()
            .add_migration(step)
            .unwrap();
    }
    registry
}

fn registry(setup: &Setup, step: Option<MigrationStep>) -> TableRegistry {
    registry_with(setup, step, true)
}

/// A packed raw id: generation in the high half, slot in the low one.
fn raw(slot: u32, generation: u32) -> u64 {
    (u64::from(generation) << 32) | u64::from(slot)
}

fn envelope<C: Command>(command: &C, issuer: u32) -> InternalEnvelope {
    let mut payload = CanonWriter::new_vec();
    command.encode(&mut payload);
    InternalEnvelope {
        issuer: Issuer(issuer),
        system: 0,
        overflow: false,
        kind: C::KIND.to_owned(),
        payload: payload.into_inner(),
    }
}

/// A world of `setup` with one open choice of `fire`, owned by the country with
/// key 2, and the commands of `queued`, which is told the choice.
fn world(setup: &Setup, queued: impl FnOnce(PendingChoiceId) -> Vec<InternalEnvelope>) -> World {
    world_owned_by(setup, setup.country(2) + 1, queued)
}

/// As [`world`], the open choice owned by the issuer `owner`.
fn world_owned_by(
    setup: &Setup,
    owner: u32,
    queued: impl FnOnce(PendingChoiceId) -> Vec<InternalEnvelope>,
) -> World {
    let mut countries = CountryTable::new();
    for key in setup.countries {
        countries.insert(Country { key }).unwrap();
    }
    let mut armies = ArmyTable::new();
    for key in setup.armies {
        armies.insert(Army { key }).unwrap();
    }
    let fire = setup.index_of("fire");
    let mut history = EventHistoryTable::new();
    let fired = history
        .insert(EventHistory {
            seq: 0,
            tick: 5,
            def: fire,
            scope: raw(setup.country(2), 0),
            option: u32::MAX,
        })
        .unwrap();
    let mut pending = PendingChoiceTable::new();
    let choice = pending
        .insert(PendingChoice {
            owner,
            def: fire,
            scope: raw(setup.country(2), 0),
            history: fired,
            // `b` and `c` of `OLD`: what names `a` is a queued command.
            options: 0b110,
            deadline: 100,
            default_option: 1,
        })
        .unwrap();
    let mut world = World::new();
    world.insert(countries).unwrap();
    world.insert(armies).unwrap();
    world.insert(history).unwrap();
    world.insert(pending).unwrap();
    for (position, envelope) in queued(choice).into_iter().enumerate() {
        world.schedule_event(
            50,
            position as u64,
            EventKind::INTERNAL_COMMAND,
            envelope.encode(),
        );
    }
    world
}

fn queue(world: &World) -> Vec<InternalEnvelope> {
    world
        .events()
        .iter()
        .filter(|event| event.kind == EventKind::INTERNAL_COMMAND)
        .map(|event| InternalEnvelope::decode(event.payload).unwrap())
        .collect()
}

fn try_save(world: &World, registry: &TableRegistry) -> Result<Vec<u8>, SaveError> {
    encode_snapshot(
        &world.snapshot(),
        &SimResume::default(),
        &identity(),
        registry,
        &SaveOptions::default(),
    )
}

fn save(world: &World) -> Vec<u8> {
    try_save(world, &registry(&OLD, None)).unwrap()
}

fn load(bytes: Vec<u8>, registry: &TableRegistry) -> Result<LoadedSave, SaveError> {
    load_save(bytes, registry, &Expect::default(), &Limits::default())
}

fn order(setup: &Setup, army: u32, country: u32) -> Order {
    Order {
        army: raw(setup.army(army), 0),
        country: raw(setup.country(country), 0),
        amount: Fx::from_int(3),
    }
}

#[test]
fn queued_commands_and_their_issuers_follow_moved_rows() {
    let queued = |setup: Setup| {
        move |choice: PendingChoiceId| {
            let mut excess = envelope(&order(&setup, 10, 1), setup.country(1) + 1);
            excess.overflow = true;
            excess.payload.clear();
            vec![
                envelope(&order(&setup, 10, 1), setup.country(1) + 1),
                envelope(&order(&setup, 20, 3), (setup.country(3) + 1) | FLAG),
                excess,
                envelope(&ChooseOption { choice, option: 0 }, setup.country(2) + 1),
                // Nobody's.
                envelope(&order(&setup, 20, 2), 0),
            ]
        }
    };
    let bytes = save(&world(&OLD, queued(OLD)));
    let new = registry(&MOVED_ROWS, Some(MOVED_ROWS.reorder()));
    let loaded = load(bytes, &new).unwrap();
    let native = queue(&world(&MOVED_ROWS, queued(MOVED_ROWS)));
    assert_eq!(queue(&loaded.world), native);
    assert_ne!(native, queue(&world(&OLD, queued(OLD))), "rows did move");
}

fn owners(world: &World) -> Vec<u32> {
    let pending = world.table::<PendingChoiceTable>().unwrap();
    pending
        .ids()
        .map(|id| pending.get_owner(id).unwrap())
        .collect()
}

fn chosen(_: &mut ApplyCtx<'_>, _: &[u8]) -> Result<(), SystemError> {
    Ok(())
}

/// A simulation on a loaded world that runs the commands of the queue.
fn resumed(loaded: &LoadedSave) -> Sim {
    let mut builder = SimBuilder::new(Arc::new(DayCalendar));
    builder.register_command::<Order>().unwrap();
    builder.register_command::<Naming>().unwrap();
    builder.register_command::<Silent>().unwrap();
    builder.register_command::<ChooseOption>().unwrap();
    builder
        .add_event_handler(EventHandler::new(
            EventKind::CHOICE_CHOSEN,
            "chosen",
            Access::new(),
            chosen,
        ))
        .unwrap();
    let mut sim = builder.build(loaded.world.clone()).unwrap();
    loaded.resume.apply_to(&mut sim);
    sim
}

#[test]
fn open_choices_and_applied_marks_follow_their_issuers() {
    let answer = |choice: PendingChoiceId| vec![envelope(&ChooseOption { choice, option: 1 }, 2)];
    let before = world(&OLD, answer);
    let marks = |setup: &Setup| {
        let mut marks = vec![
            (Issuer(setup.country(1) + 1), 5),
            (Issuer((setup.country(3) + 1) | FLAG), 9),
            // Speaks for no row: it sent something once.
            (Issuer(99), 2),
        ];
        marks.sort();
        marks
    };
    let resume = SimResume {
        seed: 0,
        applied_seqs: marks(&OLD),
    };
    let bytes = encode_snapshot(
        &before.snapshot(),
        &resume,
        &identity(),
        &registry(&OLD, None),
        &SaveOptions::default(),
    )
    .unwrap();
    let new = registry(&MOVED_ROWS, Some(MOVED_ROWS.reorder()));
    let loaded = load(bytes, &new).unwrap();
    assert_ne!(marks(&OLD), marks(&MOVED_ROWS), "the issuers did move");
    assert_eq!(loaded.resume.applied_seqs, marks(&MOVED_ROWS));
    assert_eq!(owners(&loaded.world), [MOVED_ROWS.country(2) + 1]);
    let report = loaded.migration.as_ref().unwrap();
    assert!(report.unlisted_changes().is_empty());

    // The queued answer of the owner is accepted and closes the choice.
    let mut sim = resumed(&loaded);
    while sim.tick() <= 50 {
        sim.step().unwrap();
    }
    assert_eq!(
        sim.command_log().records()[0].outcome,
        CommandOutcome::Applied
    );
    assert!(owners(sim.world()).is_empty());
}

#[test]
fn an_open_choice_of_an_issuer_that_cannot_be_mapped_refuses_the_load() {
    let bytes = save(&world_owned_by(&OLD, 99, |_| Vec::new()));
    // Nothing moved: the number is not looked at.
    assert!(load(bytes.clone(), &registry(&OLD, None)).is_ok());
    let new = registry(&MOVED_ROWS, Some(MOVED_ROWS.reorder()));
    let error = load(bytes, &new).unwrap_err();
    assert!(
        matches!(&error, SaveError::MigrationFailed { step, reason }
            if step == "issuers" && reason.contains("99")),
        "{error}"
    );
}

#[test]
fn queued_commands_follow_reordered_content_and_options_by_id() {
    let queued = |setup: Setup| {
        move |choice: PendingChoiceId| {
            vec![
                envelope(
                    &Naming {
                        event: setup.index_of("flood"),
                    },
                    1,
                ),
                envelope(
                    &ChooseOption {
                        choice,
                        option: setup.option("fire", "a"),
                    },
                    2,
                ),
            ]
        }
    };
    let bytes = save(&world(&OLD, queued(OLD)));
    let loaded = load(bytes, &registry(&TURNED, None)).unwrap();
    let native = queue(&world(&TURNED, queued(TURNED)));
    assert_eq!(queue(&loaded.world), native);
    assert_ne!(native, queue(&world(&OLD, queued(OLD))), "content did move");
}

#[test]
fn a_choice_that_is_gone_keeps_its_option() {
    // The row of another generation is another choice: the command is refused
    // when it runs, so its option is not looked up in what stands there now.
    let queued = |_: PendingChoiceId| {
        vec![envelope(
            &ChooseOption {
                choice: PendingChoiceId::new(0, 7),
                option: 0,
            },
            2,
        )]
    };
    let bytes = save(&world(&OLD, queued));
    let loaded = load(bytes, &registry(&WITHOUT_OPTION_A, None)).unwrap();
    assert_eq!(queue(&loaded.world), queue(&world(&OLD, queued)));
}

#[test]
fn a_queued_command_that_uses_what_is_gone_is_refused_with_its_id() {
    let choice_of_a =
        |choice: PendingChoiceId| vec![envelope(&ChooseOption { choice, option: 0 }, 2)];
    // Neither the history nor the open choice names `a`: only the command does.
    assert!(
        load(
            save(&world(&OLD, |_| Vec::new())),
            &registry(&WITHOUT_OPTION_A, None)
        )
        .is_ok()
    );
    let error = load(
        save(&world(&OLD, choice_of_a)),
        &registry(&WITHOUT_OPTION_A, None),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id }
            if kind == "event option" && id == "fire/a"),
        "{error}"
    );

    let naming_flood = |_| {
        vec![envelope(
            &Naming {
                event: OLD.index_of("flood"),
            },
            1,
        )]
    };
    let error = load(
        save(&world(&OLD, naming_flood)),
        &registry(&WITHOUT_FLOOD, None),
    )
    .unwrap_err();
    assert!(
        matches!(&error, SaveError::MissingContentId { kind, id }
            if kind == "event" && id == "flood"),
        "{error}"
    );
}

/// The reason of an [`SaveError::UnmappableCommand`] of `command`.
fn unmappable(result: Result<LoadedSave, SaveError>, command: &str) -> String {
    match result {
        Err(SaveError::UnmappableCommand {
            tick: 50,
            command: found,
            reason,
        }) if found == command => reason,
        Err(other) => panic!("another refusal: {other}"),
        Ok(_) => panic!("the save loaded"),
    }
}

#[test]
fn a_command_that_cannot_be_carried_over_refuses_the_load() {
    let silent = |_| vec![envelope(&Silent, 1)];
    let bytes = save(&world(&OLD, silent));
    // Nothing moved: the command is not read.
    let same = load(bytes.clone(), &registry(&OLD, None)).unwrap();
    assert_eq!(queue(&same.world), queue(&world(&OLD, silent)));
    for new in [
        registry(&TURNED, None),
        registry(&MOVED_ROWS, Some(MOVED_ROWS.reorder())),
    ] {
        let reason = unmappable(load(bytes.clone(), &new), "test.silent");
        assert!(reason.contains("Command::PAYLOAD"), "{reason}");
    }

    // A game that declared no command payloads at all.
    let ordered = |_| vec![envelope(&order(&OLD, 10, 1), 1)];
    let bytes = save(&world(&OLD, ordered));
    let reason = unmappable(
        load(bytes, &registry_with(&TURNED, None, false)),
        "test.order",
    );
    assert!(reason.contains("declare_command_payloads"), "{reason}");

    // A payload that does not follow its layout.
    let short = |_| {
        let mut short = envelope(&order(&OLD, 10, 1), 1);
        short.payload.pop();
        vec![short]
    };
    let reason = unmappable(
        load(save(&world(&OLD, short)), &registry(&TURNED, None)),
        "test.order",
    );
    assert!(reason.contains("layout"), "{reason}");

    // An issuer that names a row past the table.
    let stranger = |_| vec![envelope(&order(&OLD, 10, 1), 99)];
    let new = registry(&MOVED_ROWS, Some(MOVED_ROWS.reorder()));
    let reason = unmappable(load(save(&world(&OLD, stranger)), &new), "test.order");
    assert!(reason.contains("issuer"), "{reason}");
}

#[test]
fn a_queued_command_that_names_content_past_the_ids_is_not_written() {
    let past = |_| vec![envelope(&Naming { event: 9 }, 1)];
    let error = try_save(&world(&OLD, past), &registry(&OLD, None)).unwrap_err();
    assert!(
        matches!(&error, SaveError::ContentRefOutOfRange { kind, index: 9, .. } if kind == "event"),
        "{error}"
    );
}
