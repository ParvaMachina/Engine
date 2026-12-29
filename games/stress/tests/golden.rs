//! The pinned hash of the smallest profile: one year on the synthetic map of seed 1, with
//! every load. It is the same on every platform, and a change of it means that the run
//! computes something else: an engine change that moves it needs the same care as one that
//! moves the reference game's hashes.
//!
//! **M3b, phase 04:** two changes of what keys a random draw moved the value, on
//! purpose, one after the other; nothing else did.
//!
//! - The streams and the waiting orders are keyed by a hash of the system's name
//!   instead of its registration index (`SystemKey`, ADR-010):
//!   `0x455b6ba0da05a572` became `0x518cf4628af2a7ac`.
//! - An event subscriber no longer draws by the event's number in the queue but
//!   by its own name, what the event is and which of the identical ones of the
//!   tick it is: `0x518cf4628af2a7ac` became the value below. The pulses of this
//!   world draw in a subscriber; the sandbox's subscribers draw nothing, so its
//!   values did not move with this one.

mod common;

use common::*;

const S1K_ONE_YEAR: &str = "0x2751117c9045196e";

#[test]
fn the_smallest_profile_hashes_as_before() {
    let dir = scratch("golden");
    let map = map_file(&dir, 1_000);
    let run = result(&["--map", &map, "--profile", "s1k", "run", "--years", "1"]);
    assert_eq!(hash(&run), S1K_ONE_YEAR);
}
