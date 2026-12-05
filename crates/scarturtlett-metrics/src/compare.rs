//! Comparison of two sets of runs, metric by metric.
//!
//! For every metric, lower is better. Each side contributes one value per
//! complete run that has the metric. A metric that comes from frame lines (the
//! frame time of a draw band) also carries how many frame lines each value is
//! the median of; a value of fewer than [`MIN_FRAMES_PER_BAND`] lines does not
//! count towards the verdict, though it is still shown. With fewer than
//! [`MIN_RUNS_PER_SIDE`] counted runs on a side there is no verdict; if the two
//! sides' ranges overlap there is no difference; otherwise the side with the
//! lower median wins.

use serde::{Deserialize, Serialize};

use crate::run::{Band, RunSummary, median};

/// Complete runs with a value that each side needs before a verdict is given.
///
/// With two runs a side, the test that the two [min, max] ranges do not overlap
/// is weak: a verdict of "better" says the ranges did not overlap, and nothing
/// stronger. More runs make the ranges wider and the test harder to pass.
pub const MIN_RUNS_PER_SIDE: usize = 2;

/// Frame lines that a run needs in a draw band for its value to count towards
/// a verdict. A frame line is a mean over about five seconds, so fewer than
/// this is a median of one or two such means, which is not a measurement of the
/// band.
pub const MIN_FRAMES_PER_BAND: usize = 3;

/// The name of the metric of peak private bytes.
pub const METRIC_PRIVATE: &str = "private MB, peak (private bytes only)";
/// The name of the metric of peak working set.
pub const METRIC_WORKING_SET: &str = "working set MB, peak";
/// The name of the metric of peak system commit.
pub const METRIC_COMMIT: &str = "system commit MB, peak";
/// The name of the metric of peak system commit above the pre-launch charge.
pub const METRIC_COMMIT_DELTA: &str = "system commit above pre-launch MB, peak";
/// The name of the metric of the whole adapter's dedicated video memory.
pub const METRIC_ADAPTER_VRAM: &str = "adapter-wide dedicated VRAM, MB — not per process, median";
/// The name of the metric of the process's own dedicated video memory.
pub const METRIC_PROCESS_VRAM: &str = "process dedicated VRAM, MB, median";
/// The name of the metric of room lines over the budget on the same line.
pub const METRIC_OVER_BUDGET: &str = "over-budget share of room lines";
/// The name of the metric of textures waiting.
pub const METRIC_TEXTURES: &str = "textures waiting, median";
/// The name of the metric of dropped draws.
pub const METRIC_DROPPED: &str = "dropped draws per frame, median";

/// Which side of a comparison did better on a metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Side A has the lower values, and the ranges do not overlap.
    ABetter,
    /// Side B has the lower values, and the ranges do not overlap.
    BBetter,
    /// The ranges of the two sides overlap.
    NoDifference,
    /// A side has fewer than [`MIN_RUNS_PER_SIDE`] complete runs with a value
    /// that counts.
    Insufficient,
}

/// The comparison of one metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricComparison {
    /// Name of the metric, for example `working set MB, peak`.
    pub metric: String,
    /// Median over side A's per-run values; `None` if A has no value.
    pub a_median: Option<f64>,
    /// Median over side B's per-run values; `None` if B has no value.
    pub b_median: Option<f64>,
    /// Lowest and highest of side A's per-run values.
    pub a_range: Option<(f64, f64)>,
    /// Lowest and highest of side B's per-run values.
    pub b_range: Option<(f64, f64)>,
    /// For a metric made of frame lines: how many frame lines each of side
    /// A's per-run values is the median of, in the order of the runs. `None`
    /// for the other metrics.
    #[serde(default)]
    pub a_samples: Option<Vec<usize>>,
    /// Like `a_samples`, for side B.
    #[serde(default)]
    pub b_samples: Option<Vec<usize>>,
    /// The verdict.
    pub verdict: Verdict,
}

/// One run's value of a metric, and how many frame lines it rests on (for a
/// metric made of frame lines).
type Value = (f64, Option<usize>);

/// Compares side `a` with side `b` on every metric, in a fixed order: the
/// frame time of each draw-count band, then peak private bytes, peak working
/// set, peak system commit and its rise above the pre-launch charge, the
/// adapter-wide video memory, the process's own video memory, the share of room
/// lines over the budget, the median of textures waiting and the median of
/// dropped draws.
pub fn compare(a: &[RunSummary], b: &[RunSummary]) -> Vec<MetricComparison> {
    let mut all: Vec<MetricComparison> = Band::ALL
        .into_iter()
        .map(|band| {
            let name = format!("frame ms, {}", band.label());
            compare_metric(name, a, b, |run| {
                run.frame_ms_median_by_band
                    .get(&band)
                    .map(|&(ms, lines)| (ms, Some(lines)))
            })
        })
        .collect();
    let mut plain = |name: &str, value_of: &dyn Fn(&RunSummary) -> Option<f64>| {
        all.push(compare_metric(name.to_owned(), a, b, |run| {
            value_of(run).map(|value| (value, None))
        }));
    };
    plain(METRIC_PRIVATE, &|run| {
        run.private_mb_peak.map(|mb| mb as f64)
    });
    plain(METRIC_WORKING_SET, &|run| {
        run.working_set_mb_peak.map(|mb| mb as f64)
    });
    plain(METRIC_COMMIT, &|run| {
        run.commit_used_mb_peak.map(|mb| mb as f64)
    });
    plain(METRIC_COMMIT_DELTA, &|run| {
        run.commit_delta_mb_peak.map(|mb| mb as f64)
    });
    plain(METRIC_ADAPTER_VRAM, &|run| {
        run.vram_in_use_mb_median.map(f64::from)
    });
    plain(METRIC_PROCESS_VRAM, &|run| {
        run.process_vram_mb_median.map(f64::from)
    });
    plain(METRIC_OVER_BUDGET, &|run| run.over_budget_share);
    plain(METRIC_TEXTURES, &|run| {
        run.textures_waiting_median.map(f64::from)
    });
    plain(METRIC_DROPPED, &|run| run.dropped_median);
    all
}

fn compare_metric(
    metric: String,
    a: &[RunSummary],
    b: &[RunSummary],
    value_of: impl Fn(&RunSummary) -> Option<Value>,
) -> MetricComparison {
    let a_runs = run_values(a, &value_of);
    let b_runs = run_values(b, &value_of);
    // What is shown: every complete run that has the metric.
    let (a_shown, b_shown) = (numbers(&a_runs), numbers(&b_runs));
    // What the verdict rests on: the runs whose value is made of enough lines.
    let (a_counted, b_counted) = (counted(&a_runs), counted(&b_runs));
    let verdict = if a_counted.len() < MIN_RUNS_PER_SIDE || b_counted.len() < MIN_RUNS_PER_SIDE {
        Verdict::Insufficient
    } else {
        match (
            median(&a_counted),
            median(&b_counted),
            range(&a_counted),
            range(&b_counted),
        ) {
            (Some(a_med), Some(b_med), Some((a_lo, a_hi)), Some((b_lo, b_hi))) => {
                if a_lo <= b_hi && b_lo <= a_hi {
                    Verdict::NoDifference
                } else if a_med < b_med {
                    Verdict::ABetter
                } else {
                    Verdict::BBetter
                }
            }
            _ => Verdict::Insufficient,
        }
    };
    MetricComparison {
        metric,
        a_median: median(&a_shown),
        b_median: median(&b_shown),
        a_range: range(&a_shown),
        b_range: range(&b_shown),
        a_samples: samples(&a_runs),
        b_samples: samples(&b_runs),
        verdict,
    }
}

/// The per-run values of one side: one for each complete run that has the
/// metric. A non-finite value is dropped, so no result can be `NaN`.
fn run_values(runs: &[RunSummary], value_of: &impl Fn(&RunSummary) -> Option<Value>) -> Vec<Value> {
    runs.iter()
        .filter(|run| run.complete)
        .filter_map(value_of)
        .filter(|(value, _)| value.is_finite())
        .collect()
}

fn numbers(values: &[Value]) -> Vec<f64> {
    values.iter().map(|&(value, _)| value).collect()
}

/// The values that count towards a verdict: those that do not rest on a count
/// of frame lines, and those that rest on at least [`MIN_FRAMES_PER_BAND`].
fn counted(values: &[Value]) -> Vec<f64> {
    values
        .iter()
        .filter(|&&(_, lines)| lines.is_none_or(|lines| lines >= MIN_FRAMES_PER_BAND))
        .map(|&(value, _)| value)
        .collect()
}

/// The frame-line counts of the runs, if the metric is made of frame lines.
fn samples(values: &[Value]) -> Option<Vec<usize>> {
    values
        .iter()
        .map(|&(_, lines)| lines)
        .collect::<Option<Vec<usize>>>()
        .filter(|counts| !counts.is_empty())
}

/// The lowest and highest of `values`; `None` if there are none.
fn range(values: &[f64]) -> Option<(f64, f64)> {
    let lowest = values.iter().copied().min_by(f64::total_cmp)?;
    let highest = values.iter().copied().max_by(f64::total_cmp)?;
    Some((lowest, highest))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A complete run whose every metric is derived from `ms`, with 100 frame
    /// lines in every band.
    fn full_run(ms: f64) -> RunSummary {
        run_with_lines(ms, 100)
    }

    fn run_with_lines(ms: f64, lines: usize) -> RunSummary {
        RunSummary {
            label: format!("run-{ms}"),
            layer: "none".into(),
            route: "cell".into(),
            complete: true,
            end_reason: Some("route finished".into()),
            frame_ms_median_by_band: Band::ALL
                .into_iter()
                .map(|band| (band, (ms, lines)))
                .collect(),
            private_mb_peak: Some(ms as u64 * 10),
            working_set_mb_peak: Some(ms as u64 * 11),
            commit_used_mb_peak: Some(ms as u64 * 12),
            commit_delta_mb_peak: Some(ms as u64 * 13),
            vram_in_use_mb_median: Some(ms as u32 * 10),
            process_vram_mb_median: Some(ms as u32 * 9),
            over_budget_share: Some(ms / 1000.0),
            textures_waiting_median: Some(ms as u32),
            dropped_median: Some(ms / 2.0),
            ..RunSummary::default()
        }
    }

    fn incomplete(mut run: RunSummary) -> RunSummary {
        run.complete = false;
        run
    }

    fn runs(values: &[f64]) -> Vec<RunSummary> {
        values.iter().copied().map(full_run).collect()
    }

    fn only_band(ms: f64, band: Band) -> RunSummary {
        RunSummary {
            frame_ms_median_by_band: BTreeMap::from([(band, (ms, 100))]),
            ..full_run(ms)
        }
    }

    fn metric<'a>(all: &'a [MetricComparison], name: &str) -> &'a MetricComparison {
        all.iter()
            .find(|m| m.metric == name)
            .unwrap_or_else(|| panic!("no metric named {name:?}"))
    }

    const BAND_4_5_TO_6_5K: &str = "frame ms, 4.5–6.5k draws";

    fn assert_no_nan(all: &[MetricComparison]) {
        for m in all {
            let numbers = [m.a_median, m.b_median]
                .into_iter()
                .flatten()
                .chain(m.a_range.into_iter().flat_map(|(lo, hi)| [lo, hi]))
                .chain(m.b_range.into_iter().flat_map(|(lo, hi)| [lo, hi]));
            for n in numbers {
                assert!(n.is_finite(), "{}: {n}", m.metric);
            }
        }
    }

    #[test]
    fn compare_needs_two_complete_runs_per_side() {
        assert_eq!(MIN_RUNS_PER_SIDE, 2);
        // One run on a side is not enough, whatever the other side has.
        let all = compare(&runs(&[78.0]), &runs(&[60.0, 62.0]));
        assert_eq!(all.len(), 14);
        assert!(all.iter().all(|m| m.verdict == Verdict::Insufficient));
        assert_no_nan(&all);
        let all = compare(&runs(&[78.0, 80.0]), &runs(&[60.0]));
        assert!(all.iter().all(|m| m.verdict == Verdict::Insufficient));

        // Two runs a side do reach a verdict, and so do three.
        let all = compare(&runs(&[78.0, 80.0]), &runs(&[60.0, 62.0]));
        assert!(all.iter().all(|m| m.verdict == Verdict::BBetter));
        let all = compare(&runs(&[78.0, 80.0, 84.0]), &runs(&[60.0, 62.0, 65.0]));
        assert!(all.iter().all(|m| m.verdict == Verdict::BBetter));
    }

    #[test]
    fn a_band_with_too_few_frame_lines_gives_no_verdict_and_loses_no_number() {
        assert_eq!(MIN_FRAMES_PER_BAND, 3);
        // Two runs a side, each with two frame lines in the band: four means
        // of five seconds are not a measurement of the band.
        let few = |ms: f64| run_with_lines(ms, 2);
        let all = compare(&[few(78.0), few(80.0)], &[few(60.0), few(62.0)]);
        let band = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(band.verdict, Verdict::Insufficient);
        // The numbers are all still there, and so are the counts.
        assert_eq!(band.a_median, Some(79.0));
        assert_eq!(band.a_range, Some((78.0, 80.0)));
        assert_eq!(band.b_median, Some(61.0));
        assert_eq!(band.b_range, Some((60.0, 62.0)));
        assert_eq!(band.a_samples, Some(vec![2, 2]));
        assert_eq!(band.b_samples, Some(vec![2, 2]));
        // The metrics that are not made of frame lines are not affected.
        let working_set = metric(&all, METRIC_WORKING_SET);
        assert_eq!(working_set.verdict, Verdict::BBetter);
        assert_eq!(working_set.a_samples, None);
    }

    #[test]
    fn three_frame_lines_a_run_are_enough_for_a_verdict() {
        let lines = |ms: f64| run_with_lines(ms, MIN_FRAMES_PER_BAND);
        let all = compare(&[lines(78.0), lines(80.0)], &[lines(60.0), lines(62.0)]);
        let band = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(band.verdict, Verdict::BBetter);
        assert_eq!(band.a_samples, Some(vec![3, 3]));
    }

    #[test]
    fn a_thin_run_is_shown_but_does_not_count_towards_the_verdict() {
        // Side A: two runs with enough lines and a third with one line. Side B
        // has two good runs. The verdict rests on the four good runs; the cell
        // still shows the thin one.
        let a = vec![
            run_with_lines(78.0, 25),
            run_with_lines(80.0, 24),
            run_with_lines(500.0, 1),
        ];
        let b = vec![run_with_lines(60.0, 25), run_with_lines(62.0, 24)];
        let all = compare(&a, &b);
        let band = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(band.verdict, Verdict::BBetter);
        assert_eq!(band.a_range, Some((78.0, 500.0)));
        assert_eq!(band.a_samples, Some(vec![25, 24, 1]));
        // With only one good run on A, no verdict.
        let a = vec![run_with_lines(78.0, 25), run_with_lines(500.0, 1)];
        let all = compare(&a, &b);
        assert_eq!(
            metric(&all, BAND_4_5_TO_6_5K).verdict,
            Verdict::Insufficient
        );
    }

    #[test]
    fn compare_two_runs_a_side_with_overlapping_ranges_are_no_difference() {
        let all = compare(&runs(&[78.0, 84.0]), &runs(&[80.0, 90.0]));
        assert!(all.iter().all(|m| m.verdict == Verdict::NoDifference));
    }

    #[test]
    fn compare_excludes_incomplete_runs() {
        let mut a = runs(&[78.0, 80.0, 84.0]);
        a.push(incomplete(full_run(500.0)));
        let mut b = runs(&[60.0, 62.0, 65.0]);
        b.push(incomplete(full_run(1.0)));
        let all = compare(&a, &b);
        let m = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(m.a_median, Some(80.0));
        assert_eq!(m.a_range, Some((78.0, 84.0)));
        assert_eq!(m.b_median, Some(62.0));
        assert_eq!(m.b_range, Some((60.0, 65.0)));
        assert_eq!(m.a_samples, Some(vec![100, 100, 100]));
        assert_eq!(m.verdict, Verdict::BBetter);
    }

    #[test]
    fn compare_no_difference_when_ranges_overlap() {
        let all = compare(&runs(&[78.0, 80.0, 84.0]), &runs(&[79.0, 81.0, 83.0]));
        let m = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(m.verdict, Verdict::NoDifference);
        assert_eq!(m.a_median, Some(80.0));
        assert_eq!(m.b_median, Some(81.0));
    }

    #[test]
    fn compare_b_better_when_ranges_disjoint() {
        let all = compare(&runs(&[78.0, 80.0, 84.0]), &runs(&[60.0, 62.0, 65.0]));
        assert_eq!(metric(&all, BAND_4_5_TO_6_5K).verdict, Verdict::BBetter);
    }

    #[test]
    fn compare_band_missing_on_one_side_is_insufficient() {
        let a = vec![
            only_band(78.0, Band::D4_5to6_5k),
            only_band(80.0, Band::D4_5to6_5k),
            only_band(84.0, Band::D4_5to6_5k),
        ];
        let b = vec![
            only_band(60.0, Band::D1to3k),
            only_band(62.0, Band::D1to3k),
            only_band(65.0, Band::D1to3k),
        ];
        let all = compare(&a, &b);
        let m = metric(&all, BAND_4_5_TO_6_5K);
        assert_eq!(m.verdict, Verdict::Insufficient);
        assert_eq!(m.a_median, Some(80.0));
        assert_eq!(m.b_median, None);
        assert_eq!(m.b_range, None);
        assert_eq!(m.b_samples, None);
        assert_no_nan(&all);
    }

    // Beyond the brief: names, order, symmetry and the edges of the rule.

    #[test]
    fn compare_reports_the_fourteen_metrics_in_order_with_their_names() {
        let names: Vec<String> = compare(&runs(&[1.0]), &runs(&[1.0]))
            .into_iter()
            .map(|m| m.metric)
            .collect();
        assert_eq!(
            names,
            [
                "frame ms, 1–3k draws",
                "frame ms, 3–4.5k draws",
                "frame ms, 4.5–6.5k draws",
                "frame ms, 6.5–9k draws",
                "frame ms, 9k+ draws",
                "private MB, peak (private bytes only)",
                "working set MB, peak",
                "system commit MB, peak",
                "system commit above pre-launch MB, peak",
                "adapter-wide dedicated VRAM, MB — not per process, median",
                "process dedicated VRAM, MB, median",
                "over-budget share of room lines",
                "textures waiting, median",
                "dropped draws per frame, median",
            ]
        );
    }

    #[test]
    fn compare_a_better_when_ranges_disjoint() {
        let all = compare(&runs(&[60.0, 62.0, 65.0]), &runs(&[78.0, 80.0, 84.0]));
        assert!(all.iter().all(|m| m.verdict == Verdict::ABetter));
    }

    #[test]
    fn compare_ranges_that_only_touch_are_no_difference() {
        let all = compare(&runs(&[60.0, 62.0, 70.0]), &runs(&[70.0, 75.0, 80.0]));
        assert_eq!(
            metric(&all, BAND_4_5_TO_6_5K).verdict,
            Verdict::NoDifference
        );
    }

    #[test]
    fn compare_a_range_inside_the_other_is_no_difference() {
        let all = compare(&runs(&[50.0, 80.0, 120.0]), &runs(&[79.0, 81.0, 82.0]));
        assert_eq!(
            metric(&all, BAND_4_5_TO_6_5K).verdict,
            Verdict::NoDifference
        );
    }

    #[test]
    fn compare_median_of_an_even_number_of_runs_is_the_mean_of_the_middle_two() {
        let all = compare(&runs(&[70.0, 80.0, 90.0, 100.0]), &runs(&[1.0, 2.0, 3.0]));
        assert_eq!(metric(&all, BAND_4_5_TO_6_5K).a_median, Some(85.0));
    }

    #[test]
    fn compare_a_complete_run_without_the_value_does_not_count() {
        let mut a = runs(&[78.0, 80.0]);
        a[0].private_mb_peak = None;
        let all = compare(&a, &runs(&[60.0, 62.0, 65.0]));
        assert_eq!(metric(&all, METRIC_PRIVATE).verdict, Verdict::Insufficient);
        assert_eq!(metric(&all, BAND_4_5_TO_6_5K).verdict, Verdict::BBetter);
    }

    #[test]
    fn compare_of_nothing_is_insufficient_everywhere_without_numbers() {
        let all = compare(&[], &[]);
        assert_eq!(all.len(), 14);
        for m in &all {
            assert_eq!(m.verdict, Verdict::Insufficient);
            assert_eq!(
                (m.a_median, m.b_median, m.a_range, m.b_range),
                (None, None, None, None)
            );
            assert_eq!((m.a_samples.as_ref(), m.b_samples.as_ref()), (None, None));
        }
    }

    #[test]
    fn compare_ignores_a_non_finite_value_instead_of_poisoning_the_result() {
        let mut a = runs(&[78.0, 80.0]);
        a[0].over_budget_share = Some(f64::NAN);
        let all = compare(&a, &runs(&[60.0, 62.0, 65.0]));
        assert_no_nan(&all);
        assert_eq!(
            metric(&all, METRIC_OVER_BUDGET).verdict,
            Verdict::Insufficient
        );
    }

    #[test]
    fn compare_every_metric_uses_its_own_values() {
        let all = compare(&runs(&[78.0, 80.0, 84.0]), &runs(&[60.0, 62.0, 65.0]));
        assert_eq!(metric(&all, METRIC_PRIVATE).a_median, Some(800.0));
        assert_eq!(metric(&all, METRIC_WORKING_SET).a_median, Some(880.0));
        assert_eq!(metric(&all, METRIC_COMMIT).b_median, Some(744.0));
        assert_eq!(
            metric(&all, METRIC_COMMIT_DELTA).a_range,
            Some((1014.0, 1092.0))
        );
        assert_eq!(metric(&all, METRIC_ADAPTER_VRAM).b_median, Some(620.0));
        assert_eq!(metric(&all, METRIC_PROCESS_VRAM).b_median, Some(558.0));
        assert_eq!(
            metric(&all, METRIC_OVER_BUDGET).a_range,
            Some((0.078, 0.084))
        );
        assert_eq!(metric(&all, METRIC_TEXTURES).b_range, Some((60.0, 65.0)));
        assert_eq!(metric(&all, METRIC_DROPPED).a_median, Some(40.0));
    }

    #[test]
    fn a_metric_that_old_run_files_lack_is_insufficient_not_zero() {
        let mut a = runs(&[78.0, 80.0]);
        let mut b = runs(&[60.0, 62.0]);
        for run in a.iter_mut().chain(b.iter_mut()) {
            run.working_set_mb_peak = None;
            run.process_vram_mb_median = None;
        }
        let all = compare(&a, &b);
        assert_eq!(
            metric(&all, METRIC_WORKING_SET).verdict,
            Verdict::Insufficient
        );
        assert_eq!(metric(&all, METRIC_PROCESS_VRAM).a_median, None);
    }

    #[test]
    fn comparisons_survive_a_json_round_trip() {
        let all = compare(&runs(&[78.0, 80.0, 84.0]), &runs(&[60.0, 62.0, 65.0]));
        let json = serde_json::to_string(&all).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<MetricComparison>>(&json).unwrap(),
            all
        );
        // A comparison saved before the counts existed still loads.
        let old = r#"{"metric":"m","a_median":null,"b_median":null,"a_range":null,"b_range":null,"verdict":"Insufficient"}"#;
        let old: MetricComparison = serde_json::from_str(old).unwrap();
        assert_eq!((old.a_samples, old.b_samples), (None, None));
    }
}
