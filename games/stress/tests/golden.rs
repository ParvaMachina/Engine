//! The pinned hash of the smallest profile: one year on the synthetic map of seed 1, with
//! every load. It is the same on every platform, and a change of it means that the run
//! computes something else: an engine change that moves it needs the same care as one that
//! moves the reference game's hashes.

mod common;

use common::*;

const S1K_ONE_YEAR: &str = "0x455b6ba0da05a572";

#[test]
fn the_smallest_profile_hashes_as_before() {
    let dir = scratch("golden");
    let map = map_file(&dir, 1_000);
    let run = result(&["--map", &map, "--profile", "s1k", "run", "--years", "1"]);
    assert_eq!(hash(&run), S1K_ONE_YEAR);
}
