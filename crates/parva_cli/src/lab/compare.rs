//! `lab compare`: the runs of two directories side by side, seed by seed.
//!
//! The same seed in both is one pair. A metric is compared over the pairs that
//! ran to the end on both sides and have a value there, so a difference is not
//! made by one side having other seeds. No significance is claimed.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;
use schemars::JsonSchema;
use serde::Serialize;

use super::experiment::{Metric, Stat};
use super::report::{Distribution, Summary, count, standard_error_points};
use super::{Run, Runs};

/// One of the two directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SideOut {
    /// The directory.
    pub dir: String,
    /// The experiment's name.
    pub experiment: String,
    /// The game's version.
    pub game_version: String,
    /// Hash of the executable that ran.
    pub build: String,
    /// Semantic fingerprint of the content.
    pub content_fingerprint: String,
    /// Fingerprint of the baked map.
    pub map_fingerprint: String,
    /// Simulated years of every run.
    pub years: u32,
    /// Seeds of the experiment.
    pub total: u64,
    /// Seeds that have a run, failed ones included.
    pub done: u64,
    /// Seeds that failed.
    pub failed: u64,
    /// Whether every seed has a run.
    pub complete: bool,
}

/// Each statistic of the second directory minus that of the first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct DifferenceOut {
    /// Of the least values.
    pub min: Option<String>,
    /// Of the 5th percentiles.
    pub p5: Option<String>,
    /// Of the 25th percentiles.
    pub p25: Option<String>,
    /// Of the medians.
    pub p50: Option<String>,
    /// Of the 75th percentiles.
    pub p75: Option<String>,
    /// Of the 95th percentiles.
    pub p95: Option<String>,
    /// Of the greatest values.
    pub max: Option<String>,
    /// Of the means.
    pub mean: Option<String>,
}

/// One quantity in both directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ComparedOut {
    /// The metric, or `events_run`, `commands.<kind>.applied` or
    /// `commands.<kind>.rejected`.
    pub id: String,
    /// Seeds that have a value in both.
    pub pairs: u64,
    /// Of those pairs, the ones in which a sum of the metric did not fit and
    /// was saturated in either run at some sample year, so the values compared
    /// may be the limit instead of the sum.
    pub saturated_pairs: u64,
    /// The first directory over those seeds.
    pub a: Distribution,
    /// The second directory over those seeds.
    pub b: Distribution,
    /// `b` minus `a`, statistic by statistic.
    pub difference: DifferenceOut,
    /// Seeds whose value is greater in the second.
    pub increased: u64,
    /// Seeds whose value is less in the second.
    pub decreased: u64,
    /// Seeds with the same value.
    pub unchanged: u64,
}

/// Result of `lab compare`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct LabCompareResult {
    /// The first directory.
    pub a: SideOut,
    /// The second.
    pub b: SideOut,
    /// The sample year the metrics are compared at.
    pub year: u32,
    /// Seeds that ran to the end in both.
    pub paired: u64,
    /// Seeds only the first has a run of.
    pub only_in_a: u64,
    /// Seeds only the second has a run of.
    pub only_in_b: u64,
    /// Seeds both have a run of that failed in one of them or both.
    pub failed_pairs: u64,
    /// The most the standard error of a share of the pairs can be, in
    /// percentage points.
    pub standard_error_points: Option<String>,
    /// Pairs that end in the same world hash; `null` when the two run for
    /// different years.
    pub same_final_hash: Option<u64>,
    /// The metrics both define alike, in the order of the first.
    pub metrics: Vec<ComparedOut>,
    /// The events and commands of the whole runs; empty when the two run for
    /// different years.
    pub counters: Vec<ComparedOut>,
    /// Metrics only the first has.
    pub metrics_only_in_a: Vec<String>,
    /// Metrics only the second has.
    pub metrics_only_in_b: Vec<String>,
    /// Metrics both name but define differently; they are not compared.
    pub redefined_metrics: Vec<String>,
}

fn side(directory: String, held: &Runs) -> SideOut {
    let manifest = &held.manifest;
    SideOut {
        dir: directory,
        experiment: manifest.experiment.name.clone(),
        game_version: manifest.game_version.clone(),
        build: manifest.build.clone(),
        content_fingerprint: manifest.content_fingerprint.clone(),
        map_fingerprint: manifest.map_fingerprint.clone(),
        years: manifest.experiment.years,
        total: manifest.experiment.seeds.count,
        done: held.runs.len() as u64,
        failed: held.failed(),
        complete: held.complete(),
    }
}

/// The values of one quantity in the pairs that have it in both runs, each with
/// whether one of the two is saturated.
fn compared(id: String, pairs: impl Iterator<Item = (Fx, Fx, bool)>) -> ComparedOut {
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let (mut increased, mut decreased, mut unchanged) = (0, 0, 0);
    let mut saturated_pairs = 0;
    for (first, second, saturated) in pairs {
        saturated_pairs += u64::from(saturated);
        match second.cmp(&first) {
            std::cmp::Ordering::Greater => increased += 1,
            std::cmp::Ordering::Less => decreased += 1,
            std::cmp::Ordering::Equal => unchanged += 1,
        }
        a.push(first);
        b.push(second);
    }
    let (a, b) = (Summary::of(a), Summary::of(b));
    let difference = |stat| {
        let (first, second) = (a.get(stat)?, b.get(stat)?);
        Some(second.saturating_sub(first).to_string())
    };
    ComparedOut {
        id,
        pairs: a.seeds,
        saturated_pairs,
        difference: DifferenceOut {
            min: difference(Stat::Min),
            p5: difference(Stat::P5),
            p25: difference(Stat::P25),
            p50: difference(Stat::P50),
            p75: difference(Stat::P75),
            p95: difference(Stat::P95),
            max: difference(Stat::Max),
            mean: difference(Stat::Mean),
        },
        a: a.distribution(),
        b: b.distribution(),
        increased,
        decreased,
        unchanged,
    }
}

/// The sample years both directories have, in order.
pub(crate) fn common_years(a: &Runs, b: &Runs) -> Vec<u32> {
    a.manifest
        .sample_years
        .iter()
        .copied()
        .filter(|year| b.manifest.sample_years.contains(year))
        .collect()
}

/// The counters of the whole runs of `pairs`.
fn counters(pairs: &[(&Run, &Run)]) -> Vec<ComparedOut> {
    let mut all = vec![compared(
        "events_run".to_owned(),
        pairs
            .iter()
            .map(|(a, b)| (count(a.events_run), count(b.events_run), false)),
    )];
    let kinds: BTreeSet<&str> = pairs
        .iter()
        .flat_map(|(a, b)| a.commands.keys().chain(b.commands.keys()))
        .map(String::as_str)
        .collect();
    for kind in kinds {
        let tally = |run: &Run| run.commands.get(kind).copied().unwrap_or_default();
        all.push(compared(
            format!("commands.{kind}.applied"),
            pairs
                .iter()
                .map(|(a, b)| (count(tally(a).applied), count(tally(b).applied), false)),
        ));
        all.push(compared(
            format!("commands.{kind}.rejected"),
            pairs
                .iter()
                .map(|(a, b)| (count(tally(a).rejected), count(tally(b).rejected), false)),
        ));
    }
    all
}

/// Compares the runs of `a` and `b` at sample year `year`, one of
/// [`common_years`].
pub(crate) fn compare(a: (String, &Runs), b: (String, &Runs), year: u32) -> LabCompareResult {
    let ((dir_a, a), (dir_b, b)) = (a, b);
    let second: BTreeMap<u64, &Run> = b.runs.iter().map(|run| (run.seed, run)).collect();
    let both: Vec<(&Run, &Run)> = a
        .runs
        .iter()
        .filter_map(|run| Some((run, *second.get(&run.seed)?)))
        .collect();
    let pairs: Vec<(&Run, &Run)> = both
        .iter()
        .copied()
        .filter(|(a, b)| a.error.is_none() && b.error.is_none())
        .collect();

    let sample = |held: &Runs| held.manifest.sample_years.iter().position(|&at| at == year);
    let (sample_a, sample_b) = (sample(a), sample(b));
    let metrics_b: BTreeMap<&str, (usize, &Metric)> = b
        .manifest
        .experiment
        .metrics
        .iter()
        .enumerate()
        .map(|(index, metric)| (metric.id.as_str(), (index, metric)))
        .collect();
    let mut metrics = Vec::new();
    let (mut only_a, mut redefined) = (Vec::new(), Vec::new());
    for (index, metric) in a.manifest.experiment.metrics.iter().enumerate() {
        let Some(&(other, theirs)) = metrics_b.get(metric.id.as_str()) else {
            only_a.push(metric.id.clone());
            continue;
        };
        if metric != theirs {
            redefined.push(metric.id.clone());
            continue;
        }
        let value = |run: &Run, metric: usize, sample: Option<usize>| {
            *run.series.get(metric)?.get(sample?)?
        };
        metrics.push(compared(
            metric.id.clone(),
            pairs.iter().filter_map(|(a, b)| {
                let saturated = |run: &Run| run.saturated.contains(&metric.id);
                Some((
                    value(a, index, sample_a)?,
                    value(b, other, sample_b)?,
                    saturated(a) || saturated(b),
                ))
            }),
        ));
    }
    let only_b = b
        .manifest
        .experiment
        .metrics
        .iter()
        .filter(|theirs| {
            a.manifest
                .experiment
                .metrics
                .iter()
                .all(|ours| ours.id != theirs.id)
        })
        .map(|metric| metric.id.clone())
        .collect();

    let same_length = a.manifest.experiment.years == b.manifest.experiment.years;
    LabCompareResult {
        year,
        paired: pairs.len() as u64,
        only_in_a: (a.runs.len() - both.len()) as u64,
        only_in_b: (b.runs.len() - both.len()) as u64,
        failed_pairs: (both.len() - pairs.len()) as u64,
        standard_error_points: standard_error_points(pairs.len() as u64),
        same_final_hash: same_length.then(|| {
            pairs
                .iter()
                .filter(|(a, b)| a.final_hash == b.final_hash)
                .count() as u64
        }),
        metrics,
        counters: if same_length {
            counters(&pairs)
        } else {
            Vec::new()
        },
        metrics_only_in_a: only_a,
        metrics_only_in_b: only_b,
        redefined_metrics: redefined,
        a: side(dir_a, a),
        b: side(dir_b, b),
    }
}
