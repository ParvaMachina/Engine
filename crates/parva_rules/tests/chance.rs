//! Probability: chances, rolls and weighted choices are pure functions of the
//! draw coordinates and the world.

mod common;

use common::{ctx, schema, scopes, world};
use parva_det::{Fx, RngStream, rng_u64, stream_for, weighted_index};
use parva_rules::{
    Chance, ErrorKind, MAX_WEIGHTED_OPTIONS, Probability, WeightedOptionSpec, compile_weighted,
    roll,
};

fn weights_of(options: &[WeightedOptionSpec]) -> Vec<Fx> {
    let data = world();
    let scopes = scopes();
    compile_weighted(options, &schema())
        .unwrap_or_else(|error| panic!("should compile: {error}"))
        .weights(&ctx(&data, &scopes))
}

#[test]
fn probabilities_are_clamped_and_convertible() {
    assert_eq!(Probability::new(Fx::from_int(5)), Probability::ONE);
    assert_eq!(Probability::new(Fx::from_int(-5)), Probability::ZERO);
    assert_eq!(
        Probability::new(Fx::from_raw(2_500)).value(),
        Fx::from_raw(2_500)
    );
    assert_eq!(
        Probability::from_percent(Fx::from_int(25)).value(),
        Fx::from_raw(2_500)
    );
    assert_eq!(
        Probability::from_percent(Fx::from_int(250)),
        Probability::ONE
    );
    // Checked every 10 days, firing after 30 days on average: one pulse in three.
    assert_eq!(
        Probability::from_mean_time(Fx::from_int(30), Fx::from_int(10)).value(),
        Fx::from_raw(3_333)
    );
    // A pulse longer than the mean, or a mean of zero, fires every time.
    assert_eq!(
        Probability::from_mean_time(Fx::from_int(5), Fx::from_int(10)),
        Probability::ONE
    );
    assert_eq!(
        Probability::from_mean_time(Fx::ZERO, Fx::from_int(10)),
        Probability::ONE
    );
    assert_eq!(
        Probability::from_mean_time(Fx::from_int(-3), Fx::from_int(10)),
        Probability::ONE
    );
}

#[test]
fn a_roll_takes_exactly_one_draw_and_ends_are_certain() {
    let mut stream = RngStream::new(1, 2, 3, 4, 5);
    for expected in 1..=500 {
        assert!(roll(Probability::ONE, &mut stream));
        assert_eq!(stream.counter(), expected * 2 - 1);
        assert!(!roll(Probability::ZERO, &mut stream));
        assert_eq!(stream.counter(), expected * 2);
    }
}

#[test]
fn a_roll_is_the_draw_compared_with_the_probability() {
    // Independent derivation: the draw is `rng_u64(seed, stream, counter) % 10_000`
    // (these draws are far from the rejection limit), and the roll is `draw < p * 10_000`.
    let seed = 77;
    let key = stream_for(12, 3, 456, 7);
    for counter in 0..64 {
        let draw = rng_u64(seed, key, counter) % 10_000;
        for raw in [0, 1, 2_500, 5_000, 9_999, 10_000] {
            let mut stream = RngStream::new(seed, 12, 3, 456, 7);
            // Advance to `counter` by taking throwaway draws.
            for _ in 0..counter {
                stream.next_u64();
            }
            let hit = roll(Probability::new(Fx::from_raw(raw)), &mut stream);
            assert_eq!(
                hit,
                i64::try_from(draw).unwrap() < raw,
                "counter {counter}, p {raw}"
            );
        }
    }
}

#[test]
fn rolls_follow_the_probability_and_replay() {
    let probability = Probability::new(Fx::from_raw(2_500));
    let run = || {
        let mut stream = RngStream::new(9, 1, 1, 1, 1);
        (0..4_000)
            .filter(|_| roll(probability, &mut stream))
            .count()
    };
    let hits = run();
    assert!((800..=1_200).contains(&hits), "{hits}");
    assert_eq!(hits, run());
}

#[test]
fn a_chance_is_an_expression_clamped_to_a_probability() {
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let schema = schema();
    let probability = |source: &str| {
        Chance::compile(source, &schema)
            .unwrap_or_else(|error| panic!("`{source}` should compile: {error}"))
            .probability(&ctx)
            .value()
    };
    // actor.stability is 60.
    assert_eq!(
        probability("0.1 + actor.stability / 200"),
        Fx::from_raw(4_000)
    );
    assert_eq!(probability("actor.stability"), Fx::ONE);
    assert_eq!(probability("0 - actor.stability"), Fx::ZERO);
    assert_eq!(
        probability("if(province.coastal, 0.5, 0.1)"),
        Fx::from_raw(5_000)
    );

    let chance = Chance::compile("0.5", &schema).unwrap();
    let mut a = RngStream::new(4, 4, 4, 4, 4);
    let mut b = RngStream::new(4, 4, 4, 4, 4);
    for _ in 0..50 {
        assert_eq!(chance.roll(&ctx, &mut a), chance.roll(&ctx, &mut b));
    }
    assert_eq!(chance.program().ty(), parva_rules::Ty::Fx);
}

#[test]
fn a_chance_must_be_a_number() {
    let error = Chance::compile("actor.is_player", &schema()).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Type);
    assert_eq!(error.kind.code(), "rules.type");
}

#[test]
fn effective_weights_follow_weights_conditions_and_signs() {
    let weights = weights_of(&[
        WeightedOptionSpec::new("1"),
        // actor.stability / 10 = 6
        WeightedOptionSpec::new("actor.stability / 10"),
        // Excluded by its condition.
        WeightedOptionSpec::new("5").when("not actor.is_player"),
        // Kept by its condition.
        WeightedOptionSpec::new("2.5").when("actor.is_player"),
        // Negative weights count as zero.
        WeightedOptionSpec::new("0 - 3"),
    ]);
    assert_eq!(
        weights,
        [
            Fx::ONE,
            Fx::from_int(6),
            Fx::ZERO,
            Fx::from_raw(25_000),
            Fx::ZERO
        ]
    );
}

#[test]
fn picks_are_pure_functions_of_the_coordinates() {
    let specs = [
        WeightedOptionSpec::new("1"),
        WeightedOptionSpec::new("actor.stability / 10"),
        WeightedOptionSpec::new("3"),
    ];
    let choice = compile_weighted(&specs, &schema()).unwrap();
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let raw: Vec<u64> = choice
        .weights(&ctx)
        .into_iter()
        .map(|weight| u64::try_from(weight.raw()).unwrap())
        .collect();
    assert_eq!(raw, [10_000, 60_000, 30_000]);

    for counter in 0..100 {
        let expected = weighted_index(5, 99, counter, &raw);
        assert_eq!(choice.pick_at(&ctx, 5, 99, counter), expected);
        // Asking again, in any order, gives the same answer.
        assert_eq!(choice.pick_at(&ctx, 5, 99, counter), expected);
    }
    // The stream form agrees with the stateless form at the stream's own coordinates.
    let key = stream_for(8, 1, 2, 3);
    let mut stream = RngStream::new(5, 8, 1, 2, 3);
    for counter in 0..20 {
        assert_eq!(
            choice.pick(&ctx, &mut stream),
            choice.pick_at(&ctx, 5, key, counter)
        );
    }
}

#[test]
fn picks_follow_the_weights() {
    let choice = compile_weighted(
        &[
            WeightedOptionSpec::new("1"),
            WeightedOptionSpec::new("3"),
            WeightedOptionSpec::new("5").when("false"),
        ],
        &schema(),
    )
    .unwrap();
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut counts = [0u32; 3];
    for counter in 0..4_000 {
        counts[choice.pick_at(&ctx, 3, 3, counter).unwrap()] += 1;
    }
    assert!((800..=1_200).contains(&counts[0]), "{counts:?}");
    assert!((2_800..=3_200).contains(&counts[1]), "{counts:?}");
    assert_eq!(counts[2], 0, "an excluded option is never picked");
}

#[test]
fn nothing_to_pick_takes_no_draw() {
    let choice = compile_weighted(
        &[
            WeightedOptionSpec::new("0"),
            WeightedOptionSpec::new("4").when("false"),
        ],
        &schema(),
    )
    .unwrap();
    let data = world();
    let scopes = scopes();
    let ctx = ctx(&data, &scopes);
    let mut stream = RngStream::new(1, 1, 1, 1, 1);
    assert_eq!(choice.pick(&ctx, &mut stream), None);
    assert_eq!(stream.counter(), 0);
    assert_eq!(choice.pick_at(&ctx, 1, 1, 0), None);

    let empty = compile_weighted(&[], &schema()).unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.pick(&ctx, &mut stream), None);
}

#[test]
fn weighted_choices_report_reads_and_locate_errors() {
    let schema = schema();
    let choice = compile_weighted(
        &[
            WeightedOptionSpec::new("actor.stability").when("province.coastal"),
            WeightedOptionSpec::new("target.treasury"),
        ],
        &schema,
    )
    .unwrap();
    let reads: Vec<String> = choice.read_set().iter().map(ToString::to_string).collect();
    assert_eq!(
        reads,
        ["country.stability", "country.treasury", "province.coastal"]
    );
    assert_eq!(choice.len(), 2);

    let error = compile_weighted(
        &[
            WeightedOptionSpec::new("1"),
            WeightedOptionSpec::new("actor.is_player"),
        ],
        &schema,
    )
    .unwrap_err();
    assert_eq!(error.location, "[1].weight");
    assert_eq!(error.error.kind, ErrorKind::Type);

    let error =
        compile_weighted(&[WeightedOptionSpec::new("1").when("actor.rank")], &schema).unwrap_err();
    assert_eq!(error.location, "[0].when");
    assert_eq!(error.error.kind, ErrorKind::NotCondition);
}

#[test]
fn weighted_choices_report_clock_and_event_dependencies() {
    let schema = schema();
    let choice = compile_weighted(
        &[
            WeightedOptionSpec::new("if(year() > 1500, 2, 1)"),
            WeightedOptionSpec::new("1").when("had_event(\"base:plague\", 30)"),
            WeightedOptionSpec::new("1").when("had_event(\"base:famine\", 5)"),
            WeightedOptionSpec::new("2").when("had_event(\"base:plague\", 90)"),
        ],
        &schema,
    )
    .unwrap();
    assert!(choice.uses_clock());
    assert_eq!(choice.event_ids(), ["base:famine", "base:plague"]);
    assert!(choice.read_set().is_empty());

    let plain = compile_weighted(&[WeightedOptionSpec::new("actor.rank")], &schema).unwrap();
    assert!(!plain.uses_clock());
    assert!(plain.event_ids().is_empty());

    let chance = Chance::compile(
        "if(had_event(\"base:plague\", 9), 0.5, tick() / 100000)",
        &schema,
    )
    .unwrap();
    assert!(chance.uses_clock());
    assert_eq!(chance.event_ids(), ["base:plague"]);
    assert!(!Chance::compile("0.5", &schema).unwrap().uses_clock());
}

#[test]
fn option_ceiling() {
    let schema = schema();
    let fits = vec![WeightedOptionSpec::new("1"); MAX_WEIGHTED_OPTIONS];
    assert!(compile_weighted(&fits, &schema).is_ok());
    let over = vec![WeightedOptionSpec::new("1"); MAX_WEIGHTED_OPTIONS + 1];
    let error = compile_weighted(&over, &schema).unwrap_err();
    assert_eq!(error.error.kind, ErrorKind::Limit);
    assert_eq!(error.error.kind.code(), "rules.limit");
    assert_eq!(error.location, "");
}
