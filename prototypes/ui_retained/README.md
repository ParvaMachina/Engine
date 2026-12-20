# P3: retained UI prototype

Throwaway prototype (M0, ADR-014, ADR-023). It answers two questions:

1. Does an own retained UI layer on **taffy + parley + wgpu** hold the frame budget
   (proxy gate: worst frame WORK time <= 8 ms at 1920x1080 logical on an M4 Pro; the work
   time is defined below: CPU work without the drawable wait, plus measured GPU time)?
2. How much work is that layer, and where are the gaps? That is the data ADR-014 needs to
   decide the widget layer: own / Masonry / a styled egui. **This README reports; it does
   not decide.** Nothing here moves into `crates/` as is.

Standalone workspace (own `[workspace]`, own `Cargo.lock`). It does not depend on
`parva_det`: nothing in it is simulation code. Dependencies: `taffy` 0.17, `parley` 0.14,
`wgpu` 31, `winit` 0.30, `swash` 0.2 (glyph rasterization), `bytemuck`, `pollster`. No asset
files: system fonts only, table data is a pure function of a fixed seed.

## Run

All commands from the repository root.

```sh
# Logic tests (container, no GPU): virtualization, sort, filter, tooltips, text editing.
tools/dev/run.sh cargo test --manifest-path prototypes/ui_retained/Cargo.toml

# Headless paint-path check on lavapipe (container): renders 4 script moments, writes PPMs.
tools/dev/run.sh cargo run --release --manifest-path prototypes/ui_retained/Cargo.toml -- --selftest /tmp

# CPU-side stages only, no window (container, not the gate).
tools/dev/run.sh cargo run --release --manifest-path prototypes/ui_retained/Cargo.toml -- --cpu-bench

# THE GATE: run on the M4 Pro, outside the container. Opens a window, runs ~3000 frames.
cargo run --release --locked --manifest-path prototypes/ui_retained/Cargo.toml -- --bench

# Diagnostic variant of the gate: one frame in flight at a time (see "GPU time method").
cargo run --release --locked --manifest-path prototypes/ui_retained/Cargo.toml -- --bench --gpu-sync

# Interactive window (vsync).
cargo run --release --locked --manifest-path prototypes/ui_retained/Cargo.toml
```

## What is on screen

- A **panel**: title bar, toolbar, table card, status bar (node counts update live).
- A **2,000-row virtual, sortable table** (6 columns). Only the visible rows (plus two spare)
  exist as nodes: 25 to 35 row nodes, about 200 to 270 nodes for the whole screen. Scrolling
  rebinds pooled row nodes; it never creates or removes nodes. Click a header to sort;
  click again to flip. Text columns use Turkish collation (c < ç, g < ğ, ı < i, o < ö,
  s < ş, u < ü).
- **Nested, lockable tooltips**, three levels deep: hover a header cell, then the
  "Sıralama kuralı" row, then "Örnekleri göster". Tooltips touch (2 px overlap), so the
  pointer never crosses a gap. Click inside any tooltip to lock it and its parents; a
  locked chain survives the pointer leaving and can be walked (rows highlight). `Esc`
  closes the deepest level; a click elsewhere dismisses everything. Hovering another
  header replaces a locked chain.
- **Turkish text** everywhere (ç ğ ı İ ö ş ü) from system fonts.
- A **single-line text input** that filters the table. It is parley's `PlainEditor`
  (caret, selection, IME composition) driven by winit `Ime` events; the IME candidate box
  follows the caret.

Keys in the input: characters, Backspace/Delete, arrows, Home/End, Shift to select,
Cmd/Ctrl+A. Mouse wheel scrolls the table.

## Layout of the code

| File | Lines | Role |
| --- | ---: | --- |
| `src/tree.rs` | ~300 | Retained node tree over `TaffyTree<NodeData>`: nodes, style, paint data, dirty-aware mutators |
| `src/layout.rs` | ~110 | Runs taffy with a text-measure callback; pre-order walk with clip; hit test |
| `src/text.rs` | ~330 | parley shaping + layout cache, `PlainEditor` adapter, Turkish case folding / collation key |
| `src/widgets.rs` | ~1350 | The screen: panel, virtual table, tooltip stack, input chrome, pointer/keyboard logic |
| `src/paint.rs` | ~550 | wgpu painter (one instanced-quad pipeline), glyph atlas, tree paint walk, editor paint |
| `src/shaders/ui.wgsl` | 83 | Rounded rect + border SDF and glyph sampling in one shader |
| `src/bench.rs` | ~560 | Scripted interaction + statistics |
| `src/main.rs` | ~650 | winit app, frame loop, `--bench`, `--selftest`, `--cpu-bench` |
| `tests/layout.rs` | ~590 | 18 logic tests (the GPU-free modules are compiled into the test crate) |

Frame pipeline: `script/input -> Ui::update` (table rebind, scroll offset, tooltip
placement, status line) `-> layout::compute` (taffy, dirty subtrees only) `-> paint walk`
(instances, glyph atlas fills) `-> upload -> one draw call -> present`.

## The benchmark

`--bench` runs a fixed script twice (1,500 frames per pass), driven by frame number, not by
input events:

| Frames | Phase | What happens |
| --- | --- | --- |
| 0-399 | kaydırma | 40 px per frame downward (about 570 rows of fresh content) |
| 400-639 | sıralama | a header click every 20 frames (6 columns, flipping), scrolling up |
| 640-999 | tooltip | 3 cycles: open 3 levels, lock the third, walk it, dismiss; open and abandon |
| 1000-1299 | metin girişi | focus, type `İst`, backspace, IME preedit then commit `ağ`, select, edit |
| 1300-1499 | hover süpürme | fast alternating scroll while the pointer sweeps the table |

- **The gate is the frame's work time** (user decision, 2026-12-20, ADR-023 note):
  `work = cpu_work + gpu`, **the worst frame of the whole run (cold and warm pass
  together, minus the first 5 frames)** must be <= 8 ms (user decision, 2026-12-20: raised from 4 ms; the
  definition is unchanged). `cpu_work` is read
  conservatively as the frame **period minus `acquire`** (the drawable wait,
  `get_current_texture`): whatever the stage timers do not cover (event loop, window
  system, instrumentation, the timestamp readback) stays in the work time and is shown as
  an information line (`aşamasız`), it is never subtracted. It is never below the sum of
  the stage timers (script + update + layout + paint + submit + present + ime). `gpu` is
  the measured GPU time of the frame's render pass (below). The period itself and
  `acquire` are information only. CPU and GPU time are *added*, which is conservative
  (they overlap in a real pipeline). If the GPU time cannot be measured, or its scale
  cannot be trusted, the verdict is `INVALID`.
- **Pass 0 is cold** (empty shaping cache, empty glyph atlas), **pass 1 is warm**. Both
  are gated; the first 5 frames (window and swapchain bring-up) are excluded. Both are
  printed in full, with a per-phase breakdown, and the last line names the pass and frame
  of the worst one.
- **The window.** In bench mode the window is undecorated, non-resizable and placed at
  (0, 0), requesting 1920x1080 logical (a title bar left a 1920x1018 content area on a
  1920x1080 screen). Before measuring, the app waits, without rendering or counting
  frames, until the surface has been at least 1920x1080 logical and has kept exactly that
  size for 1 s. The wait is time-based (it polls every 30 ms). If the size is still too
  small after 0.5 s it requests borderless fullscreen once, which on macOS is an animated
  switch to a native fullscreen Space lasting a few hundred milliseconds; the same 1 s
  stability rule makes the measurement start only after the transition has settled. After
  8 s it measures anyway and the verdict will be `INVALID`. On a built-in display whose
  logical resolution is below 1920x1080 (MacBook defaults are 1512x982 and 1728x1117) a
  valid measurement is impossible: use an external monitor or a "scaled" resolution with
  at least 1920x1080 logical points. `INVALID` there is the correct answer, not a bug.
- **The run ends by itself** after 3,000 frames (seconds, not minutes) and the window
  closes; the program prints this at startup. There is no title bar or close button, so
  to leave early press **Esc** (the run is cancelled: `INVALID`, exit code 2, partial
  report). If Esc does nothing (the borderless window may not take key focus), use `Cmd+Q`,
  or `Cmd+Tab` to the terminal and `Ctrl+C`.
- **Verdict.** `PASS` and `FAIL` are only given when the measurement conditions held.
  The run is `INVALID` (exit code 2, with `GEÇERSİZ:` lines naming the reasons) when: the
  logical window size seen while measuring is below 1920x1080 or changed; the scale factor
  changed (the `Ui` is rebuilt, so the warm pass would be partly cold); the run was
  cancelled with Esc; the window was
  resized; any frame was skipped (no surface texture: `Occluded`, `Outdated`, `Lost`,
  `Timeout`); the adapter is a software rasterizer; or the GPU time could not be measured (no
  timestamp queries, or measured frames without a GPU sample). A skipped frame is retried without
  running its script a second time and does not touch the previous frame's period.
- **Per-stage breakdown.** For each pass: mean / p99 / max per stage (script, update,
  layout, paint, acquire, submit, present, ime, query, gpu_bekleme), summaries of work, cpu_work, gpu,
  acquire and period, and the 5 worst frames by work time with every stage, so a blown
  budget shows its cause in one run. `acquire` is the wait for a free drawable; `paint`
  includes shaping, glyph rasterization and atlas uploads; `submit` is buffer upload +
  encode + `queue.submit` (+ the timestamp resolve/copy); `ime` is the IME cursor-area
  call to the window system; `query` is the timestamp readback (measurement overhead,
  excluded from work). A blocking wait hiding inside `submit`, `present` or `paint` is not
  hidden: those stages count as work and have their own columns.
- **GPU time method.** The render pass writes two timestamps (`timestamp_writes` at the
  begin and end of the pass; wgpu feature `TIMESTAMP_QUERY`). They are resolved and
  copied into one of 16 readback buffers inside the frame's own command buffer, mapped
  after submit, and collected a few frames later with a non-blocking poll; the CPU never
  waits for the GPU here. The last frames are collected after the loop with a blocking
  poll. Every in-flight frame has its own query set, resolve buffer and readback buffer
  (a slot is reused only after its result was collected; if none is free the frame has no
  GPU sample and the run is `INVALID`). A zero, equal or backward timestamp pair is not a
  measurement (never counted as 0 ms): that frame has no sample either. This disturbs the
  frame least: no extra pass, no encoder-level queries, no
  blocking readback; its CPU cost is visible in `submit` (encoding) and `query` (poll).
  Metal support: wgpu-hal's Metal backend offers `TIMESTAMP_QUERY` when the device
  supports counter sampling at stage boundaries, which Apple silicon does; the tick is
  assumed to be 1 ns on Apple silicon (hard-coded in wgpu-hal, so the absolute value is
  approximate). The startup output says whether the feature exists; if it does not, or
  if any measured frame has no GPU time, the verdict is `INVALID` and the reason is
  printed. **Tick-scale check:** the first-timestamp differences of the measured frames
  (converted with the reported tick period) are compared with the CPU periods of the same
  frames; a ratio outside 0.80 to 1.25 (printed as `gpu_scale`) makes the run `INVALID`
  ("GPU zaman ölçeği tutarsız"), so a wrong tick period cannot quietly shrink the GPU
  time. The code path was exercised in the container on lavapipe (`--selftest`: 40/40
  frames timed), which only proves the plumbing, not the M4 numbers. A separate
  measurement pass was not needed because nothing here blocks or adds passes.
  *Not covered:* GPU work wgpu schedules outside the render pass (the staging copies
  behind `write_buffer` / `write_texture`: instance data and new glyph tiles, a few
  hundred KB per frame at most), and presentation/compositing.
- **GPU timestamp diagnostics** (second M4 Pro run: `INVALID`, 2527 of 2995 measured frames
  had no GPU time, `gpu_scale` 0.999; the readback-slot-full counter was 0, so it was not
  slot exhaustion). Nothing here changes a verdict; it makes the next run say *why*:
  - Every readback is classified (valid, begin=0, end=0, both=0, error value `u64::MAX`
    = Metal's `MTLCounterErrorValue`, equal, inverted, bad tick) and counted; frames whose
    readback never arrived and `map_async` failures are counted separately. The first few
    invalid pairs are printed raw.
  - **Second resolve.** After a frame's own readback shows its GPU work is finished, the
    same two queries are resolved again in a small separate submit and read back
    ("geç çözümleme"). Hypothesis (not proven): Metal does not track the counter sample
    buffer as a resource, so the resolve encoded in the frame's own command buffer may run
    before the pass has written its end stamp. If the in-frame resolve reads zeros and
    the late one real values, that is the cause; if both are zero, the stamps were never
    written (for example dropped across GPU power-state changes, the other hypothesis).
    **Stale stamps.** Each slot's query set is reused every 16 frames and Metal does not
    clear it (`reset_queries` is a no-op in wgpu-hal), so a pass that wrote no stamps
    reads back the previous frame's pair, which looks valid. Both resolves are therefore
    judged against the pair last accepted from the same slot: the same pair, or a pass
    beginning before that one ended, is class `bayat (yuvanın önceki kullanımı)` and is
    never a GPU time (the other resolve cannot rescue it either, and it is not read as
    "late resolve valid"). Measured passes must also start in submission order; a frame
    whose pass begins before an earlier measured frame's is counted
    (`pass başlangıcı geriye giden kare`) and makes the run `INVALID`. A slot's very
    first use has nothing to compare with; the ordering check covers it.
    A frame's GPU time is the in-frame value when valid, else the late one; both source
    counts and their disagreement on frames where both are valid are printed. The extra
    encode/submit costs CPU time in the `query` stage, which is in the period and so in
    the gate (conservative).
  - Per frame it records how many earlier frames were still unread at submit
    (`uçuşta`), the submit-to-ready latency, and the GPU pass start relative to the CPU
    submit (queue delay, relative to the best in its 128-frame block so the GPU/CPU clock
    offset drops out). The report tabulates valid ratio and GPU time by frames in flight
    and by phase, and, for valid frames, GPU time buckets against queue delay and overlap
    with the previous measured pass.
  - **Is a multi-millisecond GPU time real?** Real pass time does not depend on how many
    frames are queued; time that is queue/overlap shows up as GPU time growing with
    `uçuşta`, a large queue delay, and passes starting before the previous one ended
    (`çakışma`). The 3.4 to 3.5 ms values repeating across unrelated phases in the second
    run look like the second kind, but that is a reading, not a measurement.
  - **`--gpu-sync`.** After each frame the CPU waits until its GPU work is finished, so
    no other frame is in flight while it is timed. The wait is its own stage
    (`gpu_bekleme`) and, like `acquire`, is excluded from CPU work. The gate definition,
    threshold and INVALID rules are unchanged, but the run is a diagnosis, not a gate
    measurement: its verdict is always `DIAG` (exit code 3), never `PASS` or `FAIL`,
    whatever the numbers; the result line says `mode=gpu_sync` (the default is
    `mode=free`) and a `TEŞHİS:` line says so. The gate is decided only by a `mode=free`
    run. Letting a `gpu_sync` run stand in for the gate would be a change to the
    measurement condition (an ADR-023 note) and is the user's decision; the default run
    is unchanged.
- **Unaccounted time** (`aşamasız`: frame period minus `acquire` minus the stage sum) is
  itemised per pass: `query`, then what happens between the end of one frame's last stage
  and the next frame's start: `kuyruk` (bookkeeping and drops inside the
  `RedrawRequested` handler after the last stage), `diğer olaylar` (other window events),
  `about_to_wait`, `döngü/OS` (handler return to the next handler, minus the two above:
  winit, autorelease-pool drain, run-loop wake-up) and `giriş` (handler start to the
  frame's `t0`). `kalan` is what is still unexplained (should be about 0). The 3 frames
  with the most unaccounted time are listed with all parts. The `acquire` stage brackets
  exactly `Surface::get_current_texture` (checked in wgpu-hal 31 Metal: the call is
  `nextDrawable()` plus an occlusion check); `queue.present` is its own stage. These
  gap parts are counted as CPU work, as before; if the data show that they are waits
  outside the program's control, moving them out of the work time would change the
  gate's definition and is the user's decision.
- Present mode is `AutoNoVsync`.
- **Period** is the time from one frame's start to the next frame's start (includes the
  `acquire` wait). The first user run on the M4 Pro showed that it is dominated by
  `acquire` (max 16.3 ms, about one 60 Hz refresh), which says nothing about the UI's own
  work, hence the work-time gate.
- The last line is `BENCH_RESULT worst_work_ms=<x> worst_pass=<0|1> worst_frame=<n>
  cpu_work_ms=<c> gpu_ms=<g> gpu_scale=<r> period_max_ms=<p> acquire_max_ms=<a>
  logical=WxH skipped=N rescale=N resized=N gpu_missing=N gate_ms=8 mode=free|gpu_sync
  PASS|FAIL|INVALID|DIAG`.
  `cpu_work_ms` and `gpu_ms` are the components of the worst-work frame (over both
  passes); the exit code is 0 / 1 / 2 (`DIAG`, only with `--gpu-sync`: 3).

### Numbers measured so far

**First run on the M4 Pro** (user, before the work-time gate existed; 1920x1080 logical,
scale 1, window conditions held): the old period metric gave `FAIL`, worst 16.648 ms.
Per-stage worst values, cold pass: script 0.281, update 0.210, layout 0.466, paint 1.050,
**acquire 16.254**, submit 0.418, present 0.047 ms; mean of everything except `acquire`
about 0.3 ms. The overrun was the drawable wait. GPU time was not measured in that run;
that is what the work-time gate adds. **A new `--bench` run is pending.**

**Container, CPU side only** (aarch64 Linux VM on the developer's Mac, lavapipe, no
window, no present; `--cpu-bench`, 3840x2160 px, not the gate):

| Pass | mean | p99 | worst | worst frame |
| --- | ---: | ---: | ---: | --- |
| 0 cold | 0.135 ms | 0.418 ms | 1.226 ms | #560, sort phase (layout 0.94 ms) |
| 1 warm | 0.128 ms | 0.295 ms | 0.501 ms | #420, sort phase |

## Effort, honestly

What it took to get to this prototype, and what it would still take. This is the input to
ADR-014, so the unflattering parts are here too.

**Size.** About 3,600 lines of Rust and WGSL (rustfmt-expanded) plus 590 lines of tests to reach a screen with
one table, one input and three tooltip levels. 208 crates in the normal dependency tree
(wgpu, winit and parley account for nearly all of them). Every version was the newest on
crates.io on 2026-12-20 (taffy 0.17, parley 0.14, wgpu 31); several APIs differed from what
docs and examples of older versions show, so each integration meant reading the crate
sources.

**Built by hand because no layer provides it:**

- Node tree, dirty tracking, hit testing (a full-tree walk per pointer event, fine at ~270
  nodes, not at 20,000), hover state, focus, z-order, clipping.
- Scrolling: taffy has no scroll container. Scroll is an `inset.top` offset on an absolute
  list node, with a hand-built scrollbar thumb. Positions are rounded to whole pixels.
- Virtualization: a recycled row-node pool, rebinding, sizing the pool from the measured
  viewport (this needs a second layout pass on the first frame and on resize).
- A glyph pipeline: parley shapes and positions, it does not rasterize. A swash-based
  rasterizer, a shelf-packed R8 atlas, upload, and the glyph quads are ours.
- Rounded-rect and border drawing (an SDF in the shader), premultiplied blending, clipping
  by a per-instance clip rectangle.
- The tooltip state machine (open, nest, lock, close, replace) and its placement.
- All keyboard and IME plumbing between winit and parley's editor.

**Gaps and sharp edges met on the way:**

1. **taffy and absolute positioning follow CSS.** The default `Position::Static` is not a
   containing block, so a `right: 3px` thumb resolved against the window width and
   landed 32 px outside its 1,248 px wide parent until the parents were made `Relative`.
   Silent, no warning.
2. **taffy measures leaves through a callback** (`LayoutInput` in, `LayoutOutput` out). Text
   cost is whatever the callback costs; caching shaped layouts by (text, size, wrap) is our
   job, and so is keeping measurement and painting on the same cached layout.
3. **A tooltip's position depends on the previous layout** (anchors are read from layout
   results), so a newly opened tooltip appears one `update` after the pointer event.
4. **Text rendering is minimal.** Integer-pixel glyph positions, no subpixel positioning,
   no hinting, no color/bitmap glyphs (emoji render as nothing), no faux bold/italic, no
   text decorations except the IME underline we draw ourselves. When the atlas fills up
   (2048x2048) it is flushed mid-frame, which can corrupt the glyphs already queued in that
   frame; a counter reports resets (0 so far).
5. **The text input is basic.** Single line only; no clipboard (it needs another crate),
   no mouse-drag selection, no word-wise navigation shortcuts, no undo. It follows the
   caret by scrolling horizontally, but the IME candidate area ignores that scroll offset.
6. **Fonts are whatever fontique finds.** The container only has DejaVu, so Turkish text
   was verified against DejaVu. Fallback behavior on macOS (SF, Helvetica Neue) and the
   look of Turkish glyphs there are not verified.
7. **HiDPI is a rebuild.** The UI is built in physical pixels at a fixed scale; a scale
   factor change rebuilds the `Ui` and loses its state.
8. **No retained paint cache.** Layout is incremental (taffy), but the instance list is
   rebuilt from the whole tree every frame. Cheap here (about 1,000 to 1,600 instances), but
   it is not a retained renderer.
9. **IME was exercised only through its API,** not with a real input method: unit tests drive
   `PlainEditor` preedit/commit, and the benchmark script simulates a composition. The
   real behavior on macOS (candidate window, marked text, dead keys) is on the manual
   checklist.
10. **Accessibility is absent** (out of scope for this prototype). The retained tree would be
    the natural source for an accessibility tree, but roles, names, focus order and the
    platform bridge are all still to build.
11. **Out of scope and absent:** data-driven UI definitions, theming (one fixed palette),
    images, shadows, gradients, animation, localization of UI strings.

**Not evaluated here:** Masonry and a styled egui. This prototype has no data on them; the
comparison for ADR-014 needs that evidence from somewhere else.

## Manual checklist (on the M4 Pro)

- [ ] (diagnosis) Send the whole `--bench` output, and if you can, the output of
      `--bench --gpu-sync` as well (its last line is `DIAG`, never a result); both contain the "GPU zaman damgası teşhisi" block.
- [ ] `--bench` (default, `mode=free`) ends with `PASS` (`worst_work_ms` <= 8 over both passes: period minus
      `acquire` plus GPU time), `gpu_scale` between 0.80 and 1.25, `logical=1920x1080`, `skipped=0 rescale=0 resized=0 gpu_missing=0`, and
      exit code 0. `INVALID` is not a result: fix the
      cause named in the `GEÇERSİZ:` lines and run again.
- [ ] Turkish characters (ç ğ ı İ ö ş ü) render correctly in the title, the table and
      the tooltips.
- [ ] In the interactive window, IME input works in the filter field (for example the
      Turkish Q keyboard with dead keys, or a Japanese/Chinese input method): preedit is
      underlined, commit inserts text, the candidate window sits at the caret.
- [ ] A third-level tooltip locks on click and can be walked with the pointer.
