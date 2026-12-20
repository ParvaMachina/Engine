# P2: map rendering prototype

Throwaway prototype (M0, ADR-012, ADR-013, ADR-023). It answers one question: does
**ID raster + palette texture + baked vector borders** hold the frame budget on an
8192x4096, ~5000-province map? Nothing here moves into `crates/` as is.

It is a standalone workspace (own `[workspace]`, own `Cargo.lock`) that depends on
`parva_det` by path and on `wgpu` 30 and `winit` 0.30. No asset files: the map is a pure
function of a seed.

## What it does

- **Map generation** (`src/mapgen.rs`): jittered grid of 100 x 50 province seeds, sampling
  position warped by integer value noise, nearest seed wins; the raster wraps horizontally.
  140 countries own provinces. Randomness is `parva_det::rng::rng_u64`.
- **Fill** (`src/shaders/map.wgsl`): `R16Uint` province-id texture (8192x4096, nearest, no
  mipmaps) plus a 256x256 `Rgba8Unorm` palette texture. A map mode is nothing but a palette
  rewrite (`political`, `development`): one `write_texture` of the dirty rows (20 rows for
  5000 provinces), the ID raster is never touched.
- **Borders** (`src/borders.rs`, `src/shaders/border.wgsl`): every id change between
  neighbouring pixels is a unit edge on the pixel-corner lattice; unit edges are chained
  into one polyline per province-pair run, breaking at junctions of three or more
  provinces. About 1.14 M unit edges become ~19.8 k polylines; Douglas-Peucker gives two
  levels of detail (0.6 px and 1.8 px error, ~467 k and ~68 k segments). Polyline indices
  are identical across levels. Each polyline has a style word in a storage buffer (province
  border or country border); a segment is expanded to an anti-aliased screen-space quad in
  the vertex shader.
- **Ownership change** (`Scene::change_owners` in `src/main.rs`): 50 provinces switch to a
  neighbour's owner; the delta is the dirty palette rows (one `write_texture`) plus **one**
  `write_buffer` over the span of polylines whose country-border status flipped (the span is
  rewritten from a CPU shadow copy). No geometry is rebuilt. It is one call because a
  `queue.write_buffer` allocates and maps a staging buffer per call (`wgpu-core` 30,
  `Queue::write_buffer` -> `StagingBuffer::new`): the old upload made ~290 such 4-byte calls
  per burst (counted by `--offscreen`, see `event cost` lines).
- **Camera** (`src/camera.rs`): pan, zoom about the cursor, horizontal wrap (the border pass
  is drawn once per visible wrap copy through a dynamic-offset uniform slot; the fill pass
  wraps in the shader). All passes sample in map space.
- **Picking**: CPU only, from the same raster (`IdRaster::pick`), no GPU readback.

## Running

Build, tests and the headless run happen in the dev container (no `cargo` on the host):

```sh
tools/dev/run.sh fetch --manifest-path prototypes/map_render/Cargo.toml   # once, network on
tools/dev/run.sh cargo test --manifest-path prototypes/map_render/Cargo.toml
tools/dev/run.sh cargo run --release --manifest-path prototypes/map_render/Cargo.toml -- --offscreen
```

`--offscreen` renders 1920x1080 frames into a texture (lavapipe in the container), counts
fill and border pixels (a fill-only frame against a fill-plus-border frame), checks that a
mode switch and an ownership change change pixels, and exits 0 only if every check holds.
`--out FILE.png` saves the detail view (container path under `prototypes/`, e.g.
`--out prototypes/map_render/out.png`; delete it afterwards).

### The benchmark (needs a window, run it on the target machine)

```sh
cargo run --release --manifest-path prototypes/map_render/Cargo.toml -- --bench
```

Run from the repository root with the toolchain from `rust-toolchain.toml`, in the
foreground and with the window visible (an occluded window skips frames and the run is
reported as untrustworthy). The benchmark window is borderless (no title bar eating into the
surface), not resizable, placed at the screen origin and requested at 1920x1080 logical
pixels; on a Retina display the surface is 2x that. **The window must really get that
size**: a built-in MacBook screen is shorter than 1080 logical pixels in its default scaled
mode (14-inch: 1512x982), so a window of that size cannot exist there. Measuring starts after
the 120 warm-up frames once the window size has been stable for one second. If the surface
is still not 1920x1080 logical but the monitor is exactly that size, the run switches once to
borderless fullscreen and waits again. Otherwise use an external display, a "More Space"
scaled resolution of at least 1080 logical pixels of height, or accept an INVALID run. The
`BENCH viewport` line prints the real size; the verdict is INVALID (exit code 1) when the
window is not 1920x1080 logical (rounding tolerance 1.5 px), when it was resized during the
measurement, or when any measured frame was skipped. `--any-size` accepts a different size
(the viewport line still says so; the run is INVALID, it does not answer the acceptance criterion).

The script runs 24 s after a 120-frame warm-up: a camera tour (zoom 0.3x to 4x, pan across
the wrap seam), 50 ownership changes at every full second and a map-mode switch every
two seconds. Present mode is `AutoNoVsync` (`--vsync` shows the display interval instead; INVALID).

#### What is measured: the work time of a frame

Pass criterion (ADR-023 proxy threshold, measurement definition set by the user): the
**work time** of every frame, worst frame <= 8 ms (8 ms since the 2026-12-20 decision, it was 4 ms; `--budget-ms` overrides it for
experiments and makes the run INVALID):

```text
work time of a frame = CPU work + GPU time
CPU work  = frame period minus the swap-chain wait (`acquire` = get_current_texture), nothing else:
            event application (palette and style uploads), uniforms, encoding, submit, present,
            poll, and also the time between frame codes (event loop, OS)
GPU time  = execution time of the frame's render pass, from timestamp queries
```

The frame **period** (interval between frame starts) contains the `acquire` wait, which is
the display and compositor pacing the swap chain and not work of this renderer (a 60 Hz
period shows up as ~16 ms there); it is printed as information only. If the GPU time cannot
be measured (the adapter has no `TIMESTAMP_QUERY`, or a frame came back without a valid timing)
the verdict is INVALID, never PASS. A timestamp pair that is zero, reversed or empty is *not
measured* (it is never read as 0 ms): that frame has no GPU time and is counted in `BENCH gpu
stamps`. The tolerance is zero frames: a frame without GPU time could be the worst one, so
even a single one makes the run INVALID (the offscreen run and a real GPU produce a valid
pair for every frame; a missing one means the timestamp path does not work on that device). A mode switch happens in a single frame (one palette
`write_texture`); mode-switch and ownership-change frames are reported with the same
definition in their own lines.

**How the GPU time is measured without disturbing the frame.** One timestamp pair is written
at the start and the end of the frame's *single* render pass (`timestamp_writes` of the
pass descriptor). The pass is drawn exactly as without timing (the offscreen check renders
the same frame with and without timing and compares the pixels). The only extra work is a
16-byte `resolve_query_set`, a buffer copy and an asynchronous `map_async` per frame, plus a
small second submit that resolves the stamps of the frames whose GPU work is done (below);
results come back with a delay (16 slots, collected by the per-frame `device.poll`, nothing
waits for the GPU) and are matched to their frame by an index.

**Why the stamps are resolved late (found on the M4 Pro).** Resolved inside the frame's own
command buffer, the end stamp came back `end zero` (first 16 uses of a slot) and then
`reversed` (the previous use's value). On Metal `resolve_query_set` is a blit encoder
(`resolveCounters`, `wgpu-hal` 30 `command.rs`) recorded after the render encoder; nothing
orders it after the pass's fragment stage, because the counter sample buffer is not a tracked
resource and `wgpu-hal` records no dependency for it. `ui_retained` measured the effect on
the same machine: resolved in the frame's command buffer 2397 of 2995 frames were `reversed`;
resolved in a separate submit after the frame had finished, 2995 of 2995 were valid. So the
authoritative resolve is now a separate submit once the frame's own readback shows its GPU
work is done (`--gpu-resolve late`, the default). The in-frame resolve still runs for the same
frames as a diagnostic and is tallied apart (`BENCH gpu in-frame`), so the A/B is in every run;
`--gpu-resolve in-frame` makes it the result again (the original behaviour). A pair is
accepted only if it is a well-formed pair that does not repeat, and does not start before, the
previous pair of the same slot (`stale` otherwise: a pass that wrote nothing reads back the slot's
previous use). The late resolve is a small extra submit per frame; its CPU time is inside the
`poll` phase and therefore in the CPU work.

**Overlapping passes.** On a tile-based GPU the vertex stage of a pass can start while the
fragment stage of the previous frame still runs, so the interval between the pass's start and
end stamps can contain the previous frame's work and queueing, not only its own. `BENCH gpu in
flight` shows the GPU time by the number of frames still in flight when a frame was recorded,
`BENCH gpu overlap` counts the passes that started before the previous pass ended, and the
`worst` lines print `in flight N` and `start vs previous end X ms` (negative = overlap). The
criterion is not changed by this: the GPU time is the measured stamp interval. Every slot
owns its own four queries and its own resolve and readback buffers, so frames in flight never
share a query index and a slot is reused only after its result has been read. All of that
CPU work is inside the CPU work of the frame, so it cannot be hidden. The alternative of
splitting the frame in two passes (`--gpu-split`) does change the frame on a tile-based
GPU (the colour target is stored and loaded between the passes), so it is a diagnostic only.

**The `acquire` wait is reported, not hidden.** Besides the `BENCH period (info)` and
`BENCH   acquire` lines, `BENCH   outside` is the part of the period outside the frame code
(event loop, OS; information only, it is already included in the CPU work), `BENCH cpu phases` shows `update` (the scripted events: ownership change, palette rewrite),
`encode`, `submit`, `present` and `poll` separately, `BENCH event cost` splits the `update`
phase of event frames into simulation, style upload (with its `write_buffer` call count),
palette fill and palette upload, and
`BENCH unattributed` is the frame-code time no phase accounts for (it should be near 0), and
`BENCH wait leak` counts the frames whose `submit + present + poll` took longer than 1 ms and
says which part (acquire, own work, outside the frame code) was the largest in every frame
whose period exceeded the budget. A wait that moves from `acquire` into `submit` or `present`
stays in the CPU work and shows up in the work time; a wait outside the frame code shows up in
`outside` and, because the CPU work is the period minus `acquire`, in the work time too.

`BENCH outside detail` / `BENCH outside frame` explain the time outside the frame code for
the frames that had more than 1 ms of it: how many callbacks winit made in that window, the
window events by kind (`RedrawRequested`, `Focused`, `Occluded`, `Moved`, ...), device events,
`about_to_wait` and `new_events` calls, the longest stretch spent inside winit/AppKit/the OS
between two callbacks and the time spent in the app's own non-frame callbacks. A long stretch
with no extra event means the time passed inside winit/AppKit/the OS scheduler (it cannot be
split further without OS tools); extra events (focus, occlusion, move) name the cause.
It is information only: `outside` stays in the CPU work.

Output lines (prefix `BENCH`): `viewport` (window size), `work time` (the criterion),
`cpu work`, `gpu work`, `gpu stamps` (and the `gpu diag` lines: how the timestamp pairs came
back, per class, with raw ticks), `gpu pattern` (which frames got a GPU time), `period (info)`,
`acquire`, `outside`, `cpu phases` (mean and max), `unattributed`, `event cost`, `wait leak`, one line per frame kind (plain, owner-change, mode-switch, owner+mode) and per
border level of detail (work time, period max, mean segments drawn), the five frames with
the largest work time (with the CPU phases, GPU time and period), `variant`, notes and the
`verdict`. When frames have no GPU time the verdict line says INVALID and quotes the worst
frame work time as "AT LEAST" the worst of (CPU work + GPU time where known, CPU work alone
where not), never the worst of the timed frames only; `BENCH cpu bound` says when CPU work
alone already exceeds the budget. The exit code is 0 for PASS, 1 for FAIL or INVALID, 2 for a run error or a
cancelled run. Esc (or closing the window) cancels the run: it prints `BENCH verdict INVALID`
and exits with 2; the start of the run says so. Skipped warm-up frames (the window is still
appearing) are only reported, not counted against the run.

If it fails, ADR-013's fallback is a JFA distance-field border.

#### Timestamp probe: `--gpu-probe`

```sh
cargo run --release --manifest-path prototypes/map_render/Cargo.toml -- --gpu-probe
```

No window, no drawable: it prints `PROBE` lines for the adapter's timestamp features and
period, a minimal clear pass (serial and pipelined) and the real map frame (serial and
pipelined). Every variant is reported twice for the same frames: the late resolve (the result)
and the in-frame resolve (the A/B), each with a class count (`ok`, `both zero`, `start zero`,
`end zero`, `error value` = `u64::MAX`, `reversed`, `empty`, `stale`, `not read`) and the raw
ticks of the first pairs. It also compares the CPU-observed time of a serial frame with the GPU timestamp
time as a sanity check of the timestamp period. It runs in the container too (lavapipe returns
valid pairs for every variant there); its purpose is the machine that returns zeros.

Other options: `--seed N` (a different map; deliberately not a gate condition), `--duration SECONDS`
(INVALID unless it is the default 24 s: a shortened run has fewer ownership changes and a
compressed tour), `--any-size` (INVALID), `--vsync` (INVALID), `--budget-ms MS` (INVALID).

Diagnostic flags (they change what is measured or how it is read; **every** run that uses one is
reported INVALID with `BENCH not deciding` naming the flag, so only the plain default run can
end PASS or FAIL):

- `--gpu-split` times the fill and the border draw in two render passes (`BENCH gpu passes`).
- `--gpu-sync` waits for the GPU after every frame (tests whether frames in flight break the
  timestamps; the wait lands in `poll` and in the CPU work, so the run is INVALID).
- `--gpu-resolve late|in-frame` chooses where the timestamps are resolved (see above;
  `in-frame` is the original way, which returned zero / stale end stamps on Metal; the run is
  INVALID).
- `--gpu-timing-layout shared|per-slot` chooses between one timestamp query set for all
  readback slots (default) and one set per slot (INVALID, diagnostic).
- `--no-borders` draws only the fill; `--no-cull` draws every border segment of the level of
  detail (the behaviour before tile culling; INVALID, `BENCH variant` says so).

## Interactive controls

| Input | Action |
| --- | --- |
| Left mouse drag | pan |
| Mouse wheel / `+` `-` | zoom (about the cursor / the centre) |
| Arrow keys | pan |
| `1` / `2` | political / development map mode |
| `O` | 50 ownership changes |
| Mouse hover | picks the province under the cursor, shown in the title bar and highlighted |
| `Esc` | quit |

## Known limits

- Translucent province borders show faint beads where short segments overlap at joints; a
  production line pass would draw a polyline as one strip or use a max-blend.
- The GPU time covers the render pass; presentation and the compositor are not part of it.
- Border segments are grouped by 256-pixel map tile and each frame draws only the tile
  ranges the view can see (pixel-identical to drawing everything, checked by `--offscreen`),
  but there is no level-of-detail selection per tile and the vertex shader still discards
  segments outside the view inside a visible tile.
- No labels, no real geography, no 3D terrain, single ID tile (8192 wide).
- A root `clippy.toml` bans floats in simulation code; clippy picks it up for this
  directory too, so lint the prototype with `CLIPPY_CONF_DIR` pointing at an empty directory.
