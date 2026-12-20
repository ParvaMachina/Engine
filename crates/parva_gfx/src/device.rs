//! Adapter selection, device creation and device-loss tracking.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::GfxError;

/// How to pick the adapter and what to ask the device for.
#[derive(Clone, Debug)]
pub struct GpuConfig {
    /// Debug label of the device.
    pub label: String,
    /// Which kind of adapter to prefer.
    pub power_preference: wgpu::PowerPreference,
    /// Retry with the fallback (software) adapter when no hardware adapter is available.
    pub allow_software_fallback: bool,
    /// Request `TIMESTAMP_QUERY` when the adapter offers it (GPU frame timing).
    pub timestamps: bool,
}

impl Default for GpuConfig {
    fn default() -> Self {
        Self {
            label: "parva_gfx".to_owned(),
            power_preference: wgpu::PowerPreference::HighPerformance,
            allow_software_fallback: true,
            timestamps: true,
        }
    }
}

/// What the chosen adapter is, for logs and reports.
#[derive(Clone, Debug)]
pub struct AdapterSummary {
    /// Adapter name as reported by the driver.
    pub name: String,
    /// Graphics API in use.
    pub backend: wgpu::Backend,
    /// Integrated, discrete, virtual or CPU.
    pub device_type: wgpu::DeviceType,
    /// Driver name and version.
    pub driver: String,
    /// Whether the device was created with `TIMESTAMP_QUERY`.
    pub timestamp_query: bool,
}

/// Device-loss and uncaptured-error bookkeeping shared with wgpu callbacks.
#[derive(Default)]
struct Watch {
    lost: AtomicBool,
    reason: Mutex<Option<String>>,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl Watch {
    fn mark_lost(&self, reason: String) {
        if let Ok(mut slot) = self.reason.lock() {
            slot.get_or_insert(reason);
        }
        self.lost.store(true, Ordering::Release);
    }
}

/// The GPU context: instance, adapter, device and queue, plus loss tracking.
pub struct Gpu {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: GpuConfig,
    summary: AdapterSummary,
    watch: Arc<Watch>,
    generation: u64,
}

pub(crate) fn new_instance() -> wgpu::Instance {
    // Vulkan, Metal and DX12 only (the crate enables no GL backend). `WGPU_BACKEND` and the
    // other wgpu environment variables still apply.
    wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env())
}

fn request_adapter(
    instance: &wgpu::Instance,
    config: &GpuConfig,
    surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, GfxError> {
    let mut options = wgpu::RequestAdapterOptions {
        power_preference: config.power_preference,
        force_fallback_adapter: false,
        compatible_surface: surface,
        apply_limit_buckets: false,
    };
    match pollster::block_on(instance.request_adapter(&options)) {
        Ok(adapter) => Ok(adapter),
        Err(first) if config.allow_software_fallback => {
            options.force_fallback_adapter = true;
            pollster::block_on(instance.request_adapter(&options))
                .map_err(|second| GfxError::NoAdapter(format!("{first}; fallback: {second}")))
        }
        Err(first) => Err(GfxError::NoAdapter(first.to_string())),
    }
}

fn request_device(
    adapter: &wgpu::Adapter,
    config: &GpuConfig,
    watch: &Arc<Watch>,
) -> Result<(wgpu::Device, wgpu::Queue), GfxError> {
    let required_features = if config.timestamps {
        adapter.features() & wgpu::Features::TIMESTAMP_QUERY
    } else {
        wgpu::Features::empty()
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some(&config.label),
        required_features,
        ..Default::default()
    }))
    .map_err(|e| GfxError::Device(e.to_string()))?;

    let lost_watch = Arc::clone(watch);
    device.set_device_lost_callback(move |reason, message| {
        tracing::warn!(?reason, %message, "GPU device lost");
        lost_watch.mark_lost(format!("{reason:?}: {message}"));
    });
    let error_watch = Arc::clone(watch);
    // The default handler panics; losing a device makes every later call fail, so errors are
    // recorded and logged instead and the frame loop decides what to do.
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        tracing::error!(%error, "uncaptured wgpu error");
        error_watch.errors.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut last) = error_watch.last_error.lock() {
            *last = Some(error.to_string());
        }
    }));
    Ok((device, queue))
}

impl Gpu {
    /// Creates a context without a window (offscreen rendering, tests, tools).
    pub fn new(config: GpuConfig) -> Result<Self, GfxError> {
        Self::with_instance(new_instance(), config, None)
    }

    /// Creates a context whose adapter can present to `surface`. The surface must have been
    /// created from `instance` (see [`crate::open_window`]).
    pub(crate) fn with_instance(
        instance: wgpu::Instance,
        config: GpuConfig,
        surface: Option<&wgpu::Surface<'_>>,
    ) -> Result<Self, GfxError> {
        let watch = Arc::new(Watch::default());
        let adapter = request_adapter(&instance, &config, surface)?;
        let (device, queue) = request_device(&adapter, &config, &watch)?;
        let summary = summarize(&adapter, &device);
        tracing::info!(
            name = %summary.name,
            backend = ?summary.backend,
            device_type = ?summary.device_type,
            timestamps = summary.timestamp_query,
            "GPU ready"
        );
        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            config,
            summary,
            watch,
            generation: 0,
        })
    }

    /// The wgpu instance (surfaces are created from it).
    pub fn instance(&self) -> &wgpu::Instance {
        &self.instance
    }

    /// The adapter in use.
    pub fn adapter(&self) -> &wgpu::Adapter {
        &self.adapter
    }

    /// The device.
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// The queue.
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Description of the adapter for logs.
    pub fn summary(&self) -> &AdapterSummary {
        &self.summary
    }

    /// Whether the device supports GPU timestamps.
    pub fn has_timestamps(&self) -> bool {
        self.summary.timestamp_query
    }

    /// How many times the device has been rebuilt; objects compare it with the value they were
    /// built for to know when to rebuild.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the device is lost; submits fail until [`Gpu::recover`].
    pub fn is_lost(&self) -> bool {
        self.watch.lost.load(Ordering::Acquire)
    }

    /// Why the device was lost, once it is.
    pub fn lost_reason(&self) -> Option<String> {
        self.watch.reason.lock().ok().and_then(|r| r.clone())
    }

    /// Errors wgpu reported outside any error scope since the device was created.
    pub fn uncaptured_error_count(&self) -> u64 {
        self.watch.errors.load(Ordering::Relaxed)
    }

    /// The most recent uncaptured error, if any.
    pub fn last_uncaptured_error(&self) -> Option<String> {
        self.watch.last_error.lock().ok().and_then(|e| e.clone())
    }

    /// `Err(DeviceLost)` while the device is lost.
    pub fn ensure_alive(&self) -> Result<(), GfxError> {
        if self.is_lost() {
            Err(GfxError::DeviceLost(
                self.lost_reason().unwrap_or_else(|| "unknown".to_owned()),
            ))
        } else {
            Ok(())
        }
    }

    /// Destroys the device on purpose, as if the driver had lost it (tests and tooling).
    pub fn simulate_loss(&self) {
        self.device.destroy();
        // The wgpu callback may be deferred to the next poll; the state must be visible now.
        self.watch
            .mark_lost("Destroyed: simulated device loss".to_owned());
    }

    /// Builds a new adapter and device after a loss and bumps [`Gpu::generation`]. `surface`
    /// is the window surface the adapter must be able to present to, when there is one; it
    /// must be reconfigured afterwards ([`crate::WindowSurface::recover`] does both).
    pub fn recover(&mut self, surface: Option<&wgpu::Surface<'_>>) -> Result<(), GfxError> {
        let watch = Arc::new(Watch::default());
        let adapter = request_adapter(&self.instance, &self.config, surface)?;
        let (device, queue) = request_device(&adapter, &self.config, &watch)?;
        self.summary = summarize(&adapter, &device);
        self.adapter = adapter;
        self.device = device;
        self.queue = queue;
        self.watch = watch;
        self.generation += 1;
        tracing::info!(generation = self.generation, "GPU device recovered");
        Ok(())
    }

    /// Lets wgpu run its callbacks; with `wait` it blocks until the submitted work finished.
    pub fn poll(&self, wait: bool) {
        let poll_type = if wait {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        };
        // A poll error means the device is gone, which `is_lost` reports; nothing to do here.
        let _ = self.device.poll(poll_type);
    }

    /// Submits command buffers, failing when the device is lost.
    pub fn submit(
        &self,
        buffers: impl IntoIterator<Item = wgpu::CommandBuffer>,
    ) -> Result<Option<wgpu::SubmissionIndex>, GfxError> {
        self.ensure_alive()?;
        Ok(self.queue.submit(buffers))
    }
}

fn summarize(adapter: &wgpu::Adapter, device: &wgpu::Device) -> AdapterSummary {
    let info = adapter.get_info();
    AdapterSummary {
        name: info.name,
        backend: info.backend,
        device_type: info.device_type,
        driver: format!("{} {}", info.driver, info.driver_info),
        timestamp_query: device.features().contains(wgpu::Features::TIMESTAMP_QUERY),
    }
}
