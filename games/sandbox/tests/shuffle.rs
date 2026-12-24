//! Order shuffling of the whole game: the world hash is the same whatever order
//! the effects of one system's entities are applied in
//! (`--shuffle-order <seed>:entities`).

mod common;

use common::*;
use parva_sim::Shuffle;

/// Long enough for two constructions of one country to be re-planned in the same
/// tick (tick 1042 of seed 1), which is where the sequence numbers of their
/// completion events once followed the shuffled order.
const TICKS: u64 = 1_100;

#[test]
fn shuffling_the_entities_of_a_system_moves_no_tick_hash() {
    let db = base_db();
    let mut plain = new_sim(&db, SEED);
    plain.run_until(TICKS).expect("the plain run");

    for shuffle_seed in [7, 8] {
        let mut shuffled = new_sim(&db, SEED);
        shuffled.set_shuffle(Some(Shuffle::with_entities(shuffle_seed)));
        shuffled.run_until(TICKS).expect("the shuffled run");
        let diverged = plain
            .hash_log()
            .entries()
            .iter()
            .zip(shuffled.hash_log().entries())
            .find(|(a, b)| a != b)
            .map(|(a, _)| a.tick);
        assert_eq!(diverged, None, "shuffle seed {shuffle_seed}");
        assert_eq!(shuffled.world().hash(), plain.world().hash());
    }
}
