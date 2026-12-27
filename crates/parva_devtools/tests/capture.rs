//! A capture copies what only the simulation holds: the command log with its lanes, the causality
//! log with the reasons behind refusals, and who wrote each cell last.

#![allow(missing_docs)]

mod common;

use parva_devtools::capture::{outcome_label, source_label, writer_label};
use parva_devtools::commands::{CommandFilter, filter_commands, refusal_blocks};
use parva_devtools::events::{EventLimits, read_events, subscriber_lines};
use parva_devtools::writes::cell_sentence;
use parva_devtools::{CaptureRequest, CellRef, NoNames, capture_sim};
use parva_sim::{CommandOutcome, Issuer, Writer};

use common::{Bump, host, run_ticks, sim, sim_with_rows};

fn watched_sim() -> parva_sim::Sim {
    let mut sim = sim();
    sim.set_attribution(true);
    sim.set_causality(Some(1024));
    sim
}

#[test]
fn a_capture_lists_the_log_the_reasons_and_the_writers() {
    let host = host(watched_sim());
    let view = host.view().clone();
    view.submit(Issuer(1), 1, Bump { row: 0, by: 4 })
        .expect("queued");
    run_ticks(&host, 1);
    // A refusal at the boundary: the row does not exist, which only `apply` finds out.
    view.submit(Issuer(1), 2, Bump { row: 9, by: 1 })
        .expect("queued");
    run_ticks(&host, 8);

    let request = CaptureRequest {
        writers_of: Some("counter".to_owned()),
        ..CaptureRequest::default()
    };
    let hash = host.latest().hash;
    let capture = host
        .inspect(move |host| capture_sim(host.sim(), &request))
        .expect("a capture");
    assert_eq!(
        host.generation(),
        0,
        "a capture does not restart the session"
    );
    assert_eq!(host.latest().hash, hash);
    assert_eq!(capture.hash, hash, "it saw the state the session published");
    assert_eq!(capture.tick, 9);

    // The command log, with the lane and the outcome of every entry.
    assert_eq!(capture.commands_total, 2);
    let applied = &capture.commands[0];
    assert_eq!(outcome_label(&applied.record.outcome), "applied");
    assert_eq!(
        source_label(&NoNames, &capture.systems, applied.source),
        "external"
    );
    let refused = &capture.commands[1];
    assert_eq!(
        refused.record.outcome,
        CommandOutcome::Rejected {
            key: "bump.no_counter".to_owned()
        }
    );
    let newest_first = filter_commands(&capture, &NoNames, &CommandFilter::default());
    assert_eq!(newest_first, [1, 0]);
    let only_refused = CommandFilter {
        text: String::new(),
        refused_only: true,
    };
    assert_eq!(filter_commands(&capture, &NoNames, &only_refused), [1]);

    // The causality log kept the whole refusal.
    let stats = capture.causality.expect("the log is on");
    assert!(stats.len >= 2, "{stats:?}");
    let blocks = refusal_blocks(&capture, &NoNames);
    assert_eq!(blocks.len(), 1);
    assert!(
        blocks[0].0.contains("test.bump") && blocks[0].0.contains("#2"),
        "{:?}",
        blocks[0]
    );
    assert_eq!(blocks[0].1, ["bump.no_counter".to_owned()]);
    // The pulse at tick 3 ran as a subscriber and added a history row.
    let lines = subscriber_lines(&capture, &NoNames);
    assert!(lines.iter().any(|line| line.contains("pulse")), "{lines:?}");

    // Who wrote the counter: the command, at the tick it ran.
    assert!(capture.attribution.enabled);
    assert!(capture.writers_scanned_all);
    let value = capture
        .writers
        .iter()
        .find(|entry| entry.row == 0 && entry.column == "value")
        .expect("the bumped cell has a writer");
    assert!(matches!(
        value.writer,
        Writer::Command {
            kind: "test.bump",
            seq: 1,
            ..
        }
    ));
    assert!(
        writer_label(&NoNames, &capture.systems, &value.writer).contains("`test.bump` by 1 #1"),
        "{}",
        writer_label(&NoNames, &capture.systems, &value.writer)
    );
    let sentence = cell_sentence(&capture, &NoNames, "counter", 0, "value");
    assert!(sentence.starts_with("Last written at tick"), "{sentence}");
    // A cell nobody wrote since attribution started says so.
    let untouched = cell_sentence(&capture, &NoNames, "counter", 1, "value");
    assert!(
        untouched.contains("Not written since attribution started"),
        "{untouched}"
    );
}

#[test]
fn without_the_development_tools_a_capture_says_so() {
    let sim = sim();
    let capture = capture_sim(&sim, &CaptureRequest::default());
    assert!(capture.causality.is_none());
    assert!(!capture.attribution.enabled);
    assert!(capture.commands.is_empty());
    let sentence = cell_sentence(&capture, &NoNames, "counter", 0, "value");
    assert_eq!(sentence, "Write attribution is off.");
}

#[test]
fn a_capture_reads_the_simulation_and_leaves_its_hash_alone() {
    let mut sim = watched_sim();
    sim.run(5).expect("five ticks");
    let hash = sim.world().hash();
    let request = CaptureRequest {
        writers_of: Some("counter".to_owned()),
        ..CaptureRequest::default()
    };
    let capture = capture_sim(&sim, &request);
    assert_eq!(capture.hash, hash);
    assert_eq!(sim.world().hash(), hash);
    assert_eq!(capture.tick, 5);
    // An unknown table lists nothing and says it looked at all of it.
    let none = capture_sim(
        &sim,
        &CaptureRequest {
            writers_of: Some("nothing".to_owned()),
            ..CaptureRequest::default()
        },
    );
    assert!(none.writers.is_empty() && none.writers_scanned_all);
}

#[test]
fn the_caches_are_verified_only_when_the_request_asks() {
    let sim = sim();
    let capture = capture_sim(&sim, &CaptureRequest::default());
    assert_eq!(capture.cache_check, None);
    let checked = capture_sim(
        &sim,
        &CaptureRequest {
            verify_caches: true,
            ..CaptureRequest::default()
        },
    );
    let check = checked.cache_check.expect("verified");
    assert_eq!((check.tick, check.result), (0, Ok(())));
}

#[test]
fn a_written_cell_beyond_the_listed_rows_is_not_called_unwritten() {
    let mut sim = sim_with_rows(600);
    sim.set_attribution(true);
    let host = host(sim);
    for row in 0..600 {
        host.view()
            .submit(Issuer(1), u64::from(row) + 1, Bump { row, by: 1 })
            .expect("queued");
    }
    run_ticks(&host, 1);
    let take = |cell: Option<CellRef>| {
        let request = CaptureRequest {
            writers_of: Some("counter".to_owned()),
            cell,
            ..CaptureRequest::default()
        };
        host.inspect(move |host| capture_sim(host.sim(), &request))
            .expect("a capture")
    };

    let capture = take(None);
    assert_eq!(capture.commands_total, 600);
    assert_eq!(capture.writers.len(), 500);
    assert!(capture.writers_scanned_all && !capture.writers_listed_all);
    let sentence = cell_sentence(&capture, &NoNames, "counter", 550, "value");
    assert!(
        sentence.contains("Not among the cells this capture lists"),
        "{sentence}"
    );

    // Asked about by name, the cell has its writer.
    let capture = take(Some(CellRef {
        table: "counter".to_owned(),
        row: 550,
        column: "value".to_owned(),
    }));
    let sentence = cell_sentence(&capture, &NoNames, "counter", 550, "value");
    assert!(
        sentence.starts_with("Last written at tick") && sentence.contains("#551"),
        "{sentence}"
    );
}

#[test]
fn the_event_inspector_decodes_the_history_the_run_left() {
    let mut sim = sim();
    sim.run(20).expect("twenty ticks");
    let report = read_events(&sim.snapshot(), &NoNames, EventLimits::default());
    // Pulses at ticks 3, 10 and 17 recorded themselves; the next one (24) is scheduled.
    assert!(report.has_history_table);
    assert_eq!(report.history_total, 3);
    let ticks: Vec<u64> = report.history.iter().map(|row| row.tick).collect();
    assert_eq!(ticks, [17, 10, 3]);
    assert!(
        report
            .history
            .iter()
            .all(|row| row.def == common::PULSE_DEF)
    );
    assert_eq!(report.history[0].event, "event #4");
    assert_eq!(report.history[0].scope, "row #1");
    assert_eq!(report.queued_total, 1);
    assert_eq!(report.queued[0].due, 24);
    assert_eq!(report.queued[0].kind_text, "kind 5");
    assert!(report.pending.is_empty());
}
