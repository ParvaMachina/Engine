//! Determinism tests: the state hash must not depend on the thread count.

#[allow(dead_code)]
#[path = "../src/systems.rs"]
mod systems;

use systems::{GOLDEN_HASH, GOLDEN_SEED, GOLDEN_TICKS, Sim, simulate};

/// Thread counts under test: 1, 4, an odd count, and what the machine offers.
fn thread_counts() -> Vec<usize> {
    let hardware = std::thread::available_parallelism().map_or(2, usize::from);
    let mut counts = vec![1, 4, 7, hardware.max(2)];
    counts.sort_unstable();
    counts.dedup();
    counts
}

#[test]
fn golden() {
    for threads in thread_counts() {
        let run = simulate(GOLDEN_SEED, GOLDEN_TICKS, threads, 0);
        assert_eq!(
            run.threads, threads,
            "the pool must really have that many workers"
        );
        assert_eq!(
            run.final_hash, GOLDEN_HASH,
            "{threads} thread(s): got {:#018x}, embedded {GOLDEN_HASH:#018x}",
            run.final_hash
        );
    }
}

#[test]
fn checkpoints_agree_across_thread_counts() {
    let reference = simulate(GOLDEN_SEED, 600, 1, 50);
    assert_eq!(reference.checkpoints.len(), 12);
    for threads in thread_counts() {
        let run = simulate(GOLDEN_SEED, 600, threads, 50);
        assert_eq!(
            run.checkpoints, reference.checkpoints,
            "{threads} thread(s)"
        );
        assert_eq!(run.final_hash, reference.final_hash, "{threads} thread(s)");
    }
}

#[test]
fn decide_is_a_pure_function_of_the_world() {
    // The same world decided under different pools gives the same canonical
    // effect list, even though the arrival order is free to differ.
    let mut sim = Sim::new(GOLDEN_SEED);
    for tick in 0..40 {
        sim.tick(tick);
    }
    let canonical = |threads: usize| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("thread pool")
            .install(|| sim.decide_canonical(40))
    };
    let reference = canonical(1);
    assert!(reference.len() > 1_000, "the tick should emit many effects");
    for threads in thread_counts() {
        assert_eq!(canonical(threads), reference, "{threads} thread(s)");
    }
}

#[test]
fn canonical_order_resolves_conflicts() {
    // System 1 and system 0 both write column 1; after the sort the higher
    // system sits last for every contended cell, and that effect is the one kept.
    let sim = Sim::new(GOLDEN_SEED);
    let effects = sim.decide_canonical(0);
    let mut contended = 0;
    for pair in effects.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if (a.table, a.col, a.row) == (b.table, b.col, b.row) {
            contended += 1;
            assert!(a.system < b.system || (a.system == b.system && a.seq < b.seq));
        }
    }
    assert!(
        contended > 0,
        "the systems are meant to collide on some cells"
    );
}

#[test]
fn hash_depends_on_seed_and_tick_count() {
    let base = simulate(GOLDEN_SEED, 50, 4, 0).final_hash;
    assert_ne!(simulate(GOLDEN_SEED ^ 1, 50, 4, 0).final_hash, base);
    assert_ne!(simulate(GOLDEN_SEED, 51, 4, 0).final_hash, base);
}
