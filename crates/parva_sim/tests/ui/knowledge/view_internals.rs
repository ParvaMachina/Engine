//! What a view reads from is private.

use parva_sim::{ActorView, PlayerView};

fn actor(view: &ActorView<'_>) {
    let _ = view.truth;
    let _ = view.view;
}

fn player(view: &PlayerView<'_>) {
    let _ = view.truth;
}

fn main() {}
