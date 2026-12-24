//! Entity templates (ADR-007, ADR-011): where a row came from.
//!
//! A template is **content**: the content layer resolves it, with its
//! inheritance, into plain data (`parva_content`), and the game turns that data
//! into a typed row with its own parser. The engine adds nothing to that on
//! purpose, so a template can fill any table of any game.
//!
//! What the engine does keep is the **origin**: which template a row was made
//! from. It is the answer to "why does this province have these numbers" in the
//! explain tree ("from the template `frontier_province`"), and a row made by the
//! game's code instead of from a template simply has none.
//!
//! The origin is a row of the `template_origin` pair table, keyed by the row
//! ([`TaggedRow`]), holding the template's content index. It is ordinary state:
//! hashed and saved. A game records it right after it inserts the row
//! ([`ApplyCtx::record_template_origin`]) and forgets it when the row goes
//! ([`ApplyCtx::forget_template_origin`]).

use crate::Table;
use crate::effect::ApplyCtx;
use crate::system::SystemError;
use crate::tag::{RawRef, RowRefColumn, TagSource, TaggedRow};

/// Which template a row was made from: a row of the `template_origin` pair table.
///
/// `owner` is the row's packed raw id and `tagged_key` carries the [`TableTag`] of its
/// table (with a zero index), so rows of two tables never share an origin.
///
/// [`TableTag`]: crate::TableTag
#[derive(Table)]
#[table(name = "template_origin", id = TemplateOriginId, kind = Pair, key = (owner, tagged_key))]
pub struct TemplateOrigin {
    /// The row that was made from the template.
    pub owner: RawRef,
    /// The tag of the owner's table.
    pub tagged_key: RawRef,
    /// The template, as its content index.
    pub template: u32,
}

fn origin_key(owner: TaggedRow) -> (RawRef, RawRef) {
    (RawRef::from_raw(owner.raw), RawRef::tagged(0, owner.table))
}

impl TemplateOriginTable {
    /// The content index of the template `owner` was made from.
    pub fn template_of(&self, owner: TaggedRow) -> Option<u32> {
        let (row, slot) = origin_key(owner);
        self.get_template(self.find(row, slot)?)
    }
}

impl ApplyCtx<'_> {
    /// Notes that `owner` was made from the template `template`, replacing an
    /// origin it had.
    ///
    /// # Errors
    ///
    /// The caller must declare the `template_origin` table for writing, and the
    /// owner must be a row.
    pub fn record_template_origin(
        &mut self,
        owner: TaggedRow,
        template: u32,
    ) -> Result<(), SystemError> {
        if owner.is_none() {
            return Err(SystemError::Failed(
                "a template origin needs an owner row".to_owned(),
            ));
        }
        let (row, slot) = origin_key(owner);
        self.table_mut::<TemplateOriginTable>()?
            .upsert(TemplateOrigin {
                owner: row,
                tagged_key: slot,
                template,
            })
            .map_err(|source| SystemError::Failed(format!("template origin: {source}")))?;
        Ok(())
    }

    /// Forgets the origin of `owner`. `Ok(false)` when it had none.
    ///
    /// # Errors
    ///
    /// The caller must declare the `template_origin` table for writing.
    pub fn forget_template_origin(&mut self, owner: TaggedRow) -> Result<bool, SystemError> {
        let (row, slot) = origin_key(owner);
        Ok(self
            .table_mut::<TemplateOriginTable>()?
            .remove_pair(row, slot)
            .is_some())
    }
}

pub(crate) fn row_ref_columns() -> [RowRefColumn; 1] {
    [RowRefColumn {
        table: "template_origin",
        column: "owner",
        source: TagSource::KeyGeneration("tagged_key"),
        pair_key: true,
    }]
}
