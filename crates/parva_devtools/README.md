# parva_devtools

Developer tools: an `egui` window with a table inspector, event, command, write and rule inspectors, knowledge and AI panels, a timeline, a debug console, a localisation report and a system and frame profile, as an overlay of the client loop.

- **Layer:** 4, tools
- **Workspace dependencies:** `parva_app`, `parva_ui`, `parva_gfx`, `parva_platform`, `parva_host`, `parva_sim`, `parva_det`

## What is in it

| Tab | What it shows | Where the data comes from |
|---|---|---|
| Tables | every table as rows and columns; a history ring is read as a series with a small plot; a cell edit is a proposal | the published snapshot, through reflection; the game's `EditHandler` |
| Events | the `event_history` ring, pending choices, the event queue, the subscribers that ran | the published snapshot; the names the game gives its content (`NameSource`) |
| Commands | the command log (lane, outcome, payload) and the reason behind each refusal | a `SimCapture` (read-only look at the host) |
| Writes | who wrote each cell of the open table last, and when; it says "not written" only when the capture can know it | a `SimCapture` |
| Rules | the game's rules and the explanation of one for one row | the game's `RuleSource` |
| Knowledge | what one actor knows of an observed table against what is true, with the age and source of each value; it can paint the map with "known differs" or "news age" | the game's `KnowledgeSource` |
| AI | an actor's goals and memory, its recorded decisions, budgets and refused orders, and the score tree of a decision replayed on demand | the game's `AiSource` |
| Timeline | keyframes, the seek, what a seek does before it is asked for, a restart after a content swap or a new session | the session's timeline (`HostHandle::spawn_with_timeline`, `HostTimeline`) |
| Console | a line of text becomes a command through the verbs the game registers | the game's `ConsoleHandler` |
| Strings | messages the localisation could not find or format | the game's `StringsSource` |
| System profile | the host's per-system timings and the client's frame times | the host's metrics |

`numbers::column_numbers` turns a table column into one number per row, the feed of the map's debug mode (reflection cannot be called from the presentation crates, so the mapping lives here).

`egui` is a tool here, never the game's UI. The crate is an `Overlay` of the client loop in its own failure domain, and each tab is a `Panel` in a failure domain of its own: a panel that panics is closed and the window, the other tabs and the game go on.

**The tools read; they do not write the world.** Everything a developer changes goes through a command on the same queue and under the same validation as the player's. A `SimCapture` copies the logs only the simulation holds, through a read-only look at the running host: the session does not restart and nothing is written. It takes the simulation thread's time while it copies, so it happens when asked (or about once a second with the refresh box ticked), never on every frame. The capture button also checks every cache against its recomputation; the timed refresh does not, because that hashes the whole world from scratch, and keeps showing what the last check found, with its tick. A capture is dropped when the simulation is put back before it or the session restarts.

Explaining a decision replays it: `AiSource::explain` returns at once with a `PendingReplay`, the work runs on its own thread and the panel polls it, so it neither blocks a frame nor waits for the simulation. A request is dropped when the selection or the session changes.

The window never waits for the simulation's thread: the capture and the timeline are asked for with `HostHandle::inspect_later` and taken in a later frame, so a slow tick or a long seek does not stall the client. The timeline tab asks at most once per published state, one request at a time, and reads only the keyframe ticks and the totals. The one thing the window does to the host that is not a command is the timeline's seek: a host operation that drops the commands waiting for a boundary and pauses the simulation, which the tab says before it is asked for.

The crate links neither `parva_ai`, `parva_rules`, `parva_content` nor `parva_l10n`: rules, names and missing strings are handed over by the game as plain data.

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_devtools
```

The window tests draw with the GPU and a system font; without them they skip with a message, and `PARVA_REQUIRE_GPU=1` / `PARVA_REQUIRE_FONTS=1` turn that into a failure.

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_devtools --open`.
