//! The commands of the stress world. The `commands` load has every actor send [`SetFocus`]
//! once a month, which fills the command log and the queue of commands waiting for their
//! tick; the orders of the `ai` load are [`DevelopProvince`] and [`ClaimProvince`].

use parva_ai::{AiMemoryTable, confirm};
use parva_det::Fx;
use parva_sim::{
    ApplyCtx, ByteReader, CanonWriter, Command, DecodeError, Denial, FieldKind, Issuer,
    PayloadLayout, PayloadSchema, RefMapper, RowId, RowTable, Snapshot, TaggedRow,
};

use crate::KIND_LAND;
use crate::ai::{CLAIM, DEVELOP};
use crate::systems::advanced;
use crate::tables::{ActorId, ActorTable, ProvinceId, ProvinceTable};

/// Provinces an actor keeps: no claim takes one of the last, so that every actor always has
/// land to give orders about.
pub const MIN_HOLDING: usize = 5;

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

/// The payload of an order of the `ai` load: the actor, then the province.
const ORDER_PAYLOAD: PayloadSchema = PayloadSchema::Declared(PayloadLayout::from_static(&[
    FieldKind::RowRaw(RowTable::Fixed("actor")),
    FieldKind::RowRaw(RowTable::Fixed("province")),
]));

fn encode_order(actor: ActorId, province: ProvinceId, out: &mut CanonWriter<Vec<u8>>) {
    out.write_u64(actor.to_raw()).write_u64(province.to_raw());
}

fn decode_order(input: &mut ByteReader<'_>) -> Result<(ActorId, ProvinceId), DecodeError> {
    let id = |raw: u64| (raw as u32, (raw >> 32) as u32);
    let (actor, generation) = id(input.read_u64()?);
    let actor = ActorId::new(actor, generation);
    let (province, generation) = id(input.read_u64()?);
    Ok((actor, ProvinceId::new(province, generation)))
}

/// The issuer speaks for a live actor and the province is land.
fn check_order(
    actors: &ActorTable,
    provinces: &ProvinceTable,
    issuer: Issuer,
    actor: ActorId,
    province: ProvinceId,
) -> Result<(), Denial> {
    if !actors.contains(actor) || issuer != issuer_of(actor) {
        return Err(Denial::new("stress.not_the_actor"));
    }
    if provinces.get_kind(province) != Some(KIND_LAND) {
        return Err(Denial::new("stress.not_land"));
    }
    Ok(())
}

/// The tables an order reads; a world without the memory of the AI takes none.
fn order_tables(view: &Snapshot) -> Result<(&ActorTable, &ProvinceTable), Denial> {
    view.table::<AiMemoryTable>().ok_or_else(missing_table)?;
    let actors = view.table::<ActorTable>().ok_or_else(missing_table)?;
    let provinces = view.table::<ProvinceTable>().ok_or_else(missing_table)?;
    Ok((actors, provinces))
}

/// Tells the AI that its order went through.
fn confirmed(
    ctx: &mut ApplyCtx<'_>,
    actor: ActorId,
    action: u32,
    province: ProvinceId,
) -> Result<(), Denial> {
    let target = Some(TaggedRow::of(province));
    confirm(ctx, TaggedRow::of(actor), action, target).map_err(|_| missing_table())?;
    Ok(())
}

/// An actor develops a province it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevelopProvince {
    /// Who.
    pub actor: ActorId,
    /// Which.
    pub province: ProvinceId,
}

impl DevelopProvince {
    fn check(
        self,
        actors: &ActorTable,
        provinces: &ProvinceTable,
        issuer: Issuer,
    ) -> Result<(), Denial> {
        check_order(actors, provinces, issuer, self.actor, self.province)?;
        if provinces.get_owner(self.province) != Some(self.actor) {
            return Err(Denial::new("stress.not_held"));
        }
        Ok(())
    }
}

impl Command for DevelopProvince {
    const KIND: &'static str = "stress.develop";
    const PAYLOAD: PayloadSchema = ORDER_PAYLOAD;
    // `check` is all `apply` refuses on; the rest is a bug in the wiring.
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        encode_order(self.actor, self.province, out);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let (actor, province) = decode_order(input)?;
        Ok(DevelopProvince { actor, province })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        let (actors, provinces) = order_tables(view)?;
        self.check(actors, provinces, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx
            .issuer()
            .ok_or_else(|| Denial::new("stress.not_the_actor"))?;
        let provinces = ctx.table::<ProvinceTable>().map_err(|_| missing_table())?;
        let actors = ctx.table::<ActorTable>().map_err(|_| missing_table())?;
        self.check(actors, provinces, issuer)?;
        let provinces = ctx
            .table_mut::<ProvinceTable>()
            .map_err(|_| missing_table())?;
        if let Some(development) = provinces.get_development(self.province) {
            provinces.set_development(self.province, advanced(development, Fx::from_int(1)));
        }
        confirmed(ctx, self.actor, DEVELOP, self.province)
    }
}

/// An actor takes a province another one holds, as long as that one keeps
/// [`MIN_HOLDING`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimProvince {
    /// Who.
    pub actor: ActorId,
    /// Which.
    pub province: ProvinceId,
}

impl ClaimProvince {
    fn check(
        self,
        actors: &ActorTable,
        provinces: &ProvinceTable,
        issuer: Issuer,
    ) -> Result<(), Denial> {
        check_order(actors, provinces, issuer, self.actor, self.province)?;
        let holder = provinces.get_owner(self.province).unwrap_or(ActorId::NONE);
        if holder == self.actor {
            return Err(Denial::new("stress.already_held"));
        }
        if !holder.is_none() && provinces.by_owner(holder).len() <= MIN_HOLDING {
            return Err(Denial::new("stress.last_provinces"));
        }
        Ok(())
    }
}

impl Command for ClaimProvince {
    const KIND: &'static str = "stress.claim";
    const PAYLOAD: PayloadSchema = ORDER_PAYLOAD;
    // `check` is all `apply` refuses on; the rest is a bug in the wiring.
    const APPLY_NEVER_REFUSES: bool = true;

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        encode_order(self.actor, self.province, out);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        let (actor, province) = decode_order(input)?;
        Ok(ClaimProvince { actor, province })
    }

    fn validate(&self, view: &Snapshot, issuer: Issuer) -> Result<(), Denial> {
        let (actors, provinces) = order_tables(view)?;
        self.check(actors, provinces, issuer)
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let issuer = ctx
            .issuer()
            .ok_or_else(|| Denial::new("stress.not_the_actor"))?;
        let provinces = ctx.table::<ProvinceTable>().map_err(|_| missing_table())?;
        let actors = ctx.table::<ActorTable>().map_err(|_| missing_table())?;
        self.check(actors, provinces, issuer)?;
        ctx.table_mut::<ProvinceTable>()
            .map_err(|_| missing_table())?
            .set_owner(self.province, self.actor);
        confirmed(ctx, self.actor, CLAIM, self.province)
    }
}
