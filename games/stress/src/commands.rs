//! The one command of the stress world. The `commands` load has every actor send it once a
//! month, which fills the command log and the queue of commands waiting for their tick.

use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, DecodeError, Denial, FieldKind, Issuer,
    PayloadLayout, PayloadSchema, RefMapper, RowId, RowTable, Snapshot,
};

use crate::KIND_LAND;
use crate::tables::{ActorId, ActorTable, ProvinceId, ProvinceTable};

/// The issuer that speaks for `actor`: its row plus one (issuer `0` is nobody).
pub fn issuer_of(actor: ActorId) -> Issuer {
    Issuer(actor.index().saturating_add(1))
}

/// Which actor `issuer` speaks for, and who speaks for it once the rows of a
/// save have moved (`parva_sim::IssuerMapFn`).
///
/// # Errors
///
/// The mapper refuses the actor's row.
pub fn remap_issuer(issuer: Issuer, mapper: &mut dyn RefMapper) -> Result<Issuer, String> {
    match issuer.0.checked_sub(1) {
        Some(row) => Ok(Issuer(mapper.row("actor", row)?.saturating_add(1))),
        None => Ok(issuer),
    }
}

/// An actor turns its attention to a land province.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetFocus {
    /// Who.
    pub actor: ActorId,
    /// Where to.
    pub province: ProvinceId,
}

impl SetFocus {
    fn check(
        self,
        actors: &ActorTable,
        provinces: &ProvinceTable,
        issuer: Issuer,
    ) -> Result<(), Denial> {
        if !actors.contains(self.actor) || issuer != issuer_of(self.actor) {
            return Err(Denial::new("stress.not_the_actor"));
        }
        if provinces.get_kind(self.province) != Some(KIND_LAND) {
            return Err(Denial::new("stress.not_land"));
        }
        Ok(())
    }
}

/// A table the world does not have is a bug in the wiring; the command is refused.
fn missing_table() -> Denial {
    Denial::new("stress.table_unavailable")
}

impl Command for SetFocus {
    const KIND: &'static str = "stress.set_focus";
    const PAYLOAD: PayloadSchema = PayloadSchema::Declared(PayloadLayout::from_static(&[
        FieldKind::RowRaw(RowTable::Fixed("actor")),
        FieldKind::RowRaw(RowTable::Fixed("province")),
    ]));
    // `check` is all `apply` refuses on; the rest is a bug in the wiring.
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u64(self.actor.to_raw())
            .write_u64(self.province.to_raw());
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let id = |raw: u64| (raw as u32, (raw >> 32) as u32);
        let (actor, generation) = id(input.read_u64()?);
        let actor = ActorId::new(actor, generation);
        let (province, generation) = id(input.read_u64()?);
        let province = ProvinceId::new(province, generation);
        Ok(SetFocus { actor, province })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        let actors = view.table::<ActorTable>().ok_or_else(missing_table)?;
        let provinces = view.table::<ProvinceTable>().ok_or_else(missing_table)?;
        self.check(actors, provinces, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx
            .issuer()
            .ok_or_else(|| Denial::new("stress.not_the_actor"))?;
        let provinces = ctx.table::<ProvinceTable>().map_err(|_| missing_table())?;
        let actors = ctx.table::<ActorTable>().map_err(|_| missing_table())?;
        self.check(actors, provinces, issuer)?;
        let actors = ctx.table_mut::<ActorTable>().map_err(|_| missing_table())?;
        actors.set_focus(self.actor, self.province);
        if let Some(orders) = actors.get_orders(self.actor) {
            actors.set_orders(self.actor, orders.wrapping_add(1));
        }
        Ok(())
    }
}
