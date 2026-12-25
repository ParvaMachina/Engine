//! `lab report`: how every metric is distributed over the seeds of a
//! laboratory's directory, and whether the expectations of its experiment hold.
//!
//! Everything is made from `manifest.json` and `runs.jsonl` alone and holds no
//! time, so the same runs give the same `report.json` and `series.csv`. A
//! distribution is over the seeds that ran to the end; a failed seed is listed
//! and left out.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use parva_det::Fx;
use parva_det::fx::{SCALE, isqrt_u64};
use schemars::JsonSchema;
use serde::Serialize;

use super::experiment::{At, Seeds, Stat};
use super::{Run, Runs};

/// Format tag of `report.json`.
const REPORT_FORMAT: &str = "parva-lab-report-1";
/// Bins of a histogram.
const HISTOGRAM_BINS: usize = 10;

/// How a quantity is distributed over seeds. The statistics are `null` when no
/// seed has a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Distribution {
    /// Seeds with a value.
    pub seeds: u64,
    /// The least value.
    pub min: Option<String>,
    /// 5th percentile (nearest rank, as every percentile here).
    pub p5: Option<String>,
    /// 25th percentile.
    pub p25: Option<String>,
    /// Median.
    pub p50: Option<String>,
    /// 75th percentile.
    pub p75: Option<String>,
    /// 95th percentile.
    pub p95: Option<String>,
    /// The greatest value.
    pub max: Option<String>,
    /// The mean, truncated toward zero.
    pub mean: Option<String>,
    /// Seeds in each of ten equally wide bins from `min` to `max`; empty when
    /// no seed has a value.
    pub histogram: Vec<u64>,
}

/// The numbers of a [`Distribution`].
pub(crate) struct Summary {
    /// Seeds with a value.
    pub(crate) seeds: u64,
    /// `min`, the five percentiles, `max` and the mean; `None` without a value.
    values: Option<[Fx; 8]>,
    histogram: Vec<u64>,
}

/// The position of a statistic in [`Summary::values`].
fn slot(stat: Stat) -> usize {
    match stat {
        Stat::Min => 0,
        Stat::P5 => 1,
        Stat::P25 => 2,
        Stat::P50 => 3,
        Stat::P75 => 4,
        Stat::P95 => 5,
        Stat::Max => 6,
        Stat::Mean => 7,
    }
}

/// The name a statistic has in an experiment file.
fn stat_name(stat: Stat) -> &'static str {
    match stat {
        Stat::Min => "min",
        Stat::P5 => "p5",
        Stat::P25 => "p25",
        Stat::P50 => "p50",
        Stat::P75 => "p75",
        Stat::P95 => "p95",
        Stat::Max => "max",
        Stat::Mean => "mean",
    }
}

impl Summary {
    /// Summarises the values of the seeds.
    pub(crate) fn of(mut values: Vec<Fx>) -> Summary {
        values.sort_unstable();
        let seeds = values.len() as u64;
        let (Some(&min), Some(&max)) = (values.first(), values.last()) else {
            return Summary {
                seeds,
                values: None,
                histogram: Vec::new(),
            };
        };
        // Nearest rank: the least value that `percent` of the seeds do not pass.
        let at = |percent: usize| {
            let rank = (percent * values.len()).div_ceil(100).max(1);
            values[rank - 1]
        };
        let sum: i128 = values.iter().map(|value| i128::from(value.raw())).sum();
        // The mean of values that fit fits, however large their sum.
        let mean = i64::try_from(sum / values.len() as i128).unwrap_or_default();
        let span = i128::from(max.raw()) - i128::from(min.raw()) + 1;
        let mut histogram = vec![0; HISTOGRAM_BINS];
        for value in &values {
            let offset = i128::from(value.raw()) - i128::from(min.raw());
            let bin = offset * HISTOGRAM_BINS as i128 / span;
            if let Some(count) = usize::try_from(bin)
                .ok()
                .and_then(|bin| histogram.get_mut(bin))
            {
                *count += 1;
            }
        }
        Summary {
            seeds,
            values: Some([
                min,
                at(5),
                at(25),
                at(50),
                at(75),
                at(95),
                max,
                Fx::from_raw(mean),
            ]),
            histogram,
        }
    }

    /// One statistic.
    pub(crate) fn get(&self, stat: Stat) -> Option<Fx> {
        self.values.map(|values| values[slot(stat)])
    }

    /// The form that is printed.
    pub(crate) fn distribution(&self) -> Distribution {
        let text = |stat| self.get(stat).map(|value| value.to_string());
        Distribution {
            seeds: self.seeds,
            min: text(Stat::Min),
            p5: text(Stat::P5),
            p25: text(Stat::P25),
            p50: text(Stat::P50),
            p75: text(Stat::P75),
            p95: text(Stat::P95),
            max: text(Stat::Max),
            mean: text(Stat::Mean),
            histogram: self.histogram.clone(),
        }
    }
}

/// A count of a run as a value; no count of a run comes near the limit.
pub(crate) fn count(value: u64) -> Fx {
    Fx::from_int(i64::try_from(value).unwrap_or(i64::MAX))
}

/// The most the standard error of a share of `seeds` seeds can be, in
/// percentage points (`50 / sqrt(seeds)`).
pub(crate) fn standard_error_points(seeds: u64) -> Option<String> {
    let scale = SCALE.unsigned_abs();
    (2_500 * scale * scale)
        .checked_div(seeds)
        .map(|square| Fx::from_raw(isqrt_u64(square).cast_signed()).to_string())
}

/// A distribution after one sample year.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SampleOut {
    /// The years simulated.
    pub year: u32,
    /// The values of the seeds there.
    pub distribution: Distribution,
}

/// One metric of `report.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct MetricSeries {
    /// The metric.
    pub(crate) id: String,
    /// Seeds of which a sum did not fit and was saturated at some sample year.
    pub(crate) saturated_seeds: u64,
    /// The distribution after every sample year.
    pub(crate) samples: Vec<SampleOut>,
}

/// The commands of one kind that reached a tick boundary, over a whole run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CommandDistribution {
    /// The command.
    pub(crate) kind: String,
    /// Applied per run.
    pub(crate) applied: Distribution,
    /// Refused per run.
    pub(crate) rejected: Distribution,
}

/// An expectation of the experiment, judged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ExpectationOut {
    /// The metric.
    pub metric: String,
    /// The sample year it looks at.
    pub year: u32,
    /// The statistic over the seeds: `min`, `p5`, `p25`, `p50`, `p75`, `p95`,
    /// `max` or `mean`.
    pub stat: String,
    /// The least it may be.
    pub min: Option<String>,
    /// The most it may be.
    pub max: Option<String>,
    /// What it is; `null` when no seed has a value.
    pub value: Option<String>,
    /// Whether it is within the bounds. An expectation without a value does not
    /// hold.
    pub holds: bool,
}

/// A seed that did not reach the end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct FailedRun {
    /// The seed.
    pub(crate) seed: u64,
    /// The tick that failed.
    pub(crate) tick: u64,
    /// The error code.
    pub(crate) code: String,
    /// What went wrong.
    pub(crate) message: String,
}

/// `report.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    format: &'static str,
    /// The experiment's name.
    pub(crate) experiment: String,
    game: String,
    game_version: String,
    build: String,
    /// Semantic fingerprint of the content.
    pub(crate) content_fingerprint: String,
    /// Fingerprint of the baked map.
    pub(crate) map_fingerprint: String,
    years: u32,
    seeds: Seeds,
    /// Seeds of the experiment.
    pub(crate) total: u64,
    /// Seeds that have a run, failed ones included.
    pub(crate) done: u64,
    /// Whether every seed has a run.
    pub(crate) complete: bool,
    /// The seeds that failed.
    pub(crate) failed: Vec<FailedRun>,
    /// [`standard_error_points`] of the seeds that ran to the end.
    pub(crate) standard_error_points: Option<String>,
    sample_years: Vec<u32>,
    /// The metrics, in the order of the experiment.
    pub(crate) metrics: Vec<MetricSeries>,
    events_run: Distribution,
    commands: Vec<CommandDistribution>,
    /// The expectations, in the order of the experiment.
    pub(crate) expectations: Vec<ExpectationOut>,
}

/// The values the `ended` runs have for metric `metric` at sample `sample`.
fn values<'a>(ended: impl Iterator<Item = &'a &'a Run>, metric: usize, sample: usize) -> Vec<Fx> {
    ended
        .filter_map(|run| *run.series.get(metric)?.get(sample)?)
        .collect()
}

/// The report on the runs of a directory.
pub(crate) fn report(held: &Runs) -> Report {
    let manifest = &held.manifest;
    let experiment = &manifest.experiment;
    let ended: Vec<&Run> = held.runs.iter().filter(|run| run.error.is_none()).collect();
    let summary = |metric: usize, sample: usize| Summary::of(values(ended.iter(), metric, sample));
    let metrics = experiment
        .metrics
        .iter()
        .enumerate()
        .map(|(index, metric)| MetricSeries {
            id: metric.id.clone(),
            saturated_seeds: ended
                .iter()
                .filter(|run| run.saturated.contains(&metric.id))
                .count() as u64,
            samples: manifest
                .sample_years
                .iter()
                .enumerate()
                .map(|(sample, &year)| SampleOut {
                    year,
                    distribution: summary(index, sample).distribution(),
                })
                .collect(),
        })
        .collect();
    let kinds: BTreeSet<&str> = ended
        .iter()
        .flat_map(|run| run.commands.keys().map(String::as_str))
        .collect();
    let commands = kinds
        .into_iter()
        .map(|kind| {
            let tallies = || {
                ended
                    .iter()
                    .map(move |run| run.commands.get(kind).copied().unwrap_or_default())
            };
            CommandDistribution {
                kind: kind.to_owned(),
                applied: Summary::of(tallies().map(|tally| count(tally.applied)).collect())
                    .distribution(),
                rejected: Summary::of(tallies().map(|tally| count(tally.rejected)).collect())
                    .distribution(),
            }
        })
        .collect();
    let expectations = experiment
        .expect
        .iter()
        .filter_map(|expectation| {
            let metric = experiment
                .metrics
                .iter()
                .position(|metric| metric.id == expectation.metric)?;
            let year = match expectation.at {
                At::Year(year) => year,
                At::End(_) => experiment.years,
            };
            let sample = manifest.sample_years.iter().position(|&at| at == year)?;
            let value = summary(metric, sample).get(expectation.stat);
            let bound =
                |text: &Option<String>| text.as_deref().and_then(super::experiment::parse_decimal);
            let (min, max) = (bound(&expectation.min), bound(&expectation.max));
            Some(ExpectationOut {
                metric: expectation.metric.clone(),
                year,
                stat: stat_name(expectation.stat).to_owned(),
                min: expectation.min.clone(),
                max: expectation.max.clone(),
                value: value.map(|value| value.to_string()),
                holds: value.is_some_and(|value| {
                    min.is_none_or(|min| value >= min) && max.is_none_or(|max| value <= max)
                }),
            })
        })
        .collect();
    Report {
        format: REPORT_FORMAT,
        experiment: experiment.name.clone(),
        game: manifest.game.clone(),
        game_version: manifest.game_version.clone(),
        build: manifest.build.clone(),
        content_fingerprint: manifest.content_fingerprint.clone(),
        map_fingerprint: manifest.map_fingerprint.clone(),
        years: experiment.years,
        seeds: experiment.seeds,
        total: experiment.seeds.count,
        done: held.runs.len() as u64,
        complete: held.complete(),
        failed: held
            .runs
            .iter()
            .filter_map(|run| {
                let error = run.error.as_ref()?;
                Some(FailedRun {
                    seed: run.seed,
                    tick: error.tick,
                    code: error.code.clone(),
                    message: error.message.clone(),
                })
            })
            .collect(),
        standard_error_points: standard_error_points(ended.len() as u64),
        sample_years: manifest.sample_years.clone(),
        metrics,
        events_run: Summary::of(ended.iter().map(|run| count(run.events_run)).collect())
            .distribution(),
        commands,
        expectations,
    }
}

/// `series.csv`: a line per seed and sample year reached, a column per metric,
/// empty where there is no value. Metric ids need no quoting
/// ([`is_within_limits`](super::experiment::Experiment::is_within_limits)).
pub(crate) fn series_csv(held: &Runs) -> String {
    let mut text = String::from("seed,year");
    for metric in &held.manifest.experiment.metrics {
        text.push(',');
        text.push_str(&metric.id);
    }
    text.push('\n');
    for run in &held.runs {
        let reached = run.series.iter().map(Vec::len).max().unwrap_or(0);
        for (sample, year) in held.manifest.sample_years.iter().take(reached).enumerate() {
            let _ = write!(text, "{},{year}", run.seed);
            for series in &run.series {
                text.push(',');
                if let Some(Some(value)) = series.get(sample) {
                    let _ = write!(text, "{value}");
                }
            }
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(values: &[i64]) -> Vec<Fx> {
        values.iter().map(|&value| Fx::from_int(value)).collect()
    }

    #[test]
    fn percentiles_are_nearest_ranks() {
        let summary = Summary::of(fx(&(1..=200).rev().collect::<Vec<_>>()));
        let get = |stat| summary.get(stat).unwrap().to_string();
        assert_eq!(get(Stat::Min), "1");
        assert_eq!(get(Stat::P5), "10");
        assert_eq!(get(Stat::P25), "50");
        assert_eq!(get(Stat::P50), "100");
        assert_eq!(get(Stat::P75), "150");
        assert_eq!(get(Stat::P95), "190");
        assert_eq!(get(Stat::Max), "200");
        assert_eq!(get(Stat::Mean), "100.5");
        assert_eq!(summary.histogram, [20; 10]);

        let one = Summary::of(fx(&[7]));
        assert_eq!(one.get(Stat::P5), one.get(Stat::P95));
        assert_eq!(one.histogram, [1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let none = Summary::of(Vec::new());
        assert_eq!(none.get(Stat::Mean), None);
        assert!(none.histogram.is_empty());
    }

    #[test]
    fn the_widest_values_stay_in_range() {
        let summary = Summary::of(vec![Fx::MIN, Fx::MAX, Fx::MAX]);
        assert_eq!(summary.get(Stat::Min), Some(Fx::MIN));
        assert_eq!(summary.get(Stat::Max), Some(Fx::MAX));
        assert_eq!(summary.histogram.iter().sum::<u64>(), 3);
        assert_eq!(summary.histogram[9], 2);
        let extreme = Summary::of(vec![Fx::MIN, Fx::MIN]);
        assert_eq!(extreme.get(Stat::Mean), Some(Fx::MIN));
        assert_eq!(count(u64::MAX), Fx::from_int(i64::MAX));
    }

    #[test]
    fn the_standard_error_shrinks_with_the_seeds() {
        assert_eq!(standard_error_points(0), None);
        assert_eq!(standard_error_points(1).unwrap(), "50");
        assert_eq!(standard_error_points(200).unwrap(), "3.5355");
    }
}
