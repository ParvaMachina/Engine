//! Generational slot allocator behind every table (ADR-007).
//!
//! The arena hands out `(index, generation)` slots. Freed slots go on a LIFO
//! free list and are reused by the next allocation, so the sequence of ids is a
//! pure function of the sequence of allocations and frees. Iteration is always
//! in slot-index order.
//!
//! Both pieces of per-slot state live in [`Column`]s, so arenas are copy-on-write
//! and hash like any other column:
//!
//! - `generations[i]`: the generation the *next* (or current) occupant of slot
//!   `i` carries;
//! - `links[i]`: `ALIVE` while occupied, otherwise the next slot of the free
//!   list (`NIL` at its end) or `RETIRED`.
//!
//! The free list is intrusive (threaded through `links`), so it needs only the
//! `free_head` scalar. A slot whose generation reaches the last value is
//! *retired* instead of recycled, which keeps a stale id from ever matching a
//! new occupant.

use crate::column::{AnyColumn, Column};
use crate::reflect::ColumnMeta;
use crate::schedule::Slice;
use crate::visit::TableVisitor;

/// End of the free list.
const NIL: u32 = u32::MAX;
/// Link value of an occupied slot.
const ALIVE: u32 = u32::MAX - 1;
/// Link value of a slot that will never be reused.
const RETIRED: u32 = u32::MAX - 2;
/// Generation value a retired slot ends with; never issued to an id.
const RETIRED_GENERATION: u32 = u32::MAX;

/// Largest number of slots an arena can hold.
pub const MAX_SLOTS: usize = (u32::MAX - 3) as usize;

const GENERATIONS_META: ColumnMeta = ColumnMeta {
    name: "$generations",
    ty: "u32",
    relation: None,
    canonical: true,
    derived: false,
};

const LINKS_META: ColumnMeta = ColumnMeta {
    name: "$links",
    ty: "u32",
    relation: None,
    canonical: true,
    derived: false,
};

/// Why saved allocator state was refused by [`Arena::from_parts`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ArenaError {
    /// The generation and link columns have different lengths.
    #[error("{generations} generations but {links} links")]
    LengthMismatch {
        /// Length of the generation column.
        generations: usize,
        /// Length of the link column.
        links: usize,
    },
    /// More slots than an arena can hold.
    #[error("{0} slots exceed the arena capacity")]
    TooManySlots(usize),
    /// A live slot carries the retired generation.
    #[error("live slot {0} has the retired generation")]
    LiveSlotRetired(usize),
    /// A retired slot does not carry the retired generation.
    #[error("retired slot {slot} has generation {generation}")]
    RetiredSlotGeneration {
        /// The slot.
        slot: usize,
        /// Its generation.
        generation: u32,
    },
    /// A free slot links outside the arena.
    #[error("free slot {slot} links to {link}, past the {slots} slots")]
    LinkOutOfRange {
        /// The slot.
        slot: usize,
        /// Its link.
        link: u32,
        /// Slot count.
        slots: usize,
    },
    /// A free slot has generation `0` (never freed) or the retired one.
    #[error("free slot {slot} has generation {generation}")]
    FreeSlotGeneration {
        /// The slot.
        slot: usize,
        /// Its generation.
        generation: u32,
    },
    /// The live count disagrees with the links.
    #[error("{counted} live slots, but the live count is {declared}")]
    LiveCountMismatch {
        /// Occupied slots found.
        counted: u32,
        /// The declared count.
        declared: u32,
    },
    /// The free list leaves the arena, hits an occupied slot, loops, or
    /// misses free slots.
    #[error("the free list is not a chain through every free slot: {0}")]
    BrokenFreeList(&'static str),
}

/// Result of [`Arena::alloc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Slot index.
    pub index: u32,
    /// Generation of the new occupant.
    pub generation: u32,
    /// `true` when the slot was appended (the table's columns must grow),
    /// `false` when a freed slot was reused (the columns already have a row).
    pub fresh: bool,
}

/// Generational slot allocator. See the [module docs](self).
#[derive(Clone, Debug)]
pub struct Arena {
    generations: Column<u32>,
    links: Column<u32>,
    free_head: u32,
    live: u32,
}

impl Default for Arena {
    fn default() -> Self {
        Arena::new()
    }
}

impl Arena {
    /// Empty arena.
    pub fn new() -> Self {
        Arena {
            generations: Column::new(),
            links: Column::new(),
            free_head: NIL,
            live: 0,
        }
    }

    /// Rebuilds an arena from saved state, checking it as it goes.
    ///
    /// The parts are untrusted: every inconsistency (length mismatch, a link
    /// past the end, a free list that loops or skips a free slot, a wrong live
    /// count, an impossible generation) is an [`ArenaError`], never a panic.
    /// Retired slots are kept retired. `chunk_shift` is the column chunk size
    /// (`2^shift` rows) the columns were saved with.
    pub fn from_parts(
        chunk_shift: u32,
        generations: Vec<u32>,
        links: Vec<u32>,
        free_head: u32,
        live: u32,
    ) -> Result<Arena, ArenaError> {
        let slots = links.len();
        if generations.len() != slots {
            return Err(ArenaError::LengthMismatch {
                generations: generations.len(),
                links: slots,
            });
        }
        if slots > MAX_SLOTS {
            return Err(ArenaError::TooManySlots(slots));
        }
        let mut counted = 0u32;
        let mut free_slots = 0usize;
        for (slot, (link, generation)) in links.iter().zip(&generations).enumerate() {
            match *link {
                ALIVE => {
                    counted += 1;
                    if *generation == RETIRED_GENERATION {
                        return Err(ArenaError::LiveSlotRetired(slot));
                    }
                }
                RETIRED => {
                    if *generation != RETIRED_GENERATION {
                        return Err(ArenaError::RetiredSlotGeneration {
                            slot,
                            generation: *generation,
                        });
                    }
                }
                next => {
                    free_slots += 1;
                    if next != NIL && next as usize >= slots {
                        return Err(ArenaError::LinkOutOfRange {
                            slot,
                            link: next,
                            slots,
                        });
                    }
                    if *generation == 0 || *generation == RETIRED_GENERATION {
                        return Err(ArenaError::FreeSlotGeneration {
                            slot,
                            generation: *generation,
                        });
                    }
                }
            }
        }
        if counted != live {
            return Err(ArenaError::LiveCountMismatch {
                counted,
                declared: live,
            });
        }
        let mut visited = 0usize;
        let mut cursor = free_head;
        while cursor != NIL {
            let slot = cursor as usize;
            if slot >= slots {
                return Err(ArenaError::BrokenFreeList("it reaches past the last slot"));
            }
            let link = links[slot];
            if link == ALIVE || link == RETIRED {
                return Err(ArenaError::BrokenFreeList("it reaches an occupied slot"));
            }
            visited += 1;
            if visited > free_slots {
                return Err(ArenaError::BrokenFreeList("it loops"));
            }
            cursor = link;
        }
        if visited != free_slots {
            return Err(ArenaError::BrokenFreeList("it skips free slots"));
        }
        Ok(Arena {
            generations: Column::from_cells(chunk_shift, generations),
            links: Column::from_cells(chunk_shift, links),
            free_head,
            live,
        })
    }

    /// Number of slots ever appended (occupied, free and retired).
    pub fn slot_count(&self) -> usize {
        self.generations.len()
    }

    /// Number of occupied slots.
    pub fn live_count(&self) -> usize {
        self.live as usize
    }

    /// Takes a slot: the most recently freed one, or a new one at the end.
    /// `None` when the arena is full ([`MAX_SLOTS`]).
    pub fn alloc(&mut self) -> Option<Slot> {
        if self.free_head != NIL {
            let index = self.free_head;
            let next = *self.links.get(index as usize)?;
            let generation = *self.generations.get(index as usize)?;
            self.links.set(index as usize, ALIVE);
            self.free_head = next;
            self.live += 1;
            return Some(Slot {
                index,
                generation,
                fresh: false,
            });
        }
        if self.generations.len() >= MAX_SLOTS {
            return None;
        }
        let index = u32::try_from(self.generations.len()).ok()?;
        self.generations.push(0);
        self.links.push(ALIVE);
        self.live += 1;
        Some(Slot {
            index,
            generation: 0,
            fresh: true,
        })
    }

    /// Whether `(index, generation)` names an occupied slot.
    pub fn is_alive(&self, index: u32, generation: u32) -> bool {
        let slot = index as usize;
        self.links.get(slot) == Some(&ALIVE) && self.generations.get(slot) == Some(&generation)
    }

    /// Frees the slot named by `(index, generation)`; `false` when it does not
    /// name an occupied slot. The next occupant gets `generation + 1`.
    pub fn free(&mut self, index: u32, generation: u32) -> bool {
        if !self.is_alive(index, generation) {
            return false;
        }
        let slot = index as usize;
        if generation >= RETIRED_GENERATION - 1 {
            self.generations.set(slot, RETIRED_GENERATION);
            self.links.set(slot, RETIRED);
        } else {
            self.generations.set(slot, generation + 1);
            self.links.set(slot, self.free_head);
            self.free_head = index;
        }
        self.live -= 1;
        true
    }

    /// Occupied slots as `(index, generation)`, in index order.
    pub fn live_slots(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.links
            .iter()
            .zip(self.generations.iter())
            .enumerate()
            .filter(|(_, (link, _))| **link == ALIVE)
            .filter_map(|(index, (_, generation))| {
                u32::try_from(index).ok().map(|index| (index, *generation))
            })
    }

    /// The occupied slots whose index `slice` owns, in index order: what
    /// [`Arena::live_slots`] filtered by `slice.contains(index)` gives, but
    /// stepping from one owned slot to the next instead of visiting them all.
    pub fn live_slots_in(&self, slice: Slice) -> impl Iterator<Item = (u32, u32)> + '_ {
        // A slice of no slices owns nothing. Values past `usize` are past the
        // last slot too.
        let end = if slice.count() == 0 {
            0
        } else {
            self.links.len()
        };
        let first = usize::try_from(slice.index()).unwrap_or(usize::MAX);
        let step = usize::try_from(slice.count()).map_or(usize::MAX, |count| count.max(1));
        (first..end).step_by(step).filter_map(|slot| {
            if self.links.get(slot) != Some(&ALIVE) {
                return None;
            }
            Some((u32::try_from(slot).ok()?, *self.generations.get(slot)?))
        })
    }

    /// The generation of the slot `index` and whether it is occupied; `None`
    /// past the last slot.
    pub fn slot_state(&self, index: u32) -> Option<(u32, bool)> {
        let slot = usize::try_from(index).ok()?;
        let generation = *self.generations.get(slot)?;
        let live = self.links.get(slot) == Some(&ALIVE);
        Some((generation, live))
    }

    /// Resets the dirty flags of both allocator columns (see [`Column::clear_dirty`]).
    pub fn clear_dirty(&mut self) {
        self.generations.clear_dirty();
        self.links.clear_dirty();
    }

    /// Reports the arena's canonical state to `visitor`.
    pub fn visit(&self, visitor: &mut dyn TableVisitor) {
        visitor.column(&GENERATIONS_META, &self.generations as &dyn AnyColumn);
        visitor.column(&LINKS_META, &self.links as &dyn AnyColumn);
        visitor.scalar("$free_head", u64::from(self.free_head));
        visitor.scalar("$live", u64::from(self.live));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_at_the_last_generation_are_retired_not_recycled() {
        let mut arena = Arena::new();
        let slot = arena.alloc().unwrap();
        assert_eq!(slot.index, 0);
        // Age the slot to the last generation an id can carry.
        arena.generations.set(0, RETIRED_GENERATION - 1);
        assert!(arena.free(0, RETIRED_GENERATION - 1));
        assert_eq!(arena.free_head, NIL);
        assert_eq!(arena.live_count(), 0);
        assert!(!arena.is_alive(0, RETIRED_GENERATION));

        // The retired slot is never handed out again: the next slot is a new one.
        let next = arena.alloc().unwrap();
        assert!(next.fresh);
        assert_eq!(next.index, 1);
        assert_eq!(arena.live_slots().collect::<Vec<_>>(), [(1, 0)]);
    }
}
