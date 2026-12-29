//! The two tables of the framework: an actor's goals and what it remembers.
//!
//! Both are ordinary tables: they are state, so they are hashed, saved, diffed
//! and queried like the game's own. They are pair tables keyed by
//! `(actor, place)`, which makes "the goals of this actor" a range lookup and the
//! ceiling per actor part of the key.
//!
//! An actor is a row of any table of the game, so a row is held as the pair the
//! engine's own tables use: the packed raw id and the [`TableTag`] of its table.
//! The goal kind and the memory key are indices into the lists of the game's
//! [`Vocabulary`](crate::Vocabulary); a save maps them by name, as it does a
//! content index.

use parva_det::Fx;
use parva_sim::{Access, RawRef, RowRefColumn, TableTag, TagSource, TaggedRow, World, WorldError};

/// The most goals one actor holds.
pub const MAX_GOALS: u32 = 8;
/// The most memory entries one actor holds. When a new one does not fit, the one
/// that expires soonest is dropped.
pub const MAX_MEMORIES: u32 = 32;

/// The content kind a save knows `ai_goal.kind` by.
pub const GOAL_KIND_IDS: &str = "ai_goal_kind";
/// The content kind a save knows `ai_memory.key` by.
pub const MEMORY_KEY_IDS: &str = "ai_memory_key";

/// One goal of one actor: a row of `ai_goal`.
#[derive(parva_sim::Table)]
#[table(name = "ai_goal", id = AiGoalId, kind = Pair, key = (actor, place))]
pub struct AiGoal {
    /// The actor (packed raw id).
    pub actor: RawRef,
    /// Which of the actor's goals this is, and the tag of the actor's table.
    pub place: RawRef,
    /// The goal kind (an index of the game's vocabulary).
    pub kind: u32,
    /// Tag of the table of the target row; `0` with no target.
    pub target_table: u32,
    /// The target row (packed raw id), [`RawRef::NONE`] with no target.
    pub target: u64,
    /// How much it matters, as the profile scored it.
    pub priority: Fx,
    /// Where the game says the work towards it stands ([`Stage`](crate::Stage)).
    pub stage: u32,
    /// The tick it was adopted at.
    pub adopted_at: u64,
    /// The first tick it no longer holds.
    pub expires_at: u64,
}

/// One thing one actor remembers: a row of `ai_memory`.
#[derive(parva_sim::Table)]
#[table(name = "ai_memory", id = AiMemoryId, kind = Pair, key = (actor, place))]
pub struct AiMemory {
    /// The actor (packed raw id).
    pub actor: RawRef,
    /// Which of the actor's entries this is, and the tag of the actor's table.
    pub place: RawRef,
    /// What it is about (an action or a note of the game's vocabulary).
    pub key: u32,
    /// Tag of the table of the subject row; `0` with no subject.
    pub subject_table: u32,
    /// The subject row (packed raw id), [`RawRef::NONE`] with no subject.
    pub subject: u64,
    /// What is remembered; for an action, how many orders in a row went
    /// unconfirmed.
    pub value: Fx,
    /// The tick it was last written at.
    pub updated_at: u64,
    /// The first tick it is forgotten.
    pub expires_at: u64,
}

/// A goal as a turn sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Goal {
    /// The actor's place the goal sits in.
    pub place: u32,
    /// The goal kind (an index of the game's vocabulary).
    pub kind: u32,
    /// The row it is aimed at.
    pub target: Option<TaggedRow>,
    /// How much it matters.
    pub priority: Fx,
    /// Where the work towards it stands.
    pub stage: crate::Stage,
    /// The tick it was adopted at.
    pub adopted_at: u64,
    /// The first tick it no longer holds.
    pub expires_at: u64,
}

/// A memory entry as a turn sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memory {
    /// The actor's place the entry sits in.
    pub place: u32,
    /// What it is about.
    pub key: u32,
    /// The row it is about.
    pub subject: Option<TaggedRow>,
    /// What is remembered.
    pub value: Fx,
    /// The tick it was last written at.
    pub updated_at: u64,
    /// The first tick it is forgotten.
    pub expires_at: u64,
}

/// The two cells that hold `row`.
pub(crate) fn split(row: Option<TaggedRow>) -> (u32, u64) {
    row.map_or((0, RawRef::NONE.raw()), |row| (row.table.0, row.raw))
}

/// The row the two cells hold.
fn join(table: u32, raw: u64) -> Option<TaggedRow> {
    let row = TaggedRow::new(TableTag(table), raw);
    (!row.is_none()).then_some(row)
}

/// The place number of a place key, when the key is of an actor of the table
/// tagged `table`.
fn place_of(key: RawRef, table: TableTag) -> Option<u32> {
    (key.raw() >> 32 == u64::from(table.0))
        .then(|| u32::try_from(key.raw() & u64::from(u32::MAX)).ok())
        .flatten()
}

impl AiGoalTable {
    /// The goals of `actor`, expired ones included, ascending by place.
    pub fn of(&self, actor: TaggedRow) -> Vec<Goal> {
        self.iter_from(RawRef::from_raw(actor.raw))
            .filter_map(|id| {
                let row = self.get(id)?;
                Some(Goal {
                    place: place_of(row.place, actor.table)?,
                    kind: row.kind,
                    target: join(row.target_table, row.target),
                    priority: row.priority,
                    stage: crate::Stage::from_cell(row.stage),
                    adopted_at: row.adopted_at,
                    expires_at: row.expires_at,
                })
            })
            .collect()
    }
}

impl AiMemoryTable {
    /// The entries of `actor`, expired ones included, ascending by place.
    pub fn of(&self, actor: TaggedRow) -> Vec<Memory> {
        self.iter_from(RawRef::from_raw(actor.raw))
            .filter_map(|id| {
                let row = self.get(id)?;
                Some(Memory {
                    place: place_of(row.place, actor.table)?,
                    key: row.key,
                    subject: join(row.subject_table, row.subject),
                    value: row.value,
                    updated_at: row.updated_at,
                    expires_at: row.expires_at,
                })
            })
            .collect()
    }

    /// The entry of `actor` about `key` and `subject` that is not forgotten at
    /// `now`.
    pub fn recall(
        &self,
        actor: TaggedRow,
        key: u32,
        subject: Option<TaggedRow>,
        now: u64,
    ) -> Option<Memory> {
        self.of(actor)
            .into_iter()
            .find(|entry| entry.key == key && entry.subject == subject && entry.expires_at > now)
    }
}

/// Adds the two tables to `world`, empty, where it does not have them.
///
/// # Errors
///
/// The world has another table under one of the names or their tags.
pub fn add_tables(world: &mut World) -> Result<(), WorldError> {
    if world.table::<AiGoalTable>().is_none() {
        world.insert(AiGoalTable::new())?;
    }
    if world.table::<AiMemoryTable>().is_none() {
        world.insert(AiMemoryTable::new())?;
    }
    Ok(())
}

/// `access` with what a turn needs: both tables, written by its effects.
#[must_use]
pub fn access(access: Access) -> Access {
    access.write::<AiGoalTable>().write::<AiMemoryTable>()
}

/// Where the two tables refer to rows of the game, for a save that renumbers
/// them (`TableRegistry::declare_row_refs` of `parva_save`).
pub fn row_ref_columns() -> [RowRefColumn; 4] {
    [
        RowRefColumn {
            table: "ai_goal",
            column: "actor",
            source: TagSource::KeyGeneration("place"),
            pair_key: true,
        },
        RowRefColumn {
            table: "ai_goal",
            column: "target",
            source: TagSource::Column("target_table"),
            pair_key: false,
        },
        RowRefColumn {
            table: "ai_memory",
            column: "actor",
            source: TagSource::KeyGeneration("place"),
            pair_key: true,
        },
        RowRefColumn {
            table: "ai_memory",
            column: "subject",
            source: TagSource::Column("subject_table"),
            pair_key: false,
        },
    ]
}
