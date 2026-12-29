//! A known value has to be taken out, which says what to do when it is unknown.

use parva_sim::{ActorView, Fx, Table};

#[derive(Table)]
#[table(name = "nation", id = NationId, kind = Static)]
struct Nation {
    #[observed]
    treasury: Fx,
}

fn richer(view: &ActorView<'_>, id: NationId) -> Result<bool, parva_sim::TableAccessError> {
    let known = view.known(NationTable::TREASURY, id)?;
    let _: Fx = known;
    let _ = known.saturating_add(Fx::ONE);
    Ok(known > Fx::ZERO)
}

fn main() {}
