//! The system profile panel: tick time, time per system stage, queue and chunk counters from the
//! host's metrics, and the recent frame times of the client.

use parva_app::FrameProfile;
use parva_host::MetricsSnapshot;

/// Median, 99th percentile and maximum of a series, in the series' own unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Percentiles {
    /// Values in the series.
    pub count: usize,
    /// Median.
    pub p50: f32,
    /// 99th percentile.
    pub p99: f32,
    /// Largest value.
    pub max: f32,
}

/// Percentiles of `values`, or `None` for an empty series.
pub fn percentiles(values: &[f32]) -> Option<Percentiles> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let at = |per_cent: usize| sorted[(sorted.len() - 1) * per_cent / 100];
    Some(Percentiles {
        count: sorted.len(),
        p50: at(50),
        p99: at(99),
        max: sorted[sorted.len() - 1],
    })
}

fn ms(nanoseconds: u64) -> f32 {
    nanoseconds as f32 / 1.0e6
}

fn series_line(label: &str, series: &[f32]) -> String {
    match percentiles(series) {
        Some(p) => format!(
            "{label}: p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms ({} frames)",
            p.p50, p.p99, p.max, p.count
        ),
        None => format!("{label}: no samples yet"),
    }
}

/// Draws the panel into `ui`.
pub fn show(ui: &mut egui::Ui, metrics: &MetricsSnapshot, frames: &FrameProfile) {
    ui.heading("Simulation");
    ui.label(format!(
        "ticks {} | tick time p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
        metrics.ticks,
        ms(metrics.tick_time.p50_ns),
        ms(metrics.tick_time.p99_ns),
        ms(metrics.tick_time.max_ns),
    ));
    ui.label(format!(
        "commands applied {} / rejected {} | queue {} of {} (peak {}) | refused at submit {}",
        metrics.commands_applied,
        metrics.commands_rejected,
        metrics.queue_depth,
        metrics.queue_capacity,
        metrics.queue_peak_depth,
        metrics.submissions_refused,
    ));
    ui.label(format!(
        "events run {} | effects applied {} | chunks changed per tick p50 {} / max {} of {}",
        metrics.events_run,
        metrics.effects_applied,
        metrics.chunks_changed.p50,
        metrics.chunks_changed.max,
        metrics.chunks_total,
    ));
    ui.label(format!(
        "host frames {} ({} over budget) | ticks dropped by the catch-up limit {}",
        metrics.frames, metrics.frames_over_budget, metrics.ticks_dropped,
    ));

    ui.separator();
    ui.heading("Systems");
    if metrics.systems.is_empty() {
        ui.label("No system timings (the host runs without them).");
    } else {
        egui::Grid::new("profile_systems")
            .striped(true)
            .num_columns(6)
            .show(ui, |ui| {
                for title in ["System", "Stage", "Runs", "p50 us", "p99 us", "max us"] {
                    ui.strong(title);
                }
                ui.end_row();
                for system in &metrics.systems {
                    ui.label(system.name);
                    ui.label(format!("{:?}", system.stage));
                    ui.label(system.time.count.to_string());
                    ui.label(format!("{:.1}", system.time.p50_ns as f32 / 1.0e3));
                    ui.label(format!("{:.1}", system.time.p99_ns as f32 / 1.0e3));
                    ui.label(format!("{:.1}", system.time.max_ns as f32 / 1.0e3));
                    ui.end_row();
                }
            });
    }

    ui.separator();
    ui.heading("Client frames");
    ui.label(series_line("CPU work", &frames.cpu_ms));
    ui.label(series_line("GPU", &frames.gpu_ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_series_has_no_percentiles() {
        assert_eq!(percentiles(&[]), None);
    }

    #[test]
    fn percentiles_pick_ranked_values() {
        let values: Vec<f32> = (1..=100).map(|v| v as f32).collect();
        let p = percentiles(&values).expect("a series");
        assert_eq!(p.count, 100);
        assert_eq!(p.p50, 50.0);
        assert_eq!(p.p99, 99.0);
        assert_eq!(p.max, 100.0);
    }

    #[test]
    fn a_single_value_is_every_percentile() {
        let p = percentiles(&[2.5]).expect("a series");
        assert_eq!((p.p50, p.p99, p.max), (2.5, 2.5, 2.5));
    }
}
