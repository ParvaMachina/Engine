//! The debug console: a line typed in it becomes a command on the simulation's queue, and shows up
//! in the command log at its tick boundary like the player's.

#![allow(missing_docs)]

mod common;

use parva_devtools::{
    CaptureRequest, Console, ConsoleCx, ConsoleHandler, ConsoleVerb, capture_sim,
};
use parva_sim::{CommandOutcome, CommandSource, Issuer};

use common::{Bump, host, run_ticks, sim};

/// The issuer and the sequence numbers the console's commands travel under.
const CONSOLE: Issuer = Issuer(900);

struct Verbs {
    seq: u64,
}

impl ConsoleHandler for Verbs {
    fn verbs(&self) -> Vec<ConsoleVerb> {
        vec![
            ConsoleVerb {
                name: "bump",
                usage: "<row> <by>",
                summary: "adds to a counter",
            },
            ConsoleVerb {
                name: "boom",
                usage: "",
                summary: "panics",
            },
        ]
    }

    fn run(&mut self, cx: &ConsoleCx<'_>, verb: &str, args: &[String]) -> Result<String, String> {
        match verb {
            "bump" => {
                let [row, by] = args else {
                    return Err("usage: bump <row> <by>".to_owned());
                };
                let row: u32 = row.parse().map_err(|_| format!("`{row}` is not a row"))?;
                let by: u32 = by.parse().map_err(|_| format!("`{by}` is not a number"))?;
                self.seq += 1;
                let receipt = cx
                    .view
                    .submit(CONSOLE, self.seq, Bump { row, by })
                    .map_err(|error| error.to_string())?;
                Ok(format!("queued #{}", receipt.seq))
            }
            "boom" => panic!("the verb broke"),
            other => Err(format!("unknown command `{other}`")),
        }
    }
}

#[test]
fn a_command_typed_in_the_console_lands_in_the_command_log() {
    let host = host(sim());
    let mut console = Console::new(Box::new(Verbs { seq: 0 }));
    let published = host.latest();
    let cx = ConsoleCx {
        view: host.view(),
        published: &published,
    };

    let line = console.execute("bump 1 5", &cx).expect("a line");
    assert_eq!(line.result, Ok("queued #1".to_owned()));
    assert_eq!(console.lines().len(), 1);

    // The command waits for its tick boundary; once a tick ran it is in the log.
    run_ticks(&host, 1);
    let capture = host
        .inspect(|host| capture_sim(host.sim(), &CaptureRequest::default()))
        .expect("a capture");
    assert_eq!(
        host.generation(),
        0,
        "the capture did not restart the session"
    );
    let row = capture
        .commands
        .iter()
        .find(|row| row.record.kind == "test.bump")
        .expect("the console's command is in the log");
    assert_eq!(row.record.issuer, CONSOLE);
    assert_eq!(row.record.seq, 1);
    assert_eq!(row.record.outcome, CommandOutcome::Applied);
    assert_eq!(row.source, CommandSource::External);
    assert_eq!(capture.commands_total, 1);

    // The world changed through the command, not through the console.
    let published = host.latest();
    let counters = published
        .snapshot
        .table::<common::CounterTable>()
        .expect("the table");
    assert_eq!(counters.get_value(common::CounterId::new(1, 0)), Some(25));
}

#[test]
fn a_refused_command_never_reaches_the_log_and_the_console_says_why() {
    let host = host(sim());
    let mut console = Console::new(Box::new(Verbs { seq: 0 }));
    let published = host.latest();
    let cx = ConsoleCx {
        view: host.view(),
        published: &published,
    };
    // Zero is refused by the command's own validation, at submit time.
    let line = console.execute("bump 0 0", &cx).expect("a line");
    let why = line.result.expect_err("refused");
    assert!(why.contains("bump.nothing"), "{why}");
    assert_eq!(host.view().sender().depth(), 0, "nothing was queued");
}

#[test]
fn the_console_survives_what_the_user_and_the_game_get_wrong() {
    let host = host(sim());
    let mut console = Console::new(Box::new(Verbs { seq: 0 }));
    let published = host.latest();
    let cx = ConsoleCx {
        view: host.view(),
        published: &published,
    };

    let missing = console.execute("nothing_here", &cx).expect("a line");
    assert!(
        missing
            .result
            .expect_err("unknown")
            .contains("unknown command")
    );
    let open = console.execute("bump \"1", &cx).expect("a line");
    assert!(open.result.expect_err("quote").contains("not closed"));
    let few = console.execute("bump 1", &cx).expect("a line");
    assert!(few.result.expect_err("usage").contains("usage"));
    assert!(console.execute("   ", &cx).is_none());

    // A verb that panics ends its line, not the console.
    let boom = console.execute("boom", &cx).expect("a line");
    let why = boom.result.expect_err("a panic");
    assert!(
        why.contains("panicked") && why.contains("the verb broke"),
        "{why}"
    );
    let after = console.execute("help", &cx).expect("a line");
    let text = after.result.expect("help works");
    assert!(text.contains("bump") && text.contains("clear"), "{text}");
    let one = console.execute("help bump", &cx).expect("a line");
    assert_eq!(
        one.result,
        Ok("bump <row> <by>: adds to a counter".to_owned())
    );

    // `clear` empties the screen, and the history keeps what was typed.
    assert!(console.execute("clear", &cx).is_none());
    assert!(console.lines().is_empty());
    assert!(console.history().iter().any(|line| line == "boom"));
}
