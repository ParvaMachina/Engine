//! Only an observed column is known through news.

use parva_sim::{ActorView, Fx, Table};

#[derive(Table)]
#[table(name = "nation", id = NationId, kind = Static)]
struct Nation {
    #[observed]
    treasury: Fx,
    tax: Fx,
}

fn tax(view: &ActorView<'_>, id: NationId) {
    let _ = view.known(NationTable::TAX, id);
}

fn main() {}
