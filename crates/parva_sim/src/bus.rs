//! The engine's event tables and the choice command (ADR-009, ADR-011).
//!
//! Content events are run by `parva_rules`, which the simulation core cannot
//! see; what the core owns is the **state** they leave behind and the one
//! command a player sends about them:
//!
//! - `event_history` ([`EventHistory`]): what fired, when, for which row, and
//!   which option was chosen. A bounded ring ([`SimConfig::event_history_capacity`]):
//!   when it is full the oldest row goes. It is ordinary state, hashed and saved,
//!   because rules read it (`had_event`, once and cooldown);
//! - `pending_choice` ([`PendingChoice`]): an event with options is waiting for
//!   its owner to pick one. Opened by [`open_choice`], closed by the
//!   [`ChooseOption`] command, by [`close_choice`] when the deadline passes;
//! - [`ChooseOption`]: the choice **is a command**: validated when sent and again
//!   at the boundary, logged, replayable. A player sends it; an AI owner's
//!   choice is asked for with [`EffectSink::command`](crate::EffectSink::command)
//!   and takes the same road. Applying it closes the row and publishes
//!   [`EventKind::CHOICE_CHOSEN`], whose handler (in `parva_rules`) runs the
//!   option's effects.
//!
//! The games register the two tables with the world like their own. The event
//! kinds below are the engine's: they sit at the top of the kind range, so a
//! game that numbers its kinds from zero never meets them.
//!
//! [`SimConfig::event_history_capacity`]: crate::SimConfig::event_history_capacity

use parva_det::CanonWriter;

use crate::Table;
use crate::command::{ByteReader, Command, DecodeError, Denial, DenialValue, Issuer};
use crate::effect::ApplyCtx;
use crate::events::EventKind;
use crate::id::RowId;
use crate::payload::{FieldKind, KeyHalf, PayloadLayout, PayloadSchema, RowColumn, RowTable};
use crate::system::SystemError;
use crate::world::Snapshot;

/// Most options an event with a choice may have (the available ones are a `u64` mask).
pub const MAX_CHOICE_OPTIONS: usize = 64;

/// The `option` of an `event_history` row of an event without a choice.
pub const EVENT_NONE_OPTION: u32 = u32::MAX;

impl EventKind {
    /// A content event fires: the engine kind `parva_rules` schedules for the
    /// day the event is due.
    pub const FIRE: EventKind = EventKind(u32::MAX - 2);
    /// An option was chosen (published by [`ChooseOption`]).
    pub const CHOICE_CHOSEN: EventKind = EventKind(u32::MAX - 3);
    /// A choice reached its deadline without an answer.
    pub const CHOICE_TIMEOUT: EventKind = EventKind(u32::MAX - 4);
}

/// One firing of an event: a row of the `event_history` ring.
#[derive(Table)]
#[table(name = "event_history", id = EventHistoryId, kind = Dynamic)]
pub struct EventHistory {
    /// Insertion order: one more than the highest `seq` the ring held. The
    /// oldest row (the one that goes when the ring is full) is the lowest.
    pub seq: u64,
    /// The tick it fired at.
    pub tick: u64,
    /// The event definition, as its content index.
    pub def: u32,
    /// The row it fired for (packed raw id of the table `def` is scoped to; see
    /// [`row_columns`]).
    pub scope: u64,
    /// The option chosen, or [`EVENT_NONE_OPTION`].
    pub option: u32,
}

/// An event waiting for its owner to choose an option.
#[derive(Table)]
#[table(name = "pending_choice", id = PendingChoiceId, kind = Dynamic)]
pub struct PendingChoice {
    /// The issuer that may choose.
    pub owner: u32,
    /// The event definition, as its content index.
    pub def: u32,
    /// The row it fired for (packed raw id of the table `def` is scoped to; see
    /// [`row_columns`]).
    pub scope: u64,
    /// The `event_history` row of the firing this choice belongs to; the option
    /// chosen is noted there, so two choices of one event for one row never
    /// write into each other's row.
    #[relation]
    pub history: EventHistoryId,
    /// The options that can be chosen: bit `i` is option `i`.
    pub options: u64,
    /// The tick the default option is taken at when nobody chose.
    pub deadline: u64,
    /// The option taken at the deadline.
    pub default_option: u32,
}

impl EventHistoryTable {
    /// The tick the event `def` last fired for the row with raw id `scope`.
    pub fn latest_tick(&self, def: u32, scope: u64) -> Option<u64> {
        self.latest_where(def, |row_scope| row_scope == scope)
    }

    /// The tick the event `def` last fired for the row at `slot`, whatever its
    /// generation (a source that only knows slots asks this way).
    pub fn latest_tick_slot(&self, def: u32, slot: u32) -> Option<u64> {
        self.latest_where(def, |row_scope| row_scope & 0xFFFF_FFFF == u64::from(slot))
    }

    fn latest_where(&self, def: u32, scope_matches: impl Fn(u64) -> bool) -> Option<u64> {
        self.ids()
            .filter(|id| self.get_def(*id) == Some(def))
            .filter(|id| self.get_scope(*id).is_some_and(&scope_matches))
            .filter_map(|id| self.get_tick(id))
            .max()
    }
}

/// Records that the event `def` fired for `scope` (a packed raw id), with the
/// option chosen if it had a choice, and returns the new row (`NONE` when the
/// ring has no capacity). When the ring is full the oldest row (the lowest `seq`,
/// that is, the earliest recorded) goes first.
///
/// # Errors
///
/// The handler or system must declare `event_history` for writing.
pub fn record_event(
    ctx: &mut ApplyCtx<'_>,
    def: u32,
    scope: u64,
    option: Option<u32>,
) -> Result<EventHistoryId, SystemError> {
    let tick = ctx.tick();
    let capacity = ctx.event_history_capacity();
    let table = ctx.table_mut::<EventHistoryTable>()?;
    if capacity == 0 {
        return Ok(EventHistoryId::NONE);
    }
    let seq = table
        .ids()
        .filter_map(|id| table.get_seq(id))
        .max()
        .map_or(0, |highest| highest.saturating_add(1));
    while table.len() >= capacity {
        let oldest = table
            .ids()
            .min_by_key(|id| (table.get_seq(*id).unwrap_or(0), id.index()));
        match oldest {
            Some(id) => {
                table.remove(id);
            }
            None => break,
        }
    }
    table
        .insert(EventHistory {
            seq,
            tick,
            def,
            scope,
            option: option.unwrap_or(EVENT_NONE_OPTION),
        })
        .ok_or_else(|| SystemError::Failed("the event_history table is full".to_owned()))
}

/// Notes the option chosen in the `event_history` row `history`. `false` when
/// the row is gone (it fell off the ring, or was never recorded).
///
/// # Errors
///
/// The caller must declare `event_history` for writing.
pub fn choose_in_history(
    ctx: &mut ApplyCtx<'_>,
    history: EventHistoryId,
    option: u32,
) -> Result<bool, SystemError> {
    Ok(ctx
        .table_mut::<EventHistoryTable>()?
        .set_option(history, option))
}

/// What [`open_choice`] needs to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenChoice {
    /// Who may choose.
    pub owner: Issuer,
    /// The event definition (content index).
    pub def: u32,
    /// The row it fired for (packed raw id).
    pub scope: u64,
    /// The `event_history` row of this firing ([`record_event`]).
    pub history: EventHistoryId,
    /// The options that can be chosen (bit `i` is option `i`); not empty.
    pub options: u64,
    /// The tick the default option is taken at.
    pub deadline: u64,
    /// The option taken at the deadline; one of `options`.
    pub default_option: u32,
}

/// Opens a pending choice and schedules its deadline ([`EventKind::CHOICE_TIMEOUT`]).
///
/// # Errors
///
/// A choice without options, or whose default option is not one of them, is a
/// bug in the caller. The caller must declare `pending_choice` for writing, and a
/// handler for [`EventKind::CHOICE_TIMEOUT`] must be registered.
pub fn open_choice(
    ctx: &mut ApplyCtx<'_>,
    choice: OpenChoice,
) -> Result<PendingChoiceId, SystemError> {
    let default_taken =
        choice.default_option < 64 && choice.options >> choice.default_option & 1 == 1;
    if choice.options == 0 || !default_taken {
        return Err(SystemError::Failed(
            "a choice needs options, and its default must be one of them".to_owned(),
        ));
    }
    let table = ctx.table_mut::<PendingChoiceTable>()?;
    let id = table
        .insert(PendingChoice {
            owner: choice.owner.0,
            def: choice.def,
            scope: choice.scope,
            history: choice.history,
            options: choice.options,
            deadline: choice.deadline,
            default_option: choice.default_option,
        })
        .ok_or_else(|| SystemError::Failed("the pending_choice table is full".to_owned()))?;
    ctx.schedule_event(
        choice.deadline,
        id.to_raw(),
        EventKind::CHOICE_TIMEOUT,
        id.to_raw().to_le_bytes().to_vec(),
    )?;
    Ok(id)
}

/// Closes a pending choice and returns it; `None` when it is already closed (a
/// deadline whose choice was made in the meantime).
///
/// # Errors
///
/// The caller must declare `pending_choice` for writing.
pub fn close_choice(
    ctx: &mut ApplyCtx<'_>,
    id: PendingChoiceId,
) -> Result<Option<PendingChoice>, SystemError> {
    Ok(ctx.table_mut::<PendingChoiceTable>()?.remove(id))
}

/// The id a raw packed value names.
pub fn pending_choice_id(raw: u64) -> PendingChoiceId {
    let index = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    let generation = u32::try_from(raw >> 32).unwrap_or(u32::MAX);
    PendingChoiceId::new(index, generation)
}

/// The `event_history` id a raw packed value names.
pub fn event_history_id(raw: u64) -> EventHistoryId {
    let index = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    let generation = u32::try_from(raw >> 32).unwrap_or(u32::MAX);
    EventHistoryId::new(index, generation)
}

/// What [`EventKind::CHOICE_CHOSEN`] carries: the event, the row it fired for,
/// the `event_history` row of the firing and the option chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chosen {
    /// The event definition (content index).
    pub def: u32,
    /// The row it fired for (packed raw id).
    pub scope: u64,
    /// The history row of the firing (raw id; may be `NONE`).
    pub history: u64,
    /// The option chosen.
    pub option: u32,
}

/// Payload of [`EventKind::CHOICE_CHOSEN`].
pub fn encode_chosen(chosen: Chosen) -> Vec<u8> {
    let mut out = CanonWriter::new_vec();
    out.write_u32(chosen.def)
        .write_u64(chosen.scope)
        .write_u64(chosen.history)
        .write_u32(chosen.option);
    out.into_inner()
}

/// Reads a payload written by [`encode_chosen`].
///
/// # Errors
///
/// [`DecodeError`] for a short or long payload.
pub fn decode_chosen(payload: &[u8]) -> Result<Chosen, DecodeError> {
    let mut input = ByteReader::new(payload);
    let chosen = Chosen {
        def: input.read_u32()?,
        scope: input.read_u64()?,
        history: input.read_u64()?,
        option: input.read_u32()?,
    };
    if !input.is_empty() {
        return Err(DecodeError::TrailingBytes);
    }
    Ok(chosen)
}

/// The layout of [`EventKind::CHOICE_CHOSEN`]: `def` is a content reference of
/// `content_kind`, `scope` a row of the table that definition scopes to
/// (`scope_tables[def]`), `history` a row of `event_history` and `option` an
/// option of the definition. The order key is the definition's index.
pub fn chosen_layout(content_kind: &'static str, scope_tables: Vec<&'static str>) -> PayloadLayout {
    PayloadLayout::plain(vec![
        FieldKind::Content(content_kind),
        FieldKind::RowRaw(RowTable::Indexed {
            content_field: 0,
            tables: scope_tables,
        }),
        FieldKind::RowRaw(RowTable::Fixed("event_history")),
        FieldKind::ContentOption { content_field: 0 },
    ])
    .with_order_key(KeyHalf::Plain, KeyHalf::Content(content_kind))
}

/// How a column of an engine table holds options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionEncoding {
    /// A `u32` option index ([`EVENT_NONE_OPTION`]: none).
    Index,
    /// A `u64` mask: bit `i` is option `i`.
    Mask,
}

/// A column of an engine table that holds options of the definition another
/// column of the same row names. An option index follows the order of the
/// definition's option list, so a save rewrites these columns by option id when
/// a list changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionColumn {
    /// The engine table the column belongs to.
    pub table: &'static str,
    /// The column holding the options.
    pub column: &'static str,
    /// The column holding the content index (`u32`) of the definition.
    pub content_column: &'static str,
    /// What the column's cells are.
    pub encoding: OptionEncoding,
}

/// The option columns of the two engine tables.
pub const OPTION_COLUMNS: [OptionColumn; 3] = [
    OptionColumn {
        table: "event_history",
        column: "option",
        content_column: "def",
        encoding: OptionEncoding::Index,
    },
    OptionColumn {
        table: "pending_choice",
        column: "options",
        content_column: "def",
        encoding: OptionEncoding::Mask,
    },
    OptionColumn {
        table: "pending_choice",
        column: "default_option",
        content_column: "def",
        encoding: OptionEncoding::Index,
    },
];

/// The row-reference columns of the two engine tables, for a save to rewrite
/// ([`EventHandlers::row_columns`](crate::EventHandlers::row_columns)): the
/// `scope` of `event_history` and of `pending_choice` is a row of
/// `scope_tables[def]`. (The `def` columns are content references of
/// `content_kind`, and `pending_choice.history` is an ordinary relation.)
pub fn row_columns(content_kind: &'static str, scope_tables: Vec<&'static str>) -> [RowColumn; 2] {
    let column = |table| RowColumn {
        table,
        column: "scope",
        content_column: "def",
        content_kind,
        scope_tables: scope_tables.clone(),
    };
    [column("event_history"), column("pending_choice")]
}

/// The layout of [`EventKind::CHOICE_TIMEOUT`]: one `pending_choice` row, which
/// is also its order key.
pub fn timeout_layout() -> PayloadLayout {
    PayloadLayout::plain(vec![FieldKind::RowRaw(RowTable::Fixed("pending_choice"))])
        .with_order_key(KeyHalf::Plain, KeyHalf::Row("pending_choice"))
}

/// The command that picks an option of a pending choice. See the [module docs](self).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChooseOption {
    /// The pending choice.
    pub choice: PendingChoiceId,
    /// The option, as its index in the event's option list.
    pub option: u16,
}

fn check_choice(
    table: Option<&PendingChoiceTable>,
    command: &ChooseOption,
    issuer: Issuer,
) -> Result<PendingChoice, Denial> {
    let table = table.ok_or_else(|| Denial::new("choice.unavailable"))?;
    let row = table.get(command.choice).ok_or_else(|| {
        Denial::new("choice.unknown").with_param("choice", DenialValue::Id(command.choice.to_raw()))
    })?;
    if row.owner != issuer.0 {
        return Err(Denial::new("choice.not_owner")
            .with_param("choice", DenialValue::Id(command.choice.to_raw())));
    }
    if command.option >= 64 || row.options >> command.option & 1 == 0 {
        return Err(Denial::new("choice.option_unavailable")
            .with_param("option", DenialValue::Int(i64::from(command.option))));
    }
    Ok(row)
}

impl Command for ChooseOption {
    const KIND: &'static str = "engine.choose_option";
    const PAYLOAD: PayloadSchema = PayloadSchema::Declared(PayloadLayout::from_static(&[
        FieldKind::RowRaw(RowTable::Fixed("pending_choice")),
        FieldKind::RowOption { row_field: 0 },
    ]));

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.choice.to_raw()).write_u16(self.option);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(ChooseOption {
            choice: pending_choice_id(input.read_u64()?),
            option: input.read_u16()?,
        })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        check_choice(view.table::<PendingChoiceTable>(), self, issuer).map(|_| ())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx
            .issuer()
            .ok_or_else(|| Denial::new("choice.unavailable"))?;
        let row = check_choice(ctx.table::<PendingChoiceTable>().ok(), self, issuer)?;
        close_choice(ctx, self.choice).map_err(|_| Denial::new("choice.unavailable"))?;
        ctx.publish(
            EventKind::CHOICE_CHOSEN,
            u64::from(row.def),
            encode_chosen(Chosen {
                def: row.def,
                scope: row.scope,
                history: row.history.to_raw(),
                option: u32::from(self.option),
            }),
        )
        .map_err(|_| Denial::new("choice.cannot_resolve"))?;
        Ok(())
    }
}
