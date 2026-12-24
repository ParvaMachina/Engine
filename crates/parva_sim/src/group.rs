//! Entity groups (ADR-007, ADR-011): named sets of rows of one table.
//!
//! "The member states of an alliance", "the provinces of a region", "every ally
//! of a character": the game names a group, the rules iterate it
//! (`every_member_of(...)`), and the engine keeps the membership as state.
//!
//! - the `group` table holds one row per group: the content definition it came
//!   from (`def`, `u32::MAX` for a group made at run time), the game's `kind`
//!   and the [`TableTag`] of the one table its members are rows of;
//! - the `group_member` pair table holds `(group, member row)`, so "is this row
//!   in that group" is a lookup and "every member" is a range, listed in
//!   ascending order of the members' raw ids.
//!
//! A group's members all belong to one table, which is what lets the pair be
//! keyed by the member's raw id alone. Membership is a weak reference: removing
//! a member row from its own table does not remove it from its groups, so a
//! reader that needs only live rows checks them (the rule scope does).

use crate::Table;
use crate::effect::ApplyCtx;
use crate::system::SystemError;
use crate::tag::{RawRef, RowRefColumn, TableTag, TagSource, TaggedRow};

/// The `def` of a group that did not come from content.
pub const NO_DEF: u32 = u32::MAX;

/// A group: a row of the `group` table.
#[derive(Table)]
#[table(name = "group", id = GroupId, kind = Dynamic)]
pub struct Group {
    /// The content definition (an index of the game's content kind for groups),
    /// or [`NO_DEF`].
    pub def: u32,
    /// The game's kind of group.
    pub kind: u32,
    /// Tag of the table the members are rows of ([`TableTag`]).
    pub member_table: u32,
}

/// One membership: a row of the `group_member` pair table.
#[derive(Table)]
#[table(name = "group_member", id = GroupMemberId, kind = Pair, key = (group, member))]
pub struct GroupMember {
    /// The group.
    #[relation]
    pub group: GroupId,
    /// The member row (packed raw id of a row of the group's member table).
    pub member: RawRef,
}

/// The id a raw packed value names.
pub fn group_id(raw: u64) -> GroupId {
    let index = u32::try_from(raw & 0xFFFF_FFFF).unwrap_or(u32::MAX);
    let generation = u32::try_from(raw >> 32).unwrap_or(u32::MAX);
    GroupId::new(index, generation)
}

impl GroupMemberTable {
    /// Whether the row with raw id `member` is in `group`.
    pub fn has_member(&self, group: GroupId, member: u64) -> bool {
        self.find(group, RawRef::from_raw(member)).is_some()
    }

    /// The raw ids of the members of `group`, ascending.
    pub fn members(&self, group: GroupId) -> Vec<u64> {
        self.iter_from(group)
            .filter_map(|id| self.get_member(id))
            .map(RawRef::raw)
            .collect()
    }

    /// The number of members of `group`.
    pub fn member_count(&self, group: GroupId) -> usize {
        self.iter_from(group).count()
    }
}

impl GroupTable {
    /// The groups whose members are rows of the table tagged `table` and that
    /// hold `member`, in slot order. A scan of the groups and one lookup each.
    pub fn groups_of(&self, members: &GroupMemberTable, member: TaggedRow) -> Vec<GroupId> {
        self.ids()
            .filter(|id| self.get_member_table(*id) == Some(member.table.0))
            .filter(|id| members.has_member(*id, member.raw))
            .collect()
    }

    /// The first group made from the content definition `def`.
    pub fn find_def(&self, def: u32) -> Option<GroupId> {
        self.ids().find(|id| self.get_def(*id) == Some(def))
    }
}

fn failed(message: &str) -> SystemError {
    SystemError::Failed(message.to_owned())
}

impl ApplyCtx<'_> {
    /// Creates an empty group whose members are rows of the table tagged
    /// `member_table`.
    ///
    /// # Errors
    ///
    /// The caller must declare the `group` table for writing.
    pub fn create_group(
        &mut self,
        def: u32,
        kind: u32,
        member_table: TableTag,
    ) -> Result<GroupId, SystemError> {
        self.table_mut::<GroupTable>()?
            .insert(Group {
                def,
                kind,
                member_table: member_table.0,
            })
            .ok_or_else(|| failed("the group table is full"))
    }

    /// Removes a group and all its memberships. `Ok(false)` when it is gone.
    ///
    /// # Errors
    ///
    /// The caller must declare the `group` and `group_member` tables for writing.
    pub fn delete_group(&mut self, group: GroupId) -> Result<bool, SystemError> {
        let members = self.table_mut::<GroupMemberTable>()?;
        let rows: Vec<RawRef> = members
            .iter_from(group)
            .filter_map(|id| members.get_member(id))
            .collect();
        for member in rows {
            members.remove_pair(group, member);
        }
        Ok(self.table_mut::<GroupTable>()?.remove(group).is_some())
    }

    /// Adds `member` to `group`. `Ok(false)` when it was already a member.
    ///
    /// # Errors
    ///
    /// The group must exist and its member table must be the member's; the
    /// caller must declare the `group` table for reading and `group_member` for
    /// writing.
    pub fn add_member(&mut self, group: GroupId, member: TaggedRow) -> Result<bool, SystemError> {
        let table = self
            .table::<GroupTable>()?
            .get_member_table(group)
            .ok_or_else(|| failed("the group does not exist"))?;
        if table != member.table.0 || member.is_none() {
            return Err(failed(
                "a group holds rows of its own member table, and not the NONE row",
            ));
        }
        let key = RawRef::from_raw(member.raw);
        let members = self.table_mut::<GroupMemberTable>()?;
        if members.find(group, key).is_some() {
            return Ok(false);
        }
        members
            .upsert(GroupMember { group, member: key })
            .map_err(|source| SystemError::Failed(format!("group member: {source}")))?;
        Ok(true)
    }

    /// Removes `member` from `group`. `Ok(false)` when it was not a member.
    ///
    /// # Errors
    ///
    /// The caller must declare the `group_member` table for writing.
    pub fn remove_member(&mut self, group: GroupId, member: u64) -> Result<bool, SystemError> {
        Ok(self
            .table_mut::<GroupMemberTable>()?
            .remove_pair(group, RawRef::from_raw(member))
            .is_some())
    }
}

pub(crate) fn row_ref_columns() -> [RowRefColumn; 1] {
    [RowRefColumn {
        table: "group_member",
        column: "member",
        source: TagSource::Related {
            relation: "group",
            table: "group",
            column: "member_table",
        },
        pair_key: true,
    }]
}
