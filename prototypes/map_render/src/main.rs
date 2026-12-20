//! P2 prototype: map rendering with an ID raster, a palette texture and baked
//! vector borders (ADR-012, ADR-013). Throwaway code: nothing here moves into
//! `crates/` as is.
//!
//! ```text
//! map_render_proto                    interactive window
//! map_render_proto --bench            scripted tour, prints frame statistics
//! map_render_proto --offscreen        headless frame, counts fill and border pixels
//! map_render_proto --gpu-probe        headless timestamp-query probe (no window), prints PROBE lines
//! ```
//!
//! Options: `--seed N`, `--duration SECONDS` and `--budget-ms MS` (bench),
//! `--vsync` (bench with vsync on, frame times then show the display interval),
//! `--any-size` (bench: accept a window that is not 1920x1080 logical),
//! `--gpu-split` (bench diagnostic: time fill and borders in two render passes; run is INVALID),
//! `--no-borders` / `--no-cull` (bench diagnostics: fill only / draw every border segment),
//! `--gpu-sync` (bench diagnostic: wait for the GPU after every frame; run is INVALID),
//! `--gpu-timing-layout shared|per-slot` (how timestamp queries are laid out; does not change the frame),
//! `--gpu-resolve late|in-frame` (where the timestamps are resolved: late = separate submit, the default),
//! `--out FILE.png` (offscreen: save the detail view).

mod bench;
mod borders;
mod camera;
mod gputiming;
mod mapgen;
mod renderer;

use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{
    DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

use bench::{Events, Sample, Tag};
use borders::{Adjacency, BorderSet};
use camera::Camera;
use mapgen::{MapMode, MapParams, MapState, Palette};
use renderer::{FrameParams, FrameStats, Renderer};

/// Map-pixel error of the two border levels of detail.
const LOD_EPSILONS: [f64; 2] = [0.6, 1.8];
/// Logical zoom below which the coarser border level is drawn.
const LOD_SWITCH_SCALE: f64 = 1.0;
const DEFAULT_SEED: u64 = 0x5eed_0f9a;

struct Options {
    bench: bool,
    offscreen: bool,
    vsync: bool,
    any_size: bool,
    gpu_split: bool,
    gpu_sync: bool,
    gpu_probe: bool,
    timing_layout: gputiming::TimingLayout,
    gpu_resolve: gputiming::ResolveMode,
    no_borders: bool,
    no_cull: bool,
    seed: u64,
    duration: f64,
    budget_ms: f64,
    out: Option<String>,
}

fn parse_options() -> Result<Options, String> {
    let mut o = Options {
        bench: false,
        offscreen: false,
        vsync: false,
        any_size: false,
        gpu_split: false,
        gpu_sync: false,
        gpu_probe: false,
        timing_layout: gputiming::TimingLayout::Shared,
        gpu_resolve: gputiming::ResolveMode::Late,
        no_borders: false,
        no_cull: false,
        seed: DEFAULT_SEED,
        duration: bench::DEFAULT_DURATION_S,
        budget_ms: bench::DEFAULT_BUDGET_MS,
        out: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--bench" => o.bench = true,
            "--offscreen" => o.offscreen = true,
            "--vsync" => o.vsync = true,
            "--any-size" => o.any_size = true,
            "--gpu-split" => o.gpu_split = true,
            "--gpu-sync" => o.gpu_sync = true,
            "--gpu-probe" => o.gpu_probe = true,
            "--gpu-resolve" => {
                let name = value("--gpu-resolve")?;
                o.gpu_resolve = gputiming::ResolveMode::parse(&name).ok_or(format!(
                    "--gpu-resolve: unknown mode {name} (late | in-frame)"
                ))?;
            }
            "--gpu-timing-layout" => {
                o.timing_layout = match value("--gpu-timing-layout")?.as_str() {
                    "shared" => gputiming::TimingLayout::Shared,
                    "per-slot" => gputiming::TimingLayout::PerSlot,
                    other => return Err(format!("--gpu-timing-layout: unknown layout {other}")),
                }
            }
            "--no-borders" => o.no_borders = true,
            "--no-cull" => o.no_cull = true,
            "--seed" => {
                o.seed = value("--seed")?
                    .parse()
                    .map_err(|e| format!("--seed: {e}"))?
            }
            "--duration" => {
                o.duration = value("--duration")?
                    .parse()
                    .map_err(|e| format!("--duration: {e}"))?
            }
            "--budget-ms" => {
                o.budget_ms = value("--budget-ms")?
                    .parse()
                    .map_err(|e| format!("--budget-ms: {e}"))?
            }
            "--out" => o.out = Some(value("--out")?),
            "--help" | "-h" => {
                return Err(
                    "usage: map_render_proto [--bench | --offscreen] [--seed N] [--duration S] \
                     [--budget-ms MS] [--vsync] [--any-size] [--gpu-split] [--gpu-sync] \
                     [--gpu-timing-layout shared|per-slot] [--gpu-resolve late|in-frame] [--no-borders] [--no-cull] [--out FILE.png] \
                     | --gpu-probe"
                        .into(),
                );
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if [o.bench, o.offscreen, o.gpu_probe]
        .iter()
        .filter(|m| **m)
        .count()
        > 1
    {
        return Err("--bench, --offscreen and --gpu-probe are mutually exclusive".into());
    }
    if o.duration <= 0.0 {
        return Err("--duration must be positive".into());
    }
    Ok(o)
}

/// CPU state of the map: generated data, baked borders and the palette.
struct Scene {
    map: MapState,
    lods: Vec<BorderSet>,
    adjacency: Adjacency,
    styles: Vec<u32>,
    palette: Palette,
    mode: MapMode,
    tick: u64,
}

struct OwnerChange {
    provinces: usize,
    style_writes: usize,
    palette_rows: u32,
    cost: bench::EventCost,
}

/// How the changed border styles reach the GPU.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StyleUpload {
    /// One `write_buffer` over the changed span (what the frame loop uses).
    Span,
    /// One 4-byte `write_buffer` per run of adjacent polylines (the old way, for `--offscreen` A/B).
    PerRun,
}

struct ModeSwitch {
    rows: u32,
    cost: bench::EventCost,
}

impl Scene {
    fn bake(seed: u64) -> Self {
        let t = Instant::now();
        let params = MapParams::full(seed);
        let map = MapState::generate(&params);
        println!(
            "bake: raster {}x{} generated in {:.0} ms, {} of {} provinces present, id checksum {:016x}",
            map.raster.width,
            map.raster.height,
            ms(t),
            map.present_province_count(),
            map.province_count,
            ids_checksum(&map.raster.ids),
        );

        let t = Instant::now();
        let raw = BorderSet::extract(&map.raster.ids, map.raster.width, map.raster.height);
        println!(
            "bake: borders extracted in {:.0} ms: {} unit edges -> {} polylines, {} raw segments",
            ms(t),
            raw.unit_edges,
            raw.polylines.len(),
            raw.segment_count(),
        );

        let t = Instant::now();
        let lods: Vec<BorderSet> = LOD_EPSILONS.iter().map(|&e| raw.simplified(e)).collect();
        for (i, lod) in lods.iter().enumerate() {
            println!(
                "bake: lod {i} (epsilon {} px): {} segments",
                LOD_EPSILONS[i],
                lod.segment_count()
            );
        }
        println!("bake: simplification took {:.0} ms", ms(t));

        let adjacency = raw.adjacency(map.province_count);
        let styles = raw.styles(&map.owner);
        let mut palette = Palette::new();
        let mode = MapMode::Political;
        map.fill_palette(mode, &mut palette);
        Self {
            map,
            lods,
            adjacency,
            styles,
            palette,
            mode,
            tick: 0,
        }
    }

    fn lod_for(&self, logical_scale: f64) -> usize {
        usize::from(logical_scale < LOD_SWITCH_SCALE)
    }

    /// Switch the map mode: rewrite the palette and upload the dirty rows, in one write.
    fn set_mode(&mut self, renderer: &Renderer, queue: &wgpu::Queue, mode: MapMode) -> ModeSwitch {
        let t = Instant::now();
        self.mode = mode;
        self.map.fill_palette(mode, &mut self.palette);
        let fill_ms = ms(t);
        let t = Instant::now();
        let rows = renderer.sync_palette(queue, &mut self.palette);
        ModeSwitch {
            rows,
            cost: bench::EventCost {
                fill_ms,
                palette_ms: ms(t),
                ..bench::EventCost::default()
            },
        }
    }

    /// Hand `count` provinces to a neighbouring country and push the delta to the GPU.
    fn change_owners(
        &mut self,
        renderer: &Renderer,
        queue: &wgpu::Queue,
        count: usize,
        upload: StyleUpload,
    ) -> OwnerChange {
        let t = Instant::now();
        let (lod0, adjacency) = (&self.lods[0], &self.adjacency);
        let changed = self.map.change_owners(count, self.tick, |p, r| {
            lod0.random_neighbor(adjacency, p, r)
        });
        self.tick += 1;

        let mut touched: Vec<u32> = Vec::new();
        for &p in &changed {
            touched.extend_from_slice(self.adjacency.polylines_of(p));
            if self.mode == MapMode::Political {
                let color = self.map.province_color(MapMode::Political, p);
                self.palette.set(p, color);
            }
        }
        touched.sort_unstable();
        touched.dedup();
        touched.retain(|&poly| {
            let style = self.lods[0].style_of(poly as usize, &self.map.owner);
            let changed = self.styles[poly as usize] != style;
            self.styles[poly as usize] = style;
            changed
        });
        let sim_ms = ms(t);
        let t = Instant::now();
        let style_writes = match upload {
            StyleUpload::Span => renderer.write_styles(queue, &self.styles, &touched),
            StyleUpload::PerRun => renderer.write_styles_per_run(queue, &self.styles, &touched),
        };
        let style_ms = ms(t);
        let t = Instant::now();
        let palette_rows = renderer.sync_palette(queue, &mut self.palette);
        OwnerChange {
            provinces: changed.len(),
            style_writes,
            palette_rows,
            cost: bench::EventCost {
                sim_ms,
                style_ms,
                style_writes,
                fill_ms: 0.0,
                palette_ms: ms(t),
            },
        }
    }
}

/// Determinism fingerprint of a raster: XXH64 over the little-endian id bytes.
fn ids_checksum(ids: &[u16]) -> u64 {
    let mut hasher = parva_det::StableHasher::new();
    for chunk in ids.chunks(4096) {
        let bytes: Vec<u8> = chunk.iter().flat_map(|id| id.to_le_bytes()).collect();
        hasher.write(&bytes);
    }
    hasher.finish()
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn request_gpu(
    instance: &wgpu::Instance,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: surface,
        ..Default::default()
    }))
    .or_else(|_| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: true,
            compatible_surface: surface,
            ..Default::default()
        }))
    })
    .map_err(|e| format!("no GPU adapter: {e}"))?;
    let info = adapter.get_info();
    println!(
        "gpu: {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );
    // Pass timestamps are optional: only requested when the adapter offers them.
    let features = adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("map_render device"),
        required_features: features,
        ..Default::default()
    }))
    .map_err(|e| format!("request_device: {e}"))?;
    Ok((adapter, device, queue))
}

fn new_instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    })
}

// ---------------------------------------------------------------------------
// Offscreen mode
// ---------------------------------------------------------------------------

const OFFSCREEN_SIZE: (u32, u32) = (1920, 1080);

struct Offscreen {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback: wgpu::Buffer,
    padded_row: u32,
}

impl Offscreen {
    fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let (w, h) = OFFSCREEN_SIZE;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen target"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let padded_row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("offscreen readback"),
            size: u64::from(padded_row) * u64::from(h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            device,
            queue,
            texture,
            view,
            readback,
            padded_row,
        }
    }

    /// Render one frame and return tightly packed RGBA8 pixels.
    fn render(
        &self,
        renderer: &Renderer,
        params: &FrameParams,
        lod: usize,
    ) -> Result<Vec<u8>, String> {
        self.render_with_stats(renderer, params, lod)
            .map(|(pixels, _)| pixels)
    }

    fn render_with_stats(
        &self,
        renderer: &Renderer,
        params: &FrameParams,
        lod: usize,
    ) -> Result<(Vec<u8>, FrameStats), String> {
        let (w, h) = OFFSCREEN_SIZE;
        let (frame, stats) = renderer.render(&self.device, &self.queue, &self.view, params, lod);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("readback"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.padded_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        renderer.submit(&self.queue, vec![frame, encoder.finish()]);

        let (tx, rx) = std::sync::mpsc::channel();
        self.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| {
                let _ = tx.send(r);
            });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| format!("poll: {e}"))?;
        rx.recv()
            .map_err(|e| format!("map callback lost: {e}"))?
            .map_err(|e| format!("map_async: {e}"))?;
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        {
            let data = self
                .readback
                .slice(..)
                .get_mapped_range()
                .map_err(|e| format!("get_mapped_range: {e}"))?;
            for row in 0..h as usize {
                let at = row * self.padded_row as usize;
                pixels.extend_from_slice(&data[at..at + (w * 4) as usize]);
            }
        }
        self.readback.unmap();
        Ok((pixels, stats))
    }
}

fn t_is_none(list: &[(usize, gputiming::GpuTimes)]) -> bool {
    list.iter().any(|(tag, t)| *tag == 7 && t.split.is_some())
}

fn is_background(px: &[u8]) -> bool {
    let expect = renderer::BACKGROUND.map(|c| (c * 255.0).round() as i32);
    (0..3).all(|i| (i32::from(px[i]) - expect[i]).abs() <= 1)
}

fn count_diff(a: &[u8], b: &[u8]) -> usize {
    let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
    a.iter().zip(b).filter(|(p, q)| p != q).count()
}

fn view_camera(map: &MapState, logical_scale: Option<f64>, center: (f64, f64)) -> Camera {
    let h = f64::from(OFFSCREEN_SIZE.1);
    let mut cam = Camera::new(f64::from(map.raster.width), f64::from(map.raster.height));
    cam.scale = logical_scale.unwrap_or(0.0);
    cam.center_x = center.0;
    cam.center_y = center.1;
    cam.normalize(h);
    cam
}

fn run_offscreen(o: &Options) -> Result<(), String> {
    let mut scene = Scene::bake(o.seed);
    let instance = new_instance();
    let (_adapter, device, queue) = request_gpu(&instance, None)?;

    let t = Instant::now();
    let mut renderer = Renderer::new(
        &device,
        &queue,
        wgpu::TextureFormat::Rgba8Unorm,
        &scene.map.raster,
        &scene.palette,
        &scene.lods,
        &scene.styles,
    );
    scene.palette.take_dirty_rows();
    let target = Offscreen::new(device, queue);
    println!("gpu: renderer created in {:.0} ms", ms(t));

    let mut failures: Vec<String> = Vec::new();
    let (cx, cy) = (
        f64::from(scene.map.raster.width) / 2.0,
        f64::from(scene.map.raster.height) / 2.0,
    );
    let views = [
        ("detail", view_camera(&scene.map, Some(1.0), (cx, cy))),
        ("overview", view_camera(&scene.map, None, (cx, cy))),
        // Just right of the wrap seam: polylines stored beyond x = 0 must still show.
        ("seam", view_camera(&scene.map, Some(1.0), (40.0, cy))),
    ];
    let mut detail_pixels = Vec::new();
    for (name, camera) in &views {
        let lod = scene.lod_for(camera.scale);
        let params = |draw_borders| FrameParams {
            camera: *camera,
            viewport: OFFSCREEN_SIZE,
            dpi: 1.0,
            selected: 0,
            draw_borders,
            cull: true,
            frame_tag: 0,
        };
        let t = Instant::now();
        let fill_only = target.render(&renderer, &params(false), lod)?;
        let (full, culled_stats) = target.render_with_stats(&renderer, &params(true), lod)?;
        let uncull_params = FrameParams {
            cull: false,
            ..params(true)
        };
        let (all, all_stats) = target.render_with_stats(&renderer, &uncull_params, lod)?;
        let cull_diff = count_diff(&full, &all);
        println!(
            "offscreen {name}: culling draws {} of {} segment instances in {} draw calls; \
             {cull_diff} pixels differ from the unculled frame",
            culled_stats.segments_drawn, all_stats.segments_drawn, culled_stats.draw_calls
        );
        if cull_diff != 0 {
            failures.push(format!("{name}: culled frame differs from the full frame"));
        }
        let fill = fill_only
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| !is_background(&p[..]))
            .count();
        let border = count_diff(&fill_only, &full);
        println!(
            "offscreen {name}: scale {:.3}, lod {lod}, fill pixels {fill}, border pixels {border} \
             (two frames + readback {:.0} ms)",
            camera.scale,
            ms(t)
        );
        if fill == 0 {
            failures.push(format!("{name}: no fill pixels"));
        }
        if border == 0 {
            failures.push(format!("{name}: no border pixels"));
        }
        if *name == "detail" {
            detail_pixels = full;
        }
    }

    // Map-mode switch: one palette write, no other upload.
    let (detail_camera, detail_lod) = (views[0].1, scene.lod_for(views[0].1.scale));
    let fill_params = FrameParams {
        camera: detail_camera,
        viewport: OFFSCREEN_SIZE,
        dpi: 1.0,
        selected: 0,
        draw_borders: false,
        cull: true,
        frame_tag: 0,
    };
    let before = target.render(&renderer, &fill_params, detail_lod)?;
    let t = Instant::now();
    let rows = scene
        .set_mode(&renderer, &target.queue, MapMode::Development)
        .rows;
    let write_ms = ms(t);
    let after = target.render(&renderer, &fill_params, detail_lod)?;
    let mode_changed = count_diff(&before, &after);
    println!(
        "mode switch political -> development: 1 palette write of {rows} rows ({write_ms:.3} ms CPU), \
         {mode_changed} pixels changed in the next frame"
    );
    if mode_changed == 0 {
        failures.push("mode switch changed no pixels".into());
    }
    scene.set_mode(&renderer, &target.queue, MapMode::Political);

    // Ownership change: tiny buffer writes, borders restyle without re-baking.
    let full_params = FrameParams {
        draw_borders: true,
        ..fill_params
    };
    let before = target.render(&renderer, &full_params, detail_lod)?;
    let t = Instant::now();
    let change = scene.change_owners(
        &renderer,
        &target.queue,
        bench::OWNER_CHANGES_PER_SECOND,
        StyleUpload::Span,
    );
    let change_ms = ms(t);
    let after = target.render(&renderer, &full_params, detail_lod)?;
    let owner_changed = count_diff(&before, &after);
    println!(
        "ownership change: {} provinces, {} style write (one call over the changed span), \
         {} palette rows, {change_ms:.3} ms CPU, {owner_changed} pixels changed in the next frame",
        change.provinces, change.style_writes, change.palette_rows
    );
    if change.provinces == 0 {
        failures.push("ownership change changed no province".into());
    }
    if change.style_writes > 1 {
        failures.push("style upload made more than one write_buffer call".into());
    }
    offscreen_event_cost(
        &mut scene,
        &renderer,
        &target,
        &full_params,
        detail_lod,
        &mut failures,
    );
    if owner_changed == 0 {
        failures.push("ownership change changed no pixels".into());
    }

    // GPU timing: the default single-pass timestamps must not change the picture, and the
    // two-pass diagnostic must return both pass times.
    let reference = target.render(&renderer, &full_params, detail_lod)?;
    for split in [false, true] {
        if !renderer.enable_gpu_timing(
            &target.device,
            &target.queue,
            split,
            gputiming::TimingLayout::Shared,
            gputiming::ResolveMode::Late,
        ) {
            println!("gpu timing: adapter has no TIMESTAMP_QUERY, skipped");
            break;
        }
        let tagged = FrameParams {
            frame_tag: 7,
            ..full_params
        };
        let timed = target.render(&renderer, &tagged, detail_lod)?;
        renderer.drain_timing(&target.device, &target.queue);
        let results = renderer.gpu_timing_results().ok_or("no timing results")?;
        let list = results.lock().map_err(|e| format!("timing lock: {e}"))?;
        match list.iter().find(|(tag, _)| *tag == 7) {
            Some((_, t)) => println!(
                "gpu timing ({}): frame {:.3} ms{}, {} pixels differ from the untimed frame \
                 (software rasterizer here: only the query path is checked)",
                if split {
                    "two-pass diagnostic"
                } else {
                    "single pass"
                },
                t.total_ms,
                t.split
                    .map(|s| format!(" (fill {:.3}, borders {:.3})", s[0], s[1]))
                    .unwrap_or_default(),
                count_diff(&reference, &timed)
            ),
            None => failures.push(format!("gpu timing (split {split}): no timestamp result")),
        }
        if count_diff(&reference, &timed) != 0 {
            failures.push(format!("gpu timing (split {split}) changed the picture"));
        }
        if !split && t_is_none(&list) {
            failures.push("single-pass timing returned a split".into());
        }
    }

    if let Some(path) = &o.out {
        write_png(path, OFFSCREEN_SIZE.0, OFFSCREEN_SIZE.1, &detail_pixels)
            .map_err(|e| format!("write {path}: {e}"))?;
        println!("wrote {path}");
    }

    if failures.is_empty() {
        println!("offscreen: OK");
        Ok(())
    } else {
        Err(format!("offscreen checks failed: {}", failures.join("; ")))
    }
}

/// Event cost on the CPU, measured with the offscreen device (software rasterizer here, so
/// the absolute numbers are not Metal's; the call-count effect of `queue.write_buffer` is what
/// this shows): 12 ownership changes uploaded per run of adjacent polylines (the old way) and
/// 12 uploaded as one span write, same scene and same seed sequence. After each method's
/// bursts the frame it left on the GPU is compared with a full re-upload of the styles
/// recomputed from the owner table (`0 pixels differ` is the pass), so neither method can
/// drop a change, and the CPU shadow cannot drift from the GPU buffer unnoticed.
fn offscreen_event_cost(
    scene: &mut Scene,
    renderer: &Renderer,
    target: &Offscreen,
    frame: &FrameParams,
    lod: usize,
    failures: &mut Vec<String>,
) {
    const BURSTS: usize = 12;
    let queue = &target.queue;
    let mut report = |label: &str, upload: StyleUpload| {
        let mut style = Vec::new();
        let mut sim = Vec::new();
        let mut palette = Vec::new();
        let mut writes = Vec::new();
        for _ in 0..BURSTS {
            let c = scene
                .change_owners(renderer, queue, bench::OWNER_CHANGES_PER_SECOND, upload)
                .cost;
            style.push(c.style_ms);
            sim.push(c.sim_ms);
            palette.push(c.palette_ms);
            writes.push(c.style_writes as f64);
        }
        match style_upload_diff(scene, renderer, target, frame, lod) {
            Ok((shadow_matches, differ)) => {
                println!(
                    "event cost ({label}): {differ} pixels differ from a full re-upload of the styles"
                );
                if !shadow_matches {
                    failures.push(format!(
                        "{label}: shadow styles differ from the owner table"
                    ));
                }
                if differ != 0 {
                    failures.push(format!(
                        "{label}: frame differs from a full re-upload of the styles"
                    ));
                }
            }
            Err(e) => failures.push(format!("{label}: style upload check failed: {e}")),
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let max = |v: &[f64]| v.iter().copied().fold(0.0, f64::max);
        println!(
            "event cost ({label}), {BURSTS} bursts of {} owner changes: write_buffer calls mean {:.0} max {:.0}; \
             style upload mean {:.3} ms max {:.3} ms; simulation mean {:.3} ms; palette upload mean {:.3} ms",
            bench::OWNER_CHANGES_PER_SECOND,
            mean(&writes),
            max(&writes),
            mean(&style),
            max(&style),
            mean(&sim),
            mean(&palette)
        );
        (mean(&writes), mean(&style))
    };
    let (per_run_calls, per_run_ms) = report("one write per run, the old way", StyleUpload::PerRun);
    let (span_calls, span_ms) =
        report("one write over the span, the frame loop", StyleUpload::Span);
    println!(
        "event cost: {per_run_calls:.0} -> {span_calls:.0} write_buffer calls per burst, style upload {per_run_ms:.3} -> {span_ms:.3} ms \
         (software rasterizer, not Metal: this is the call-count effect, not the M4 Pro number)"
    );
    if span_calls > 1.0 {
        failures.push("span style upload made more than one call per burst".into());
    }
}

/// Render the frame the last upload left on the GPU, then overwrite the whole style buffer with
/// styles recomputed from the owner table and render again. Returns whether the CPU shadow
/// equals those recomputed styles, and how many pixels differ between the two frames.
fn style_upload_diff(
    scene: &Scene,
    renderer: &Renderer,
    target: &Offscreen,
    frame: &FrameParams,
    lod: usize,
) -> Result<(bool, usize), String> {
    let live = target.render(renderer, frame, lod)?;
    let truth = scene.lods[0].styles(&scene.map.owner);
    let all: Vec<u32> = (0..truth.len() as u32).collect();
    renderer.write_styles(&target.queue, &truth, &all);
    let rewritten = target.render(renderer, frame, lod)?;
    Ok((truth == scene.styles, count_diff(&live, &rewritten)))
}

/// Minimal PNG writer (stored deflate blocks, no compression): debugging aid only.
fn write_png(path: &str, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w as usize * 4 + 1) * h as usize);
    for row in rgba.chunks_exact(w as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65535).peekable();
    while let Some(block) = blocks.next() {
        z.push(u8::from(blocks.peek().is_none()));
        z.extend_from_slice(&(block.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &z);
    chunk(&mut png, b"IEND", &[]);
    std::fs::write(path, png)
}

// ---------------------------------------------------------------------------
// GPU timestamp probe (headless)
// ---------------------------------------------------------------------------

/// Frames per probe variant.
const PROBE_FRAMES: usize = 300;

/// Valid pairs as milliseconds: count, min, mean, max.
fn probe_summary(ms_values: &[f64]) -> String {
    if ms_values.is_empty() {
        return "no valid pair".to_string();
    }
    let min = ms_values.iter().copied().fold(f64::MAX, f64::min);
    let max = ms_values.iter().copied().fold(0.0, f64::max);
    let mean = ms_values.iter().sum::<f64>() / ms_values.len() as f64;
    format!(
        "{} valid pairs, GPU time min {min:.4} ms mean {mean:.4} ms max {max:.4} ms",
        ms_values.len()
    )
}

/// Print one probe variant: the authoritative (late) pairs and, apart, the in-frame pairs of
/// the very same frames, which is the A/B of resolving inside the frame's command buffer.
fn probe_report(
    label: &str,
    results: Option<gputiming::TimingResults>,
    tally: Option<bench::StampTally>,
    in_frame: Option<bench::StampTally>,
) {
    let valid: Vec<f64> = results
        .and_then(|r| {
            r.lock()
                .ok()
                .map(|l| l.iter().map(|(_, t)| t.total_ms).collect())
        })
        .unwrap_or_default();
    println!(
        "PROBE {label}: {PROBE_FRAMES} frames, late resolve: {}",
        probe_summary(&valid)
    );
    if let Some(t) = tally {
        print!("{}", t.render(&format!("PROBE   {label} | late resolve:")));
    }
    if let Some(t) = in_frame {
        println!(
            "PROBE   {label} | in-frame resolve (same frames, diagnostic): {} of {} pairs were not a measurement",
            t.measured_invalid(),
            t.measured.iter().sum::<usize>()
        );
        print!(
            "{}",
            t.render(&format!("PROBE   {label} | in-frame resolve:"))
        );
    }
}

/// The smallest possible timed pass, no application code: clear a 1920x1080 texture with one
/// timestamp pair around the pass. `serial` waits for the GPU after every frame, otherwise
/// frames overlap.
fn probe_minimal(device: &wgpu::Device, queue: &wgpu::Queue, serial: bool) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("probe target"),
        size: wgpu::Extent3d {
            width: OFFSCREEN_SIZE.0,
            height: OFFSCREEN_SIZE.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let timer = gputiming::GpuTimer::new(
        device,
        queue,
        false,
        gputiming::TimingLayout::Shared,
        gputiming::ResolveMode::Late,
    );
    for i in 0..PROBE_FRAMES {
        let Some(slot) = timer.reserve(i, 2) else {
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
            timer.collect(device, queue);
            continue;
        };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("probe frame"),
        });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("probe pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: Some(timer.pass_writes(slot, 0)),
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        timer.encode_in_frame_resolve(&mut encoder, slot);
        queue.submit([encoder.finish()]);
        timer.after_submit();
        let _ = device.poll(if serial {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        });
        timer.collect(device, queue);
    }
    timer.drain(device, queue);
    probe_report(
        &format!(
            "minimal clear pass, {}",
            if serial { "serial" } else { "pipelined" }
        ),
        Some(timer.results()),
        Some(timer.tally()),
        Some(timer.in_frame_tally()),
    );
}

/// The real map frame (offscreen target), serial or pipelined.
fn probe_real_frames(scene: &Scene, renderer: &mut Renderer, target: &Offscreen, serial: bool) {
    if !renderer.enable_gpu_timing(
        &target.device,
        &target.queue,
        false,
        gputiming::TimingLayout::Shared,
        gputiming::ResolveMode::Late,
    ) {
        println!("PROBE real frame: no TIMESTAMP_QUERY");
        return;
    }
    let (cx, cy) = (
        f64::from(scene.map.raster.width) / 2.0,
        f64::from(scene.map.raster.height) / 2.0,
    );
    let camera = view_camera(&scene.map, Some(1.0), (cx, cy));
    let lod = scene.lod_for(camera.scale);
    let mut waits = Vec::new();
    for i in 0..PROBE_FRAMES {
        let params = FrameParams {
            camera,
            viewport: OFFSCREEN_SIZE,
            dpi: 1.0,
            selected: 0,
            draw_borders: true,
            cull: true,
            frame_tag: i,
        };
        let submitted = Instant::now();
        let (commands, _) =
            renderer.render(&target.device, &target.queue, &target.view, &params, lod);
        renderer.submit(&target.queue, vec![commands]);
        let _ = target.device.poll(if serial {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        });
        renderer.collect_timing(&target.device, &target.queue);
        waits.push(ms(submitted));
    }
    renderer.drain_timing(&target.device, &target.queue);
    let label = format!(
        "real map frame, {}",
        if serial { "serial" } else { "pipelined" }
    );
    if serial
        && let Some(results) = renderer.gpu_timing_results()
        && let Ok(list) = results.lock()
        && !list.is_empty()
    {
        // Sanity check of the timestamp period: the CPU-observed time of a serial frame
        // (encode + submit + wait) cannot be shorter than the GPU time of its pass.
        let gpu_mean = list.iter().map(|(_, t)| t.total_ms).sum::<f64>() / list.len() as f64;
        let cpu_mean = waits.iter().sum::<f64>() / waits.len() as f64;
        println!(
            "PROBE   {label}: CPU-observed encode+submit+wait mean {cpu_mean:.4} ms vs GPU timestamp mean {gpu_mean:.4} ms \
                 (GPU / CPU = {:.2}: far above 1 or far below 0.05 means the reported timestamp period is wrong)",
            gpu_mean / cpu_mean
        );
    }
    probe_report(
        &label,
        renderer.gpu_timing_results(),
        renderer.gpu_tally(),
        renderer.gpu_in_frame_tally(),
    );
}

/// `--gpu-probe`: no window, no drawable. Tells whether timestamp queries return usable
/// values on this machine, and shows the A/B of resolving inside the frame's command buffer
/// (the original way) against resolving in a separate submit after the frame is done.
fn run_gpu_probe(o: &Options) -> Result<(), String> {
    let instance = new_instance();
    let (adapter, device, queue) = request_gpu(&instance, None)?;
    let features = adapter.features();
    println!(
        "PROBE features      TIMESTAMP_QUERY {}, TIMESTAMP_QUERY_INSIDE_ENCODERS {}, TIMESTAMP_QUERY_INSIDE_PASSES {}",
        features.contains(wgpu::Features::TIMESTAMP_QUERY),
        features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
        features.contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES),
    );
    if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        println!(
            "PROBE result        the adapter has no TIMESTAMP_QUERY: the GPU time cannot be measured here"
        );
        return Ok(());
    }
    println!(
        "PROBE period        {} ns per tick as reported by the queue (this decides the ms of every pair)",
        queue.get_timestamp_period()
    );
    probe_minimal(&device, &queue, true);
    probe_minimal(&device, &queue, false);

    let mut scene = Scene::bake(o.seed);
    let mut renderer = Renderer::new(
        &device,
        &queue,
        wgpu::TextureFormat::Rgba8Unorm,
        &scene.map.raster,
        &scene.palette,
        &scene.lods,
        &scene.styles,
    );
    scene.palette.take_dirty_rows();
    let target = Offscreen::new(device, queue);
    for serial in [true, false] {
        probe_real_frames(&scene, &mut renderer, &target, serial);
    }
    println!(
        "PROBE reading       `late resolve` must be all `ok` in every variant; `in-frame resolve` shows what the original \
         way returned for the same frames (zero / reversed / stale end stamps = the resolve ran before the pass wrote them)."
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Windowed mode (interactive and --bench)
// ---------------------------------------------------------------------------

struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: Renderer,
}

enum Frame {
    Presented(bench::Phases, FrameStats),
    Skipped,
}

fn since_ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

impl Gfx {
    fn draw(&mut self, params: &FrameParams, lod: usize) -> Result<Frame, String> {
        let mut phases = bench::Phases::default();
        let t = Instant::now();
        let acquired = self.surface.get_current_texture();
        phases.acquire = since_ms(t);
        let surface_texture = match acquired {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return Ok(Frame::Skipped);
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return Ok(Frame::Skipped);
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                return Err("surface validation error".into());
            }
        };
        let t = Instant::now();
        let view = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let (commands, stats) = self
            .renderer
            .render(&self.device, &self.queue, &view, params, lod);
        phases.encode = since_ms(t);
        let t = Instant::now();
        self.renderer.submit(&self.queue, vec![commands]);
        phases.submit = since_ms(t);
        let t = Instant::now();
        self.window.pre_present_notify();
        self.queue.present(surface_texture);
        phases.present = since_ms(t);
        Ok(Frame::Presented(phases, stats))
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }
}

struct Pending {
    start: Instant,
    cpu_ms: f64,
    tag: Tag,
    t: f64,
    phases: bench::Phases,
    events: bench::EventCost,
    lod: usize,
    stats: FrameStats,
}

struct BenchRun {
    frame_no: usize,
    /// Measuring has begun: warm-up done and the window size settled.
    started: bool,
    /// Last window resize (or start), the size must stay put for `SETTLE_S` before measuring.
    last_resize: Instant,
    tried_fullscreen: bool,
    script_start: Option<Instant>,
    prev_t: f64,
    pending: Option<Pending>,
    skipped: usize,
    skipped_warmup: usize,
    /// Surface size (physical) and scale factor at the first measured frame.
    viewport: Option<(u32, u32, f64)>,
    viewport_changed: bool,
    samples: Vec<Sample>,
    gpu_log: Arc<Mutex<Vec<(usize, f64)>>>,
}

struct App {
    opts: Options,
    scene: Scene,
    camera: Camera,
    gfx: Option<Gfx>,
    bench: Option<BenchRun>,
    cursor: (f64, f64),
    dragging: bool,
    selected: u16,
    exit: Option<ExitCode>,
    /// Event-loop activity since the previous frame ended (see `bench::LoopInfo`).
    loop_stats: bench::LoopInfo,
    last_cb_end: Instant,
    cb_start: Instant,
}

/// Index into `bench::WINDOW_KINDS`.
fn window_event_kind(event: &WindowEvent) -> usize {
    match event {
        WindowEvent::RedrawRequested => 0,
        WindowEvent::CursorMoved { .. } => 1,
        WindowEvent::Focused(_) => 2,
        WindowEvent::Occluded(_) => 3,
        WindowEvent::Moved(_) => 4,
        WindowEvent::Resized(_) => 5,
        WindowEvent::ScaleFactorChanged { .. } => 6,
        WindowEvent::ThemeChanged(_) => 7,
        WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } => 8,
        WindowEvent::KeyboardInput { .. } => 9,
        WindowEvent::ModifiersChanged(_) => 10,
        _ => 11,
    }
}

impl App {
    fn viewport(&self) -> (f64, f64) {
        let g = self.gfx.as_ref().expect("gfx");
        (f64::from(g.config.width), f64::from(g.config.height))
    }

    fn dpi(&self) -> f32 {
        self.gfx
            .as_ref()
            .map_or(1.0, |g| g.window.scale_factor() as f32)
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: &str) {
        eprintln!("error: {message}");
        self.exit = Some(ExitCode::from(2));
        event_loop.exit();
    }

    fn create_gfx(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let window = Arc::new(
            event_loop
                .create_window(window_attributes(self.opts.bench))
                .map_err(|e| format!("create_window: {e}"))?,
        );
        let instance = new_instance();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("create_surface: {e}"))?;
        let (adapter, device, queue) = request_gpu(&instance, Some(&surface))?;
        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("surface not supported by the adapter")?;
        let caps = surface.get_capabilities(&adapter);
        // Plain (non-sRGB) format: palette bytes are shown exactly as authored.
        if let Some(f) = caps.formats.iter().copied().find(|f| !f.is_srgb()) {
            config.format = f;
        }
        config.present_mode = if self.opts.bench && !self.opts.vsync {
            wgpu::PresentMode::AutoNoVsync
        } else {
            wgpu::PresentMode::AutoVsync
        };
        surface.configure(&device, &config);
        println!(
            "window: {}x{} physical, scale factor {}, format {:?}, present mode {:?}",
            config.width,
            config.height,
            window.scale_factor(),
            config.format,
            config.present_mode
        );

        let t = Instant::now();
        let mut renderer = Renderer::new(
            &device,
            &queue,
            config.format,
            &self.scene.map.raster,
            &self.scene.palette,
            &self.scene.lods,
            &self.scene.styles,
        );
        self.scene.palette.take_dirty_rows();
        println!("gpu: renderer created in {:.0} ms", ms(t));
        if self.opts.bench {
            if renderer.enable_gpu_timing(
                &device,
                &queue,
                self.opts.gpu_split,
                self.opts.timing_layout,
                self.opts.gpu_resolve,
            ) {
                println!(
                    "gpu: timestamp queries on ({}, {} query sets, {} resolve, timestamp period {} ns/tick as reported by the queue)",
                    if self.opts.gpu_split {
                        "two render passes, diagnostic"
                    } else {
                        "one timestamp pair around the frame's single render pass"
                    },
                    self.opts.timing_layout.name(),
                    self.opts.gpu_resolve.name(),
                    renderer
                        .gpu_timing_info()
                        .map_or(f64::NAN, |(period, _, _)| period)
                );
            } else {
                println!(
                    "gpu: the adapter has no TIMESTAMP_QUERY: the GPU time cannot be measured, the run will be INVALID"
                );
            }
        }
        self.camera.scale = window.scale_factor();

        self.gfx = Some(Gfx {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
        });
        Ok(())
    }

    fn frame_params(&self, frame_tag: usize) -> FrameParams {
        let (w, h) = self.viewport();
        FrameParams {
            camera: self.camera,
            viewport: (w as u32, h as u32),
            dpi: self.dpi(),
            selected: u32::from(self.selected),
            draw_borders: !self.opts.no_borders,
            cull: !self.opts.no_cull,
            frame_tag,
        }
    }

    fn update_title(&self) {
        let Some(g) = &self.gfx else { return };
        let owner = if self.selected == 0 {
            "-".to_string()
        } else {
            self.scene.map.owner[usize::from(self.selected)].to_string()
        };
        g.window.set_title(&format!(
            "ParvaMachina P2 | {} | zoom {:.2} | province {} owner {}",
            self.scene.mode.name(),
            self.camera.scale / f64::from(self.dpi()),
            self.selected,
            owner
        ));
    }

    fn pick_under_cursor(&mut self) {
        let (w, h) = self.viewport();
        let (mx, my) = self
            .camera
            .screen_to_map(self.cursor.0, self.cursor.1, w, h);
        self.selected = self.scene.map.raster.pick(mx, my).unwrap_or(0);
    }

    fn interactive_redraw(&mut self, event_loop: &ActiveEventLoop) {
        let (_, h) = self.viewport();
        self.camera.normalize(h);
        let params = self.frame_params(0);
        let lod = self
            .scene
            .lod_for(self.camera.scale / f64::from(params.dpi));
        let result = self.gfx.as_mut().expect("gfx").draw(&params, lod);
        if let Err(e) = result {
            self.fail(event_loop, &e);
        }
    }

    fn apply_mode(&mut self, mode: MapMode) -> bench::EventCost {
        match &self.gfx {
            Some(g) => self.scene.set_mode(&g.renderer, &g.queue, mode).cost,
            None => bench::EventCost::default(),
        }
    }

    /// Returns the number of provinces that changed owner and what it cost.
    fn apply_owner_burst(&mut self, count: usize) -> (usize, bench::EventCost) {
        match &self.gfx {
            Some(g) => {
                let change =
                    self.scene
                        .change_owners(&g.renderer, &g.queue, count, StyleUpload::Span);
                (change.provinces, change.cost)
            }
            None => (0, bench::EventCost::default()),
        }
    }

    fn bench_redraw(&mut self, event_loop: &ActiveEventLoop) {
        let frame_start = Instant::now();
        let (_, h) = self.viewport();
        let dpi = f64::from(self.dpi());
        let duration = self.opts.duration;
        let mut run = self.bench.take().expect("bench run");

        // Everything winit did since the previous frame ended belongs to that frame's outside time.
        let loop_info = std::mem::take(&mut self.loop_stats);
        if let Some(p) = run.pending.take() {
            run.samples.push(Sample {
                t: p.t,
                frame_ms: (frame_start - p.start).as_secs_f64() * 1000.0,
                cpu_ms: p.cpu_ms,
                gpu_ms: None,
                tag: p.tag,
                phases: p.phases,
                events: p.events,
                lod: p.lod,
                segments: p.stats.segments_drawn,
                draw_calls: p.stats.draw_calls,
                gpu_work: None,
                gpu_split: None,
                gpu_ticks: None,
                gpu_inflight: None,
                gpu_gap_ms: None,
                loop_info,
            });
        }

        // Measuring starts once the warm-up is done and the window size has settled. If
        // the borderless window did not get 1920x1080 logical but the monitor is exactly
        // that size, switch to borderless fullscreen once and wait for the size again.
        if !run.started
            && run.frame_no >= bench::WARMUP_FRAMES
            && run.last_resize.elapsed().as_secs_f64() >= bench::SETTLE_S
            && let Some(g) = &self.gfx
        {
            let now = (g.config.width, g.config.height, g.window.scale_factor());
            let size_ok = bench::is_expected_logical(bench::logical_size((now.0, now.1), now.2));
            let monitor_ok = g.window.current_monitor().is_some_and(|mon| {
                bench::is_expected_logical(bench::logical_size(
                    (mon.size().width, mon.size().height),
                    mon.scale_factor(),
                ))
            });
            if !size_ok && !run.tried_fullscreen && !self.opts.any_size && monitor_ok {
                run.tried_fullscreen = true;
                run.last_resize = Instant::now();
                eprintln!(
                    "info: window is {}x{} physical, the monitor is 1920x1080 logical: switching to borderless fullscreen",
                    now.0, now.1
                );
                g.window
                    .set_fullscreen(Some(winit::window::Fullscreen::Borderless(None)));
            } else {
                run.started = true;
            }
        }
        let measuring = run.started;
        let t = if measuring {
            let start = *run.script_start.get_or_insert(frame_start);
            (frame_start - start).as_secs_f64()
        } else {
            0.0
        };
        if measuring && t >= duration {
            self.bench = Some(run);
            self.finish_bench(event_loop);
            return;
        }
        if measuring && let Some(g) = &self.gfx {
            let now = (g.config.width, g.config.height, g.window.scale_factor());
            match run.viewport {
                None => {
                    run.viewport = Some(now);
                    let logical = bench::logical_size((now.0, now.1), now.2);
                    if !bench::is_expected_logical(logical) && !self.opts.any_size {
                        eprintln!(
                            "warning: window is {:.0}x{:.0} logical, the criterion needs 1920x1080; \
                             the run will be reported INVALID (the monitor must be at least 1920x1080 logical: use an external display or a scaled resolution that gives 1080 logical pixels of height; the window cannot be resized)",
                            logical.0, logical.1
                        );
                    }
                }
                Some(first) if first != now => run.viewport_changed = true,
                _ => {}
            }
        }

        // Events of this frame. Warm-up primes the palette and style upload paths.
        let events = if measuring {
            bench::events_between(run.prev_t, t)
        } else {
            match run.frame_no {
                20 => {
                    self.apply_mode(MapMode::Development);
                    Events::default()
                }
                40 => {
                    self.apply_mode(MapMode::Political);
                    Events::default()
                }
                60 => {
                    self.apply_owner_burst(bench::OWNER_CHANGES_PER_SECOND);
                    Events::default()
                }
                _ => Events::default(),
            }
        };
        // Everything the events cost on the CPU is the `update` phase (it used to be unmeasured).
        let update_start = Instant::now();
        let mut event_cost = bench::EventCost::default();
        if measuring {
            if events.mode_switch {
                let next = self.scene.mode.toggled();
                event_cost.add(self.apply_mode(next));
            }
            if events.owner_change {
                let (_, cost) = self.apply_owner_burst(bench::OWNER_CHANGES_PER_SECOND);
                event_cost.add(cost);
            }
        }
        let update_ms = since_ms(update_start);

        let map_w = self.camera.map_w;
        let map_h = self.camera.map_h;
        let (cx, cy, logical_scale) = bench::camera_at(t, duration, map_w, map_h);
        self.camera.center_x = cx;
        self.camera.center_y = cy;
        self.camera.scale = logical_scale * dpi;
        self.camera.normalize(h);

        let index = run.samples.len();
        // Warm-up frames carry a tag that matches no sample.
        let params = self.frame_params(if measuring { index } else { usize::MAX });
        let lod = self.scene.lod_for(self.camera.scale / dpi);
        let outcome = self.gfx.as_mut().expect("gfx").draw(&params, lod);
        match outcome {
            Err(e) => {
                self.bench = Some(run);
                self.fail(event_loop, &e);
                return;
            }
            Ok(Frame::Skipped) => {
                if measuring {
                    eprintln!(
                        "warning: frame skipped (window occluded or surface lost); keep the window visible"
                    );
                }
                run.pending = None;
                if measuring {
                    run.skipped += 1;
                } else {
                    run.skipped_warmup += 1;
                }
            }
            Ok(Frame::Presented(mut phases, stats)) => {
                phases.update = update_ms;
                let g = self.gfx.as_ref().expect("gfx");
                if measuring {
                    let log = Arc::clone(&run.gpu_log);
                    let submitted = Instant::now();
                    g.queue.on_submitted_work_done(move || {
                        if let Ok(mut l) = log.lock() {
                            l.push((index, submitted.elapsed().as_secs_f64() * 1000.0));
                        }
                    });
                }
                let poll_start = Instant::now();
                if self.opts.gpu_sync {
                    // Diagnostic: serialise CPU and GPU (the run is INVALID, see the note).
                    let _ = g.device.poll(wgpu::PollType::wait_indefinitely());
                } else {
                    let _ = g.device.poll(wgpu::PollType::Poll);
                }
                // Late resolve of the frames whose GPU work is done (counted as poll time).
                g.renderer.collect_timing(&g.device, &g.queue);
                phases.poll = since_ms(poll_start);
                if measuring {
                    run.pending = Some(Pending {
                        start: frame_start,
                        cpu_ms: ms(frame_start),
                        tag: Tag::from_events(events),
                        t,
                        phases,
                        events: event_cost,
                        lod,
                        stats,
                    });
                }
            }
        }

        if measuring {
            run.prev_t = t;
        }
        run.frame_no += 1;
        self.bench = Some(run);
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    /// Esc or closing the window during `--bench`: the run is INVALID, exit code 2.
    fn cancel_bench(&mut self, event_loop: &ActiveEventLoop) {
        if self.exit.is_none() {
            println!(
                "BENCH verdict       INVALID  (run cancelled before the end, nothing was measured to completion)"
            );
            self.exit = Some(ExitCode::from(2));
        }
        self.bench = None;
        event_loop.exit();
    }

    fn finish_bench(&mut self, event_loop: &ActiveEventLoop) {
        let run = self.bench.take().expect("bench run");
        if let Some(g) = &self.gfx {
            let _ = g.device.poll(wgpu::PollType::wait_indefinitely());
            // Resolve and read back the frames still in flight (late resolve).
            g.renderer.drain_timing(&g.device, &g.queue);
        }
        let skipped = run.skipped;
        let skipped_warmup = run.skipped_warmup;
        let viewport = run.viewport;
        let viewport_changed = run.viewport_changed;
        let mut samples = run.samples;
        if let Some(results) = self
            .gfx
            .as_ref()
            .and_then(|g| g.renderer.gpu_timing_results())
            && let Ok(list) = results.lock()
        {
            for &(index, times) in list.iter() {
                if let Some(s) = samples.get_mut(index) {
                    s.gpu_work = Some(times.total_ms);
                    s.gpu_split = times.split;
                    s.gpu_ticks = times.ticks;
                    s.gpu_inflight = Some(times.inflight);
                }
            }
        }
        // Overlap of consecutive GPU passes: start of this pass minus end of the previous one.
        let period_ns = self
            .gfx
            .as_ref()
            .and_then(|g| g.renderer.gpu_timing_info())
            .map_or(1.0, |(period, _, _)| period);
        for i in 1..samples.len() {
            if let (Some((start, _)), Some((_, prev_end))) =
                (samples[i].gpu_ticks, samples[i - 1].gpu_ticks)
            {
                samples[i].gpu_gap_ms =
                    Some((i128::from(start) - i128::from(prev_end)) as f64 * period_ns / 1.0e6);
            }
        }
        if let Ok(log) = run.gpu_log.lock() {
            for &(index, gpu_ms) in log.iter() {
                if let Some(s) = samples.get_mut(index) {
                    s.gpu_ms = Some(gpu_ms);
                }
            }
        }
        let invalid_stamps = self
            .gfx
            .as_ref()
            .map_or(0, |g| g.renderer.gpu_invalid_stamps());
        match bench::summarize(&samples, self.opts.budget_ms) {
            Some(mut report) => {
                report.invalid_stamps = invalid_stamps;
                let (pw, ph, scale) = viewport.unwrap_or((0, 0, 1.0));
                let logical = bench::logical_size((pw, ph), scale);
                let size_ok = bench::is_expected_logical(logical);
                // Only the plain default run may decide; every diagnostic flag makes it INVALID.
                let reasons = bench::invalid_reasons(&bench::RunSettings {
                    size_ok,
                    viewport_changed,
                    skipped_frames: skipped,
                    any_size: self.opts.any_size,
                    no_borders: self.opts.no_borders,
                    no_cull: self.opts.no_cull,
                    gpu_split: self.opts.gpu_split,
                    gpu_sync: self.opts.gpu_sync,
                    non_default_resolve: self.opts.gpu_resolve != gputiming::ResolveMode::Late,
                    non_default_layout: self.opts.timing_layout != gputiming::TimingLayout::Shared,
                    vsync: self.opts.vsync,
                    budget_overridden: (self.opts.budget_ms - bench::DEFAULT_BUDGET_MS).abs()
                        > f64::EPSILON,
                    duration_overridden: (self.opts.duration - bench::DEFAULT_DURATION_S).abs()
                        > f64::EPSILON,
                });
                let preconditions_ok = reasons.is_empty();
                println!(
                    "BENCH viewport      {pw}x{ph} physical, scale factor {scale}, {:.0}x{:.0} logical \
                     (criterion: 1920x1080 logical) -> {}",
                    logical.0,
                    logical.1,
                    if size_ok {
                        "ok"
                    } else if self.opts.any_size {
                        "different size accepted by --any-size"
                    } else {
                        "WRONG SIZE"
                    }
                );
                if !preconditions_ok {
                    println!(
                        "BENCH not deciding  this run cannot end PASS or FAIL (verdict INVALID, exit code 1): {}",
                        reasons.join("; ")
                    );
                }
                print!("{}", report.render(self.opts.budget_ms, preconditions_ok));
                if let Some(g) = &self.gfx {
                    if let Some(tally) = g.renderer.gpu_tally() {
                        println!(
                            "BENCH gpu diag      pairs of the authoritative resolve ({} resolve; a pair that repeats or starts before the slot's previous one ended is `stale`):",
                            self.opts.gpu_resolve.name()
                        );
                        print!("{}", tally.render("BENCH gpu diag"));
                    }
                    if self.opts.gpu_resolve == gputiming::ResolveMode::Late
                        && let Some(tally) = g.renderer.gpu_in_frame_tally()
                    {
                        println!(
                            "BENCH gpu in-frame  the same frames resolved inside the frame's own command buffer (diagnostic A/B, never used for the verdict): {} of {} measured pairs were not a measurement",
                            tally.measured_invalid(),
                            tally.measured.iter().sum::<usize>()
                        );
                        print!("{}", tally.render("BENCH gpu in-frame"));
                    }
                }
                println!(
                    "BENCH note          criterion = work time per frame: CPU work (everything but the acquire wait) + GPU time \
                     (timestamp queries), worst frame. The frame period includes the acquire wait and is information only. \
                     Present mode {}; a mode switch = 1 palette write in the frame that shows it; the CPU cost of event frames \
                     is split into the `update` phase and the `BENCH event cost` lines",
                    if self.opts.vsync { "vsync" } else { "no vsync" }
                );
                println!(
                    "BENCH variant       borders {}, culling {}, gpu timing {}, timestamp layout {}, gpu resolve {}, gpu sync {}",
                    if self.opts.no_borders {
                        "OFF (diagnostic, run is INVALID)"
                    } else {
                        "on"
                    },
                    if self.opts.no_cull {
                        "off (diagnostic, run is INVALID)"
                    } else {
                        "on"
                    },
                    if self.opts.gpu_split {
                        "two passes (--gpu-split changes how the frame is drawn: diagnostic, run is INVALID)"
                    } else {
                        "single pass, one timestamp pair around it (does not change the frame)"
                    },
                    if self.opts.timing_layout == gputiming::TimingLayout::Shared {
                        "shared".to_string()
                    } else {
                        format!(
                            "{} (diagnostic, run is INVALID)",
                            self.opts.timing_layout.name()
                        )
                    },
                    if self.opts.gpu_resolve == gputiming::ResolveMode::Late {
                        "late (separate submit after the frame)".to_string()
                    } else {
                        format!(
                            "{} (diagnostic, run is INVALID)",
                            self.opts.gpu_resolve.name()
                        )
                    },
                    if self.opts.gpu_sync {
                        "ON (waits for the GPU after every frame: diagnostic, run is INVALID)"
                    } else {
                        "off"
                    }
                );
                if viewport_changed {
                    println!(
                        "BENCH warning       the window was resized during the measurement: result is not trustworthy"
                    );
                }
                if skipped > 0 {
                    println!(
                        "BENCH warning       {skipped} measured frames were skipped (window occluded or surface lost): result is not trustworthy"
                    );
                }
                if skipped_warmup > 0 {
                    println!(
                        "BENCH info          {skipped_warmup} warm-up frames were skipped (not part of the measurement)"
                    );
                }
                let pass = preconditions_ok && report.passes(self.opts.budget_ms);
                self.exit = Some(if pass {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                });
            }
            None => {
                eprintln!("error: no frames measured");
                self.exit = Some(ExitCode::from(2));
            }
        }
        event_loop.exit();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        if let Err(e) = self.create_gfx(event_loop) {
            self.fail(event_loop, &e);
            return;
        }
        if self.opts.bench {
            println!(
                "BENCH starting      {} s script after warm-up; Esc or closing the window cancels the run \
                 (INVALID, exit code 2). Only the plain default run can end PASS or FAIL: any diagnostic flag (--gpu-split, --gpu-sync, --gpu-resolve in-frame, --gpu-timing-layout per-slot, --no-borders, --no-cull, --vsync, --any-size, --budget-ms, --duration) makes the verdict INVALID, and so does a missing GPU time.",
                self.opts.duration
            );
            event_loop.set_control_flow(ControlFlow::Poll);
            self.bench = Some(BenchRun {
                frame_no: 0,
                started: false,
                last_resize: Instant::now(),
                tried_fullscreen: false,
                script_start: None,
                prev_t: 0.0,
                pending: None,
                skipped: 0,
                skipped_warmup: 0,
                viewport: None,
                viewport_changed: false,
                samples: Vec::new(),
                gpu_log: Arc::new(Mutex::new(Vec::new())),
            });
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
            self.update_title();
        }
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        self.cb_enter();
        let kind = match cause {
            StartCause::Poll => 0,
            StartCause::Init => 2,
            _ => 1,
        };
        self.loop_stats.new_events[kind] = self.loop_stats.new_events[kind].saturating_add(1);
        self.cb_exit();
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        self.cb_enter();
        self.loop_stats.about_to_wait = self.loop_stats.about_to_wait.saturating_add(1);
        self.cb_exit();
    }

    fn device_event(&mut self, _event_loop: &ActiveEventLoop, _id: DeviceId, _event: DeviceEvent) {
        self.cb_enter();
        self.loop_stats.device = self.loop_stats.device.saturating_add(1);
        self.cb_exit();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.cb_enter();
        let redraw = matches!(event, WindowEvent::RedrawRequested);
        let kind = window_event_kind(&event);
        self.loop_stats.window[kind] = self.loop_stats.window[kind].saturating_add(1);
        self.handle_window_event(event_loop, event);
        if redraw {
            // The frame itself is not "own callback time"; the next frame's loop window starts here.
            self.last_cb_end = Instant::now();
            self.loop_stats = bench::LoopInfo::default();
        } else {
            self.cb_exit();
        }
    }
}

impl App {
    /// Entering a winit callback: the time since the previous callback ended was spent inside
    /// winit, AppKit or the OS.
    fn cb_enter(&mut self) {
        let now = Instant::now();
        let gap = now.duration_since(self.last_cb_end).as_secs_f64() * 1000.0;
        let l = &mut self.loop_stats;
        l.callbacks = l.callbacks.saturating_add(1);
        l.max_gap_ms = l.max_gap_ms.max(gap);
        l.sum_gap_ms += gap;
        self.cb_start = now;
    }

    fn cb_exit(&mut self) {
        let now = Instant::now();
        self.loop_stats.inside_ms += now.duration_since(self.cb_start).as_secs_f64() * 1000.0;
        self.last_cb_end = now;
    }
    fn handle_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                if self.opts.bench {
                    self.cancel_bench(event_loop);
                } else {
                    event_loop.exit();
                }
            }
            WindowEvent::KeyboardInput { event, .. }
                if self.opts.bench
                    && event.state == ElementState::Pressed
                    && event.physical_key == PhysicalKey::Code(KeyCode::Escape) =>
            {
                self.cancel_bench(event_loop);
            }
            WindowEvent::Resized(size) => {
                if let Some(run) = &mut self.bench {
                    run.last_resize = Instant::now();
                }
                if let Some(g) = &mut self.gfx {
                    g.resize(size.width, size.height);
                    g.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if self.gfx.is_none() {
                    return;
                }
                if self.opts.bench {
                    if self.bench.is_none() {
                        return; // cancelled or finished: the loop is exiting
                    }
                    self.bench_redraw(event_loop);
                } else {
                    self.interactive_redraw(event_loop);
                }
            }
            _ if self.opts.bench => {}
            WindowEvent::CursorMoved { position, .. } => {
                let (_, h) = self.viewport();
                if self.dragging {
                    let (dx, dy) = (position.x - self.cursor.0, position.y - self.cursor.1);
                    self.camera.pan_by_pixels(dx, dy, h);
                }
                self.cursor = (position.x, position.y);
                let before = self.selected;
                self.pick_under_cursor();
                if self.dragging || before != self.selected {
                    self.update_title();
                    if let Some(g) = &self.gfx {
                        g.window.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.dragging = state == ElementState::Pressed;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let steps = match delta {
                    MouseScrollDelta::LineDelta(_, y) => f64::from(y),
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                let (w, h) = self.viewport();
                self.camera
                    .zoom_at(1.15f64.powf(steps), self.cursor.0, self.cursor.1, w, h);
                self.update_title();
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                let (w, h) = self.viewport();
                let step = 80.0 * f64::from(self.dpi());
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::Escape) => {
                        event_loop.exit();
                        return;
                    }
                    PhysicalKey::Code(KeyCode::Digit1) => {
                        self.apply_mode(MapMode::Political);
                    }
                    PhysicalKey::Code(KeyCode::Digit2) => {
                        self.apply_mode(MapMode::Development);
                    }
                    PhysicalKey::Code(KeyCode::KeyO) => {
                        let (n, _) = self.apply_owner_burst(bench::OWNER_CHANGES_PER_SECOND);
                        println!("ownership change: {n} provinces");
                    }
                    PhysicalKey::Code(KeyCode::ArrowLeft) => {
                        self.camera.pan_by_pixels(step, 0.0, h)
                    }
                    PhysicalKey::Code(KeyCode::ArrowRight) => {
                        self.camera.pan_by_pixels(-step, 0.0, h)
                    }
                    PhysicalKey::Code(KeyCode::ArrowUp) => self.camera.pan_by_pixels(0.0, step, h),
                    PhysicalKey::Code(KeyCode::ArrowDown) => {
                        self.camera.pan_by_pixels(0.0, -step, h)
                    }
                    PhysicalKey::Code(KeyCode::Equal | KeyCode::NumpadAdd) => {
                        self.camera.zoom_at(1.25, w / 2.0, h / 2.0, w, h)
                    }
                    PhysicalKey::Code(KeyCode::Minus | KeyCode::NumpadSubtract) => {
                        self.camera.zoom_at(0.8, w / 2.0, h / 2.0, w, h)
                    }
                    _ => return,
                }
                self.pick_under_cursor();
                self.update_title();
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                }
            }
            _ => {}
        }
    }
}

/// Window for interactive use (decorated) or for the benchmark: borderless, fixed size,
/// at the screen origin, so no title bar or menu bar eats into the 1920x1080 logical
/// surface the criterion needs. The benchmark checks the size it really got.
fn window_attributes(bench: bool) -> winit::window::WindowAttributes {
    let attributes = Window::default_attributes()
        .with_title("ParvaMachina P2 map render")
        .with_inner_size(LogicalSize::new(1920.0, 1080.0));
    if bench {
        attributes
            .with_decorations(false)
            .with_resizable(false)
            .with_position(winit::dpi::LogicalPosition::new(0.0, 0.0))
    } else {
        attributes
    }
}

fn run_windowed(o: Options) -> Result<ExitCode, String> {
    let scene = Scene::bake(o.seed);
    let camera = Camera::new(
        f64::from(scene.map.raster.width),
        f64::from(scene.map.raster.height),
    );
    let event_loop = EventLoop::new().map_err(|e| format!("event loop: {e}"))?;
    let mut app = App {
        opts: o,
        scene,
        camera,
        gfx: None,
        bench: None,
        cursor: (0.0, 0.0),
        dragging: false,
        selected: 0,
        exit: None,
        loop_stats: bench::LoopInfo::default(),
        last_cb_end: Instant::now(),
        cb_start: Instant::now(),
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("event loop: {e}"))?;
    Ok(app.exit.unwrap_or(ExitCode::SUCCESS))
}

fn main() -> ExitCode {
    let options = match parse_options() {
        Ok(o) => o,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };
    let result = if options.gpu_probe {
        run_gpu_probe(&options).map(|()| ExitCode::SUCCESS)
    } else if options.offscreen {
        run_offscreen(&options).map(|()| ExitCode::SUCCESS)
    } else {
        run_windowed(options)
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}
