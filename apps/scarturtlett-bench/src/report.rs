//! `scarturtlett-bench report`: reads folders of recorded runs and prints Markdown.
//!
//! Three things can be asked, one at a time:
//!
//! - `--a <DIR> --b <DIR>`: compare two sets of runs. The command reads every
//!   `*.jsonl` file directly inside each folder (not in sub-folders),
//!   summarises each run and hands the two sets to [`scarturtlett_metrics::compare`].
//!   [`render`] only formats what `compare` returns, so the rows come in the
//!   order `compare` gives them. A side that mixes layers or routes is refused
//!   (unless `--allow-mixed`), and a comparison of two different routes carries
//!   a warning line.
//! - `--runs <DIR>`: one row per run file of a folder, with every figure that a
//!   baseline page quotes, including the pipelines being made and whether the
//!   run was warm.
//! - `--check-warm <DIR>`: applies the warm-cache criterion of
//!   `docs/perf/method.md` to the warm-up runs of a folder.
//!
//! Exit codes: 0 when the report was printed (and, for `--check-warm`, the cache
//! is warm), 1 for a folder or a run file that cannot be read, a bad command line
//! or a side that mixes layers or routes, 3 for `--check-warm` when the cache is
//! not warm yet. A folder with no run files is not an error: a comparison of it
//! gives a report in which every verdict is `insufficient data`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{ArgGroup, Args};
use scarturtlett_metrics::{
    Band, MIN_FRAMES_PER_BAND, MetricComparison, RunSummary, SummaryOptions, Verdict, compare,
    read_run, summarize_with,
};

/// What is printed for a value that is missing.
const MISSING: &str = "–";

/// The warm-up runs after which a cache that is still not warm is given up on.
pub const MAX_WARMUPS: usize = 3;

/// The exit code of `--check-warm` when the cache is not warm.
const EXIT_NOT_WARM: u8 = 3;

/// Arguments of `scarturtlett-bench report`.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("mode")
        .required(true)
        .multiple(false)
        .args(["a", "runs", "check_warm"])
))]
pub struct ReportArgs {
    /// Folder with the run files (`*.jsonl`) of side A. Needs `--b`.
    #[arg(long, value_name = "DIR", requires = "b")]
    pub a: Option<PathBuf>,
    /// Folder with the run files (`*.jsonl`) of side B. Needs `--a`.
    #[arg(long, value_name = "DIR", requires = "a")]
    pub b: Option<PathBuf>,
    /// Name of side A in the heading. Defaults to the name of its folder.
    #[arg(long, value_name = "X", requires = "a")]
    pub a_name: Option<String>,
    /// Name of side B in the heading. Defaults to the name of its folder.
    #[arg(long, value_name = "Y", requires = "b")]
    pub b_name: Option<String>,
    /// Compare even if a side mixes layers or routes (the report then says so
    /// in a warning line, and the runs are pooled).
    #[arg(long, requires = "a")]
    pub allow_mixed: bool,
    /// Print one row per run file of this folder, with every figure of the run.
    #[arg(long, value_name = "DIR")]
    pub runs: Option<PathBuf>,
    /// With `--runs`: the video memory budget of the adapter, in MiB, for the
    /// share of adapter-wide samples above it.
    #[arg(long, value_name = "MB", requires = "runs")]
    pub vram_budget_mb: Option<u32>,
    /// Apply the warm-cache criterion to the warm-up runs in this folder (in
    /// file name order) and say whether the cache is warm.
    #[arg(long, value_name = "DIR")]
    pub check_warm: Option<PathBuf>,
}

/// What a command printed and how it ends.
struct Output {
    text: String,
    code: u8,
}

/// Runs the command and returns the process exit code.
pub fn run(args: ReportArgs) -> ExitCode {
    match execute(&args) {
        Ok(output) => {
            print!("{}", output.text);
            ExitCode::from(output.code)
        }
        Err(error) => {
            eprintln!("scarturtlett-bench report: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn execute(args: &ReportArgs) -> anyhow::Result<Output> {
    if let Some(dir) = &args.runs {
        let options = SummaryOptions {
            vram_budget_mb: args.vram_budget_mb,
        };
        let runs = load_runs(dir, options)?;
        return Ok(Output {
            text: render_runs(&runs),
            code: 0,
        });
    }
    if let Some(dir) = &args.check_warm {
        let runs = load_runs(dir, SummaryOptions::default())?;
        let check = check_warm(&runs);
        return Ok(Output {
            code: if check.warm_at.is_some() {
                0
            } else {
                EXIT_NOT_WARM
            },
            text: check.render(),
        });
    }
    let (Some(a_dir), Some(b_dir)) = (&args.a, &args.b) else {
        bail!("give --a and --b, or --runs, or --check-warm");
    };
    let a = load_runs(a_dir, SummaryOptions::default())?;
    let b = load_runs(b_dir, SummaryOptions::default())?;
    for (path, summary) in a.iter().chain(&b) {
        if !summary.complete {
            eprintln!(
                "scarturtlett-bench report: leaving out {}: {}",
                path.display(),
                exclusion_reason(summary)
            );
        }
    }
    let a: Vec<RunSummary> = a.into_iter().map(|(_, summary)| summary).collect();
    let b: Vec<RunSummary> = b.into_iter().map(|(_, summary)| summary).collect();
    let a_name = side_name(args.a_name.as_deref(), a_dir, "A");
    let b_name = side_name(args.b_name.as_deref(), b_dir, "B");
    if !args.allow_mixed {
        for (side, name, runs) in [("A", &a_name, &a), ("B", &b_name, &b)] {
            let pairs = layer_route_pairs(runs);
            if pairs.len() > 1 {
                bail!(
                    "side {side} ({name}) mixes runs of different layers or routes: {}; \
                     compare one layer and route at a time, or pass --allow-mixed",
                    pairs_text(&pairs)
                );
            }
        }
    }
    Ok(Output {
        text: render(&a_name, &b_name, &a, &b, &compare(&a, &b)),
        code: 0,
    })
}

/// The name given on the command line, else the name of the folder, else
/// `fallback` for a path that has no name (such as `.`).
fn side_name(given: Option<&str>, dir: &Path, fallback: &str) -> String {
    given
        .map(str::to_owned)
        .or_else(|| Some(dir.file_name()?.to_str()?.to_owned()))
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| fallback.to_owned())
}

/// The summary of every `*.jsonl` file in `dir`, in file name order, each with
/// its path.
fn load_runs(dir: &Path, options: SummaryOptions) -> anyhow::Result<Vec<(PathBuf, RunSummary)>> {
    let entries = fs::read_dir(dir)
        .with_context(|| format!("cannot read the run folder {}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| format!("cannot list the run folder {}", dir.display()))?
            .path();
        let is_run_file = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"));
        if is_run_file && path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let summary = summarize_with(&read_run(&path)?, options);
            Ok((path, summary))
        })
        .collect()
}

/// The distinct `(layer, route)` pairs of the complete runs, sorted. A run
/// whose header lacks either is `(none)` for it.
fn layer_route_pairs(runs: &[RunSummary]) -> Vec<(String, String)> {
    let named = |text: &str| {
        if text.is_empty() {
            "(none)".to_owned()
        } else {
            text.to_owned()
        }
    };
    let mut pairs: Vec<(String, String)> = runs
        .iter()
        .filter(|run| run.complete)
        .map(|run| (named(&run.layer), named(&run.route)))
        .collect();
    pairs.sort();
    pairs.dedup();
    pairs
}

fn pairs_text(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(layer, route)| format!("{layer}/{route}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The warnings that go under the run counts: a side that mixes layers or
/// routes (only reachable with `--allow-mixed`), and two sides with different
/// routes. Empty if there is nothing to warn about.
fn warnings(a: &[RunSummary], b: &[RunSummary]) -> Vec<String> {
    let (a_pairs, b_pairs) = (layer_route_pairs(a), layer_route_pairs(b));
    let mut lines = Vec::new();
    for (side, pairs) in [("A", &a_pairs), ("B", &b_pairs)] {
        if pairs.len() > 1 {
            lines.push(format!(
                "**Side {side} mixes layers or routes ({}): its runs are pooled.**",
                pairs_text(pairs)
            ));
        }
    }
    let routes = |pairs: &[(String, String)]| {
        let mut routes: Vec<&str> = pairs.iter().map(|(_, route)| route.as_str()).collect();
        routes.dedup();
        routes.join("/")
    };
    let (a_routes, b_routes) = (routes(&a_pairs), routes(&b_pairs));
    if !a_pairs.is_empty() && !b_pairs.is_empty() && a_routes != b_routes {
        lines.push(format!(
            "**Routes differ (A: {a_routes}, B: {b_routes}): frame-time rows are indicative only.**"
        ));
    }
    lines
}

/// Renders the comparison of side A and side B as Markdown: a heading, a line
/// that counts the runs, the warnings, and one table row per metric in `cmp`.
///
/// `a` and `b` are all the runs of each side, complete or not, and are used
/// only for the run counts and the warnings; the numbers come from `cmp`.
pub fn render(
    a_name: &str,
    b_name: &str,
    a: &[RunSummary],
    b: &[RunSummary],
    cmp: &[MetricComparison],
) -> String {
    let mut out = format!(
        "## {a_name} vs {b_name}\n\nRuns: {} · {}\n\n",
        runs_text("A", a),
        runs_text("B", b)
    );
    for line in warnings(a, b) {
        out.push_str(&line);
        out.push_str("\n\n");
    }
    out.push_str("| Metric | A median (min–max) | B median (min–max) | Verdict |\n");
    out.push_str("|---|---|---|---|\n");
    for metric in cmp {
        let unit = Unit::of(&metric.metric);
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            metric.metric.replace('|', "\\|"),
            cell(
                metric.a_median,
                metric.a_range,
                unit,
                metric.a_samples.as_deref()
            ),
            cell(
                metric.b_median,
                metric.b_range,
                unit,
                metric.b_samples.as_deref()
            ),
            verdict_text(metric.verdict)
        ));
    }
    out.push_str(&format!(
        "\n`n=` is the number of frame lines behind each run's band value, one number per \
         run. A run with fewer than {MIN_FRAMES_PER_BAND} lines in a band is shown but does \
         not count towards its verdict.\n"
    ));
    out
}

/// `A 3 complete (1 excluded: process exited early)`.
///
/// Each distinct reason is listed once, in alphabetical order, with `×n` after
/// it when more than one run has it.
fn runs_text(side: &str, runs: &[RunSummary]) -> String {
    let complete = runs.iter().filter(|run| run.complete).count();
    let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
    for run in runs.iter().filter(|run| !run.complete) {
        *reasons.entry(exclusion_reason(run)).or_default() += 1;
    }
    let mut text = format!("{side} {complete} complete");
    if !reasons.is_empty() {
        let excluded: usize = reasons.values().sum();
        let list: Vec<String> = reasons
            .into_iter()
            .map(|(reason, count)| match count {
                1 => reason,
                _ => format!("{reason} ×{count}"),
            })
            .collect();
        text.push_str(&format!(" ({excluded} excluded: {})", list.join(", ")));
    }
    text
}

/// Why `run` is left out of the comparison, in words.
fn exclusion_reason(run: &RunSummary) -> String {
    match run.end_reason.as_deref().map(str::trim) {
        None => "no end record".to_owned(),
        Some("") => "no reason recorded".to_owned(),
        Some(reason) => reason.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

fn verdict_text(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::ABetter => "A better",
        Verdict::BBetter => "B better",
        Verdict::NoDifference => "no difference",
        Verdict::Insufficient => "insufficient data",
    }
}

/// How the numbers of a metric are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// Milliseconds, one decimal.
    Millis,
    /// A share from 0 to 1, written as a percentage with one decimal.
    Share,
    /// A count that can be fractional (a median of whole numbers), one decimal.
    Count,
    /// Mebibytes or a count, as a whole number.
    Whole,
}

impl Unit {
    /// The unit of the metric that `scarturtlett_metrics::compare` calls `metric`.
    fn of(metric: &str) -> Unit {
        if metric.starts_with("frame ms") {
            Unit::Millis
        } else if metric.contains("share") {
            Unit::Share
        } else if metric.starts_with("dropped draws") {
            Unit::Count
        } else {
            Unit::Whole
        }
    }

    fn format(self, value: f64) -> String {
        match self {
            Unit::Millis | Unit::Count => format!("{value:.1}"),
            Unit::Share => format!("{:.1}%", value * 100.0),
            Unit::Whole => format!("{:.0}", value.round()),
        }
    }
}

/// `80.0 (78.0–84.0) n=25+24`. Without a usable median the cell is a dash;
/// without a usable range it is the median alone. A value that is not a finite
/// number counts as missing, so no cell ever shows `NaN`. `samples` are the
/// frame-line counts of the runs, joined by `+`.
fn cell(
    median: Option<f64>,
    range: Option<(f64, f64)>,
    unit: Unit,
    samples: Option<&[usize]>,
) -> String {
    let Some(median) = median.filter(|value| value.is_finite()) else {
        return MISSING.to_owned();
    };
    let mut text = match range.filter(|(lowest, highest)| lowest.is_finite() && highest.is_finite())
    {
        Some((lowest, highest)) => format!(
            "{} ({}–{})",
            unit.format(median),
            unit.format(lowest),
            unit.format(highest)
        ),
        None => unit.format(median),
    };
    if let Some(counts) = samples.filter(|counts| !counts.is_empty()) {
        let counts: Vec<String> = counts.iter().map(usize::to_string).collect();
        text.push_str(&format!(" n={}", counts.join("+")));
    }
    text
}

// ---- --runs: one row per run ----

/// The name of a run in a table: its label, else its file name.
fn run_name(path: &Path, summary: &RunSummary) -> String {
    if summary.label.trim().is_empty() {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("?")
            .to_owned()
    } else {
        summary.label.clone()
    }
}

/// A number that may have a fraction: whole numbers without a decimal.
fn number(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

fn or_dash<T>(value: Option<T>, show: impl Fn(T) -> String) -> String {
    value.map_or_else(|| MISSING.to_owned(), show)
}

/// `yes` when the run's pipeline cache was warm: the median of the pipelines
/// being made after the scene started is 0.
fn warm_text(run: &RunSummary) -> &'static str {
    match run.being_made_median {
        Some(0.0) => "yes",
        Some(_) => "no",
        None => MISSING,
    }
}

/// The table of a folder: one row per run file, complete or not.
fn render_runs(runs: &[(PathBuf, RunSummary)]) -> String {
    let mut out = String::from(
        "| Run | Result | Route | Scene starts at (s) | Frame lines | Lines per band \
         (1–3k / 3–4.5k / 4.5–6.5k / 6.5–9k / 9k+) | being_made median / max | Warm | Frame ms, \
         median of all | Private MB, peak (private bytes only) | Working set MB, peak | \
         Commit used / limit at scene start (MB) | System commit MB, peak | Commit above \
         pre-launch MB, peak | Commit headroom MB, min | Free RAM MB, min | Adapter-wide \
         dedicated VRAM MB, median (not per process) | Adapter samples above budget | \
         Process dedicated VRAM MB, median / peak | GPU util %, median | Dropped draws per \
         frame, median | Room lines over budget / saying no room | Textures waiting, median |\n",
    );
    out.push_str(&format!("|{}\n", "---|".repeat(23)));
    for (path, run) in runs {
        let result = if run.complete {
            "complete".to_owned()
        } else {
            format!("incomplete: {}", exclusion_reason(run))
        };
        let per_band: Vec<String> = Band::ALL
            .iter()
            .map(|band| {
                run.frame_ms_median_by_band
                    .get(band)
                    .map_or(0, |&(_, lines)| lines)
                    .to_string()
            })
            .collect();
        let shares = match (run.over_budget_share, run.no_room_share) {
            (None, None) => MISSING.to_owned(),
            (over, none) => format!(
                "{} / {}",
                or_dash(over, |share| format!("{:.1}%", share * 100.0)),
                or_dash(none, |share| format!("{:.1}%", share * 100.0))
            ),
        };
        let cells = [
            run_name(path, run),
            result,
            if run.route.is_empty() {
                MISSING.to_owned()
            } else {
                run.route.clone()
            },
            or_dash(run.scene_start_s, |s| format!("{s:.1}")),
            run.frame_lines.to_string(),
            per_band.join(" / "),
            match (run.being_made_median, run.being_made_max) {
                (Some(median), Some(max)) => format!("{} / {max}", number(median)),
                _ => MISSING.to_owned(),
            },
            warm_text(run).to_owned(),
            or_dash(run.frame_ms_median, |ms| format!("{ms:.1}")),
            or_dash(run.private_mb_peak, |mb| mb.to_string()),
            or_dash(run.working_set_mb_peak, |mb| mb.to_string()),
            or_dash(run.commit_at_start_mb, |(used, limit)| {
                format!("{used} / {limit}")
            }),
            or_dash(run.commit_used_mb_peak, |mb| mb.to_string()),
            or_dash(run.commit_delta_mb_peak, |mb| mb.to_string()),
            or_dash(run.commit_headroom_mb_min, |mb| mb.to_string()),
            or_dash(run.avail_phys_mb_min, |mb| mb.to_string()),
            or_dash(run.vram_in_use_mb_median, |mb| mb.to_string()),
            or_dash(run.vram_over_budget_share, |share| {
                format!("{:.1}%", share * 100.0)
            }),
            match (run.process_vram_mb_median, run.process_vram_mb_peak) {
                (Some(median), Some(peak)) => format!("{median} / {peak}"),
                _ => MISSING.to_owned(),
            },
            or_dash(run.gpu_util_pct_median, |pct| pct.to_string()),
            or_dash(run.dropped_median, number),
            shares,
            or_dash(run.textures_waiting_median, |count| count.to_string()),
        ];
        out.push_str(&format!("| {} |\n", cells.join(" | ")));
    }
    out.push_str(
        "\nValues are over the samples after the scene started. A frame line is the mean \
         of about five seconds. The adapter-wide figures come from `nvidia-smi` and include \
         every process; the process figures come from the Windows performance counters. A \
         dash is a figure that the run file does not hold.\n",
    );
    out
}

// ---- --check-warm ----

/// What the warm-cache criterion says of a folder of warm-up runs.
#[derive(Debug, PartialEq)]
struct WarmCheck {
    /// One entry per run: its name and its median and maximum of the pipelines
    /// being made, if it has them.
    runs: Vec<(String, Option<f64>, Option<u32>)>,
    /// The number of the first run after the first one whose median is 0
    /// (counting from 1), if there is one.
    warm_at: Option<usize>,
}

/// The criterion of `docs/perf/method.md`: the cache is warm when the median
/// of the pipelines being made (over the frame lines after the scene started)
/// is 0 in a run that follows the first one. The first run only fills the
/// cache, so it never decides. At most [`MAX_WARMUPS`] runs are made.
fn check_warm(runs: &[(PathBuf, RunSummary)]) -> WarmCheck {
    let rows: Vec<(String, Option<f64>, Option<u32>)> = runs
        .iter()
        .map(|(path, run)| {
            let name = run_name(path, run);
            // A run that did not complete (the scene never started, or the process
            // died) is not evaluable.
            if run.complete {
                (name, run.being_made_median, run.being_made_max)
            } else {
                (name, None, None)
            }
        })
        .collect();
    let warm_at = rows
        .iter()
        .enumerate()
        .skip(1)
        .take(MAX_WARMUPS - 1)
        .find(|(_, (_, median, _))| *median == Some(0.0))
        .map(|(index, _)| index + 1);
    WarmCheck {
        runs: rows,
        warm_at,
    }
}

impl WarmCheck {
    fn render(&self) -> String {
        let mut out =
            String::from("| Warm-up run | being_made median | being_made max |\n|---|---|---|\n");
        for (name, median, max) in &self.runs {
            out.push_str(&format!(
                "| {name} | {} | {} |\n",
                or_dash(*median, number),
                or_dash(*max, |max| max.to_string())
            ));
        }
        out.push('\n');
        let done = self.runs.len();
        out.push_str(&match (self.warm_at, done) {
            (Some(at), _) => format!(
                "Warm: yes. Run {at} of {done} has a being_made median of 0 and follows the first \
                 run, which only fills the cache.\n"
            ),
            (None, 0 | 1) => format!(
                "Warm: no. {done} warm-up run(s) so far: the first run only fills the cache, so \
                 at least one more is needed (at most {MAX_WARMUPS}).\n"
            ),
            (None, n) if n < MAX_WARMUPS => format!(
                "Warm: no. No run after the first has a being_made median of 0; make another \
                 warm-up run ({n} of at most {MAX_WARMUPS} done).\n"
            ),
            (None, n) => format!(
                "Warm: no, and the limit is reached. {n} warm-up runs, none after the first has \
                 a being_made median of 0: stop and report it (at most {MAX_WARMUPS}).\n"
            ),
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warm_run(name: &str, median: Option<f64>, max: Option<u32>) -> (PathBuf, RunSummary) {
        (
            PathBuf::from(format!("{name}.jsonl")),
            RunSummary {
                label: name.to_owned(),
                complete: true,
                scene_start_s: Some(60.0),
                being_made_median: median,
                being_made_max: max,
                ..RunSummary::default()
            },
        )
    }

    #[test]
    fn the_first_run_never_decides_and_the_second_with_median_zero_does() {
        let one = [warm_run("w1", Some(0.0), Some(0))];
        assert_eq!(check_warm(&one).warm_at, None);
        // The reference layers' first two warm-ups: 0/403 then 0/0.
        let two = [
            warm_run("w1", Some(0.0), Some(403)),
            warm_run("w2", Some(0.0), Some(0)),
        ];
        assert_eq!(check_warm(&two).warm_at, Some(2));
        // A median above zero in the second is not warm; the third can be.
        let three = [
            warm_run("w1", Some(105.5), Some(756)),
            warm_run("w2", Some(14.0), Some(109)),
            warm_run("w3", Some(0.0), Some(4)),
        ];
        assert_eq!(check_warm(&three).warm_at, Some(3));
        assert_eq!(check_warm(&three[..2]).warm_at, None);
    }

    #[test]
    fn at_most_three_warm_ups_count() {
        let four = [
            warm_run("w1", Some(5.0), None),
            warm_run("w2", Some(5.0), None),
            warm_run("w3", Some(5.0), None),
            warm_run("w4", Some(0.0), None),
        ];
        assert_eq!(check_warm(&four).warm_at, None);
        assert!(check_warm(&four).render().contains("limit is reached"));
    }

    #[test]
    fn a_warm_up_that_never_reached_its_scene_has_no_median_and_is_not_warm() {
        let cut = (
            PathBuf::from("w2.jsonl"),
            RunSummary {
                label: "w2".into(),
                complete: false,
                ..RunSummary::default()
            },
        );
        let check = check_warm(&[warm_run("w1", Some(0.0), Some(0)), cut]);
        assert_eq!(check.warm_at, None);
        assert_eq!(check.runs[1], ("w2".to_owned(), None, None));
    }

    #[test]
    fn the_cell_shows_the_frame_line_counts_of_each_run() {
        assert_eq!(
            cell(
                Some(80.0),
                Some((78.0, 84.0)),
                Unit::Millis,
                Some(&[25, 24])
            ),
            "80.0 (78.0–84.0) n=25+24"
        );
        assert_eq!(
            cell(Some(80.0), Some((78.0, 84.0)), Unit::Millis, None),
            "80.0 (78.0–84.0)"
        );
        assert_eq!(cell(None, None, Unit::Millis, Some(&[3])), MISSING);
    }

    #[test]
    fn numbers_drop_the_decimal_only_when_it_is_zero() {
        assert_eq!(number(0.0), "0");
        assert_eq!(number(14.0), "14");
        assert_eq!(number(105.5), "105.5");
    }
}
