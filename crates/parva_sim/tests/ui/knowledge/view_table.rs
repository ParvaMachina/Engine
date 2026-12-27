//! A view has no way to a table.

use parva_sim::{ActorView, Fx, PlayerView, Table};

#[derive(Table)]
#[table(name = "nation", id = NationId, kind = Static)]
struct Nation {
    #[observed]
    treasury: Fx,
}

fn actor(view: &ActorView<'_>) {
    let _ = view.table::<NationTable>();
}

fn player(view: &PlayerView<'_>) {
    let _ = view.table::<NationTable>();
}

fn main() {}
