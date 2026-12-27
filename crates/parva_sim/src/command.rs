//! Commands: the only way to change simulation state from outside (ADR-011).
//!
//! A [`Command`] is a value with a stable [`Command::KIND`], a canonical byte
//! encoding (so the command log can be saved and replayed) and two checks:
//!
//! 1. [`Command::validate`] runs against a snapshot, twice: at submission, for
//!    UI feedback ("why can't I do this?"), and again at the tick boundary
//!    against the current state, which is the authority;
//! 2. [`Command::apply`] mutates the world through an [`ApplyCtx`].
//!
//! Either check refuses with a [`Denial`], which carries a localisation key,
//! parameters and a tree of causes. A refused command leaves the state
//! untouched: if `apply` fails after it wrote something, the tick restores the
//! pre-command state. Keeping that state costs a copy of every chunk the command
//! writes, so a command that does all its refusing in `validate` says so
//! ([`Command::APPLY_NEVER_REFUSES`]) and runs without it.
//!
//! A command that waits in the queue of a save also says which bytes of its
//! payload are references ([`Command::PAYLOAD`]), so that the save can be loaded
//! into changed content or moved rows.
//!
//! Commands due at a tick boundary run ordered by `(tick, issuer, seq)`. For
//! commands that reach the engine **before** their boundary, the order of
//! *submission* never matters, which is what lets a replay or a network layer
//! deliver them in any order.
//!
//! Commands come in two lanes (see [`CommandSource`](crate::CommandSource)). The
//! **external** lane is what the paragraphs above describe. The **internal** lane
//! holds the commands a decide system asked for in the previous tick
//! ([`EffectSink::command`](crate::EffectSink::command)): they run after the
//! external ones at the same boundary, through the same validate, apply and log
//! path, but they are not submitted, so they have no idempotency key and a replay
//! never feeds them: the simulation derives them again.
//!
//! `(issuer, seq)` is the idempotency key; AI issuers use exactly this path.
//! The engine remembers, per issuer, the highest `seq` it has applied and
//! refuses anything not above it ([`SubmitError::Stale`]); a `seq` still queued
//! is refused as [`SubmitError::Duplicate`]. Hence an issuer's `seq` must grow
//! with the order its commands are meant to apply in, and a command delivered
//! after a later one of the same issuer already ran is stale. That per-issuer
//! high-water mark is state a save has to carry
//! ([`crate::Sim::applied_seqs`]), or idempotency is lost across a load.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::{CanonWriter, Fx};

use crate::effect::ApplyCtx;
use crate::payload::{KeyHalf, LayoutError, PayloadLayout, PayloadSchema, RefMapper};
use crate::world::Snapshot;

/// Who issues a command. The engine only orders by it; games assign meaning
/// (player, AI country, scripted event).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Issuer(pub u32);

/// The game's answer to "which row does this issuer speak for, and who speaks
/// for that row now": it returns the issuer to use after the rows have moved,
/// asking `mapper` for the new slot ([`RefMapper::row`]). An issuer that stands
/// for no row is returned as it is. A load that moved rows calls it for every
/// issuer number the save holds: those of queued commands
/// ([`InternalEnvelope`]), of open choices and of the applied `seq` marks.
///
/// An `Err` says why the issuer cannot be mapped. It refuses the load for a
/// queued command and for an open choice; an applied `seq` mark keeps its number.
pub type IssuerMapFn = fn(Issuer, &mut dyn RefMapper) -> Result<Issuer, String>;

/// The issuer written on the records the engine makes itself
/// ([`CommandSource::Engine`](crate::CommandSource::Engine)). It is never used for
/// idempotency: those records are not submitted.
pub const ENGINE_ISSUER: Issuer = Issuer(u32::MAX);

/// The `kind` of the command-log record a content swap leaves. Its payload is
/// the swap's fingerprint ([`content_swap_payload`]).
pub const CONTENT_SWAP_KIND: &str = "engine.content_swap";

/// The payload of a content-swap record: the swap's fingerprint, length-prefixed.
pub fn content_swap_payload(fingerprint: &[u8; 32]) -> Vec<u8> {
    let mut writer = CanonWriter::new_vec();
    writer.write_bytes_prefixed(fingerprint);
    writer.into_inner()
}

/// The fingerprint in the payload of a content-swap record; `None` for bytes
/// [`content_swap_payload`] could not have written.
pub fn parse_content_swap_payload(payload: &[u8]) -> Option<[u8; 32]> {
    let mut reader = ByteReader::new(payload);
    let bytes = reader.read_bytes_prefixed().ok()?;
    if !reader.is_empty() {
        return None;
    }
    bytes.try_into().ok()
}

/// A parameter of a [`Denial`], for the localised message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenialValue {
    /// A whole number.
    Int(i64),
    /// A fixed-point number.
    Fx(Fx),
    /// A raw row id.
    Id(u64),
    /// Free text (a name, not a sentence).
    Text(String),
}

/// A command was refused. `key` is the localisation key of the reason, `params`
/// fill its placeholders, and `causes` explain it in turn (the explain tree
/// the UI shows as "why not").
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("denied: {key}")]
pub struct Denial {
    /// Localisation key of the reason.
    pub key: String,
    /// Named parameters of the message, in a fixed order.
    pub params: Vec<(String, DenialValue)>,
    /// Sub-reasons.
    pub causes: Vec<Denial>,
}

impl Denial {
    /// A denial with the given localisation key.
    pub fn new(key: impl Into<String>) -> Denial {
        Denial {
            key: key.into(),
            params: Vec::new(),
            causes: Vec::new(),
        }
    }

    /// Adds a message parameter.
    #[must_use]
    pub fn with_param(mut self, name: impl Into<String>, value: DenialValue) -> Denial {
        self.params.push((name.into(), value));
        self
    }

    /// Adds a sub-reason.
    #[must_use]
    pub fn with_cause(mut self, cause: Denial) -> Denial {
        self.causes.push(cause);
        self
    }

    /// Depth-first list of every key in the tree, this denial first.
    pub fn keys(&self) -> Vec<&str> {
        let mut keys = vec![self.key.as_str()];
        for cause in &self.causes {
            keys.extend(cause.keys());
        }
        keys
    }
}

/// Errors of decoding a command payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// The payload ended before the value did.
    #[error("the payload ends before the value does")]
    UnexpectedEnd,
    /// A value is not valid (bad bool, bad UTF-8, a length that does not fit).
    #[error("the payload holds an invalid value")]
    Invalid,
    /// Bytes remain after the command was decoded.
    #[error("the payload has trailing bytes")]
    TrailingBytes,
}

/// Reads the canonical form [`CanonWriter`] writes.
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    bytes: &'a [u8],
}

impl<'a> ByteReader<'a> {
    /// Reader over `bytes`.
    pub fn new(bytes: &'a [u8]) -> ByteReader<'a> {
        ByteReader { bytes }
    }

    /// Whether everything was consumed.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() < len {
            return Err(DecodeError::UnexpectedEnd);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    /// Reads a `u8`.
    pub fn read_u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }

    /// Reads a `bool` (`0` or `1`).
    pub fn read_bool(&mut self) -> Result<bool, DecodeError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid),
        }
    }

    /// Reads a little-endian `u16`.
    pub fn read_u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `u32`.
    pub fn read_u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `u64`.
    pub fn read_u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `i32`.
    pub fn read_i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    /// Reads a little-endian `i64`.
    pub fn read_i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    /// Reads an [`Fx`] (its raw `i64`).
    pub fn read_fx(&mut self) -> Result<Fx, DecodeError> {
        Ok(Fx::from_raw(self.read_i64()?))
    }

    /// Reads a `u64` length prefix followed by that many bytes.
    pub fn read_bytes_prefixed(&mut self) -> Result<&'a [u8], DecodeError> {
        let len = usize::try_from(self.read_u64()?).map_err(|_| DecodeError::Invalid)?;
        self.take(len)
    }

    /// Reads a length-prefixed UTF-8 string.
    pub fn read_str(&mut self) -> Result<&'a str, DecodeError> {
        std::str::from_utf8(self.read_bytes_prefixed()?).map_err(|_| DecodeError::Invalid)
    }
}

/// A command. See the [module docs](self).
pub trait Command: Send + Sync + Sized + 'static {
    /// Stable name of the command type, as written in the command log.
    const KIND: &'static str;

    /// Which bytes of the payload [`Command::encode`] writes are references to
    /// content or rows, in the form events declare theirs. A save loaded into
    /// changed content or moved rows rewrites a queued command through it;
    /// without one ([`PayloadSchema::Opaque`]) such a load is refused. The layout
    /// declares no order key: a command has none.
    const PAYLOAD: PayloadSchema = PayloadSchema::Opaque;

    /// `true` promises that [`Command::apply`] does not refuse a command that
    /// [`Command::validate`] accepted against the same state: every condition to
    /// refuse on is in `validate`. The engine then keeps no copy of the state to
    /// restore. If `apply` returns an error all the same, the state may be half
    /// written and the simulation halts
    /// ([`TickError::CommandApplyRefused`](crate::TickError)).
    const APPLY_NEVER_REFUSES: bool = false;

    /// Writes the canonical payload.
    fn encode(&self, out: &mut CanonWriter<Vec<u8>>);

    /// Reads a payload written by [`Command::encode`].
    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError>;

    /// Checks the command against `view`. Must not depend on anything else.
    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial>;

    /// Applies the command to the current state. May re-check and refuse;
    /// then the state is restored to what it was before the call, unless the
    /// command says it never does ([`Command::APPLY_NEVER_REFUSES`]).
    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial>;
}

/// Object-safe form of [`Command`], implemented for every command. The engine
/// stores and runs commands through it.
pub trait DynCommand: Send + Sync {
    /// [`Command::KIND`].
    fn dyn_kind(&self) -> &'static str;
    /// The canonical payload.
    fn dyn_payload(&self) -> Vec<u8>;
    /// [`Command::validate`].
    fn dyn_validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial>;
    /// [`Command::apply`].
    fn dyn_apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial>;
    /// [`Command::APPLY_NEVER_REFUSES`].
    fn dyn_apply_never_refuses(&self) -> bool;
}

impl<C: Command> DynCommand for C {
    fn dyn_kind(&self) -> &'static str {
        C::KIND
    }

    fn dyn_payload(&self) -> Vec<u8> {
        let mut writer = CanonWriter::new_vec();
        self.encode(&mut writer);
        writer.into_inner()
    }

    fn dyn_validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        self.validate(view, issuer)
    }

    fn dyn_apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        self.apply(ctx)
    }

    fn dyn_apply_never_refuses(&self) -> bool {
        C::APPLY_NEVER_REFUSES
    }
}

type DecodeFn = fn(&[u8]) -> Result<Box<dyn DynCommand>, DecodeError>;

fn decode_command<C: Command>(payload: &[u8]) -> Result<Box<dyn DynCommand>, DecodeError> {
    let mut reader = ByteReader::new(payload);
    let command = C::decode(&mut reader)?;
    if !reader.is_empty() {
        return Err(DecodeError::TrailingBytes);
    }
    Ok(Box::new(command))
}

/// Errors of the command registry.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CommandRegistryError {
    /// Two command types share a kind.
    #[error("command kind `{0}` is already registered")]
    DuplicateKind(&'static str),
    /// The declared payload layout is not well formed.
    #[error("command `{kind}`: {source}")]
    Layout {
        /// The kind.
        kind: &'static str,
        /// What is wrong.
        source: LayoutError,
    },
    /// The declared payload layout puts a reference in the order key, which a
    /// command does not have.
    #[error(
        "command `{0}`: its payload layout declares an order key, which a command does not have"
    )]
    OrderKey(&'static str),
    /// No command type has this kind.
    #[error("command kind `{0}` is not registered")]
    UnknownKind(String),
    /// The payload does not decode.
    #[error("command `{kind}`: {source}")]
    Decode {
        /// The kind being decoded.
        kind: String,
        /// Why decoding failed.
        source: DecodeError,
    },
}

/// The command types the game knows, so a log entry can be turned back into a
/// command.
#[derive(Clone, Debug, Default)]
pub struct CommandRegistry {
    commands: BTreeMap<&'static str, Registered>,
}

/// What the registry keeps of a command type.
#[derive(Clone, Debug)]
struct Registered {
    decode: DecodeFn,
    payload: PayloadSchema,
}

impl CommandRegistry {
    /// Empty registry.
    pub fn new() -> CommandRegistry {
        CommandRegistry::default()
    }

    /// Registers command type `C`.
    ///
    /// # Errors
    ///
    /// A kind registered already, or a payload layout ([`Command::PAYLOAD`])
    /// that is not well formed or declares an order key.
    pub fn register<C: Command>(&mut self) -> Result<(), CommandRegistryError> {
        if self.commands.contains_key(C::KIND) {
            return Err(CommandRegistryError::DuplicateKind(C::KIND));
        }
        let payload = C::PAYLOAD;
        if let Some(layout) = payload.layout() {
            layout
                .validate()
                .map_err(|source| CommandRegistryError::Layout {
                    kind: C::KIND,
                    source,
                })?;
            if *layout.key_high() != KeyHalf::Plain || *layout.key_low() != KeyHalf::Plain {
                return Err(CommandRegistryError::OrderKey(C::KIND));
            }
        }
        let decode: DecodeFn = decode_command::<C>;
        self.commands
            .insert(C::KIND, Registered { decode, payload });
        Ok(())
    }

    /// Whether `kind` is registered.
    pub fn contains(&self, kind: &str) -> bool {
        self.commands.contains_key(kind)
    }

    /// Registered kinds in ascending order.
    pub fn kinds(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.commands.keys().copied()
    }

    /// The layout of every kind that declared one, in ascending order of kind.
    pub fn payload_layouts(&self) -> impl Iterator<Item = (&'static str, &PayloadLayout)> + '_ {
        self.commands
            .iter()
            .filter_map(|(kind, registered)| Some((*kind, registered.payload.layout()?)))
    }

    /// Rebuilds a command from its kind and payload.
    pub fn decode(
        &self,
        kind: &str,
        payload: &[u8],
    ) -> Result<Box<dyn DynCommand>, CommandRegistryError> {
        let registered = self
            .commands
            .get(kind)
            .ok_or_else(|| CommandRegistryError::UnknownKind(kind.to_owned()))?;
        (registered.decode)(payload).map_err(|source| CommandRegistryError::Decode {
            kind: kind.to_owned(),
            source,
        })
    }
}

/// Why a command was not accepted at submission.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SubmitError {
    /// Pre-validation refused it.
    #[error(transparent)]
    Denied(#[from] Denial),
    /// The command queue is full.
    #[error("the command queue is full")]
    Busy,
    /// `(issuer, seq)` is already queued.
    #[error("command {seq} of issuer {issuer} is already queued", issuer = .issuer.0)]
    Duplicate {
        /// The issuer.
        issuer: Issuer,
        /// The sequence number.
        seq: u64,
    },
    /// The issuer already had a command with this sequence number or a later
    /// one applied.
    #[error("command {seq} of issuer {issuer} is not newer than the last applied one", issuer = .issuer.0)]
    Stale {
        /// The issuer.
        issuer: Issuer,
        /// The sequence number.
        seq: u64,
    },
    /// The requested tick has already been processed.
    #[error("tick {requested} is in the past (current tick {current})")]
    InThePast {
        /// The requested tick.
        requested: u64,
        /// The tick the simulation is at.
        current: u64,
    },
    /// The command type is not registered, so it could not be logged and replayed.
    #[error("command kind `{0}` is not registered")]
    UnregisteredKind(String),
    /// The simulation halted after an error.
    #[error("the simulation is halted")]
    Halted,
}

/// A command of the internal lane while it waits for its boundary. It is kept in
/// the world's event queue under [`EventKind::INTERNAL_COMMAND`](crate::EventKind::INTERNAL_COMMAND), so a save
/// carries it and the world hash covers it: this is the payload of that event.
/// It is public for the save side, which rewrites the references of a queued
/// command when content or rows move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InternalEnvelope {
    /// Who asked for it.
    pub issuer: Issuer,
    /// The system that asked, by its key ([`SystemKey`](crate::SystemKey)).
    pub system: u32,
    /// The system emitted more than its share: the command is refused, not run,
    /// and its payload was not kept.
    pub overflow: bool,
    /// [`Command::KIND`] of the command.
    pub kind: String,
    /// The canonical payload ([`Command::encode`]).
    pub payload: Vec<u8>,
}

impl InternalEnvelope {
    /// The bytes the event queue holds.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = CanonWriter::new_vec();
        out.write_u32(self.issuer.0)
            .write_u32(self.system)
            .write_bool(self.overflow)
            .write_str(&self.kind)
            .write_bytes_prefixed(&self.payload);
        out.into_inner()
    }

    /// Reads what [`InternalEnvelope::encode`] wrote.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] for bytes it could not have written.
    pub fn decode(bytes: &[u8]) -> Result<InternalEnvelope, DecodeError> {
        let mut input = ByteReader::new(bytes);
        let envelope = InternalEnvelope {
            issuer: Issuer(input.read_u32()?),
            system: input.read_u32()?,
            overflow: input.read_bool()?,
            kind: input.read_str()?.to_owned(),
            payload: input.read_bytes_prefixed()?.to_vec(),
        };
        if !input.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }
        Ok(envelope)
    }
}

/// Receipt of an accepted command: when and in which slot it will run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandTicket {
    /// Tick boundary the command applies at.
    pub tick: u64,
    /// Who issued it.
    pub issuer: Issuer,
    /// Its sequence number.
    pub seq: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CommandKey {
    pub(crate) tick: u64,
    pub(crate) issuer: Issuer,
    pub(crate) seq: u64,
}

/// Commands waiting for their tick boundary, sorted by `(tick, issuer, seq)`.
#[derive(Default)]
pub(crate) struct CommandQueue {
    queued: BTreeMap<CommandKey, Box<dyn DynCommand>>,
    queued_ids: BTreeSet<(Issuer, u64)>,
    last_applied: BTreeMap<Issuer, u64>,
}

impl CommandQueue {
    pub(crate) fn len(&self) -> usize {
        self.queued.len()
    }

    pub(crate) fn applied_seqs(&self) -> Vec<(Issuer, u64)> {
        self.last_applied
            .iter()
            .map(|(issuer, seq)| (*issuer, *seq))
            .collect()
    }

    pub(crate) fn restore_applied_seq(&mut self, issuer: Issuer, seq: u64) {
        let last = self.last_applied.entry(issuer).or_insert(seq);
        *last = (*last).max(seq);
    }

    /// Queues a command after checking idempotency.
    pub(crate) fn push(
        &mut self,
        key: CommandKey,
        command: Box<dyn DynCommand>,
        capacity: usize,
    ) -> Result<(), SubmitError> {
        if self
            .last_applied
            .get(&key.issuer)
            .is_some_and(|last| key.seq <= *last)
        {
            return Err(SubmitError::Stale {
                issuer: key.issuer,
                seq: key.seq,
            });
        }
        if self.queued_ids.contains(&(key.issuer, key.seq)) {
            return Err(SubmitError::Duplicate {
                issuer: key.issuer,
                seq: key.seq,
            });
        }
        if self.queued.len() >= capacity {
            return Err(SubmitError::Busy);
        }
        self.queued_ids.insert((key.issuer, key.seq));
        self.queued.insert(key, command);
        Ok(())
    }

    /// Removes and returns the first command due at or before `tick`.
    pub(crate) fn pop_due(&mut self, tick: u64) -> Option<(CommandKey, Box<dyn DynCommand>)> {
        let first = *self.queued.keys().next()?;
        if first.tick > tick {
            return None;
        }
        let command = self.queued.remove(&first)?;
        self.queued_ids.remove(&(first.issuer, first.seq));
        let last = self.last_applied.entry(first.issuer).or_insert(first.seq);
        *last = (*last).max(first.seq);
        Some((first, command))
    }
}
