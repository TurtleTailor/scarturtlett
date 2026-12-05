//! Tests of `scarturtlett-bench report`: the Markdown that `render` produces, and the
//! command itself on folders of run files.
//!
//! The binary has no library target, so the report module is compiled into
//! this test directly.

#[path = "../src/report.rs"]
#[allow(dead_code)]
mod report;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output};

use report::render;
use scarturtlett_metrics::{
    Band, FrameLine, GpuSample, MetricComparison, ProcessSample, Record, RunHeader, RunSummary,
    SystemSample, Tick, Verdict, compare, write_record,
};

// ---- render, on summaries built by hand ----

/// A complete run with one value per metric, the frame time in the
/// 4.5–6.5k draws band only.
fn complete_run(
    frame_ms: f64,
    private_mb: u64,
    vram_mb: u32,
    over_budget_share: f64,
) -> RunSummary {
    RunSummary {
        label: format!("run-{frame_ms}"),
        layer: "none".into(),
        complete: true,
        end_reason: Some("route finished".into()),
        frame_ms_median_by_band: BTreeMap::from([(Band::D4_5to6_5k, (frame_ms, 1800))]),
        private_mb_peak: Some(private_mb),
        vram_in_use_mb_median: Some(vram_mb),
        over_budget_share: Some(over_budget_share),
        textures_waiting_median: None,
        ..RunSummary::default()
    }
}

/// A run that did not complete, with values that would spoil any median.
fn cut_short(reason: Option<&str>) -> RunSummary {
    RunSummary {
        complete: false,
        end_reason: reason.map(str::to_owned),
        ..complete_run(500.0, 99_999, 9999, 0.99)
    }
}

fn render_runs(a: &[RunSummary], b: &[RunSummary]) -> String {
    render("A", "B", a, b, &compare(a, b))
}

/// The note under every comparison table.
const FOOTNOTE: &str = "
`n=` is the number of frame lines behind each run's band value, one number per run. A run with fewer than 3 lines in a band is shown but does not count towards its verdict.
";

fn rows(text: &str) -> Vec<&str> {
    text.lines().filter(|line| line.starts_with("| ")).collect()
}

#[test]
fn golden_table() {
    let a = vec![
        complete_run(78.0, 4100, 700, 0.25),
        complete_run(80.0, 4200, 710, 0.30),
        complete_run(84.0, 4300, 720, 0.35),
        cut_short(Some("process exited early")),
    ];
    let b = vec![
        complete_run(60.0, 4150, 650, 0.05),
        complete_run(62.0, 4250, 660, 0.10),
        complete_run(65.0, 4350, 670, 0.15),
    ];
    let expected = "\
## baseline vs candidate

Runs: A 3 complete (1 excluded: process exited early) · B 3 complete

| Metric | A median (min–max) | B median (min–max) | Verdict |
|---|---|---|---|
| frame ms, 1–3k draws | – | – | insufficient data |
| frame ms, 3–4.5k draws | – | – | insufficient data |
| frame ms, 4.5–6.5k draws | 80.0 (78.0–84.0) n=1800+1800+1800 | 62.0 (60.0–65.0) n=1800+1800+1800 | B better |
| frame ms, 6.5–9k draws | – | – | insufficient data |
| frame ms, 9k+ draws | – | – | insufficient data |
| private MB, peak (private bytes only) | 4200 (4100–4300) | 4250 (4150–4350) | no difference |
| working set MB, peak | – | – | insufficient data |
| system commit MB, peak | – | – | insufficient data |
| system commit above pre-launch MB, peak | – | – | insufficient data |
| adapter-wide dedicated VRAM, MB — not per process, median | 710 (700–720) | 660 (650–670) | B better |
| process dedicated VRAM, MB, median | – | – | insufficient data |
| over-budget share of room lines | 30.0% (25.0%–35.0%) | 10.0% (5.0%–15.0%) | B better |
| textures waiting, median | – | – | insufficient data |
| dropped draws per frame, median | – | – | insufficient data |
";
    let cmp = compare(&a, &b);
    assert_eq!(
        render("baseline", "candidate", &a, &b, &cmp),
        format!("{expected}{FOOTNOTE}")
    );
}

#[test]
fn empty_folders_render_insufficient() {
    let text = render_runs(&[], &[]);
    assert!(
        text.contains("Runs: A 0 complete · B 0 complete\n"),
        "{text}"
    );
    let rows = rows(&text);
    // The header row and fourteen metrics.
    assert_eq!(rows.len(), 15, "{text}");
    for row in &rows[1..] {
        assert!(row.ends_with("| – | – | insufficient data |"), "{row}");
    }
    assert!(!text.contains("NaN"), "{text}");
}

#[test]
fn all_incomplete_runs_render_insufficient() {
    let a = vec![
        cut_short(Some("killed")),
        cut_short(Some("process exited early")),
        cut_short(Some("killed")),
    ];
    let b = vec![cut_short(Some("scene never started"))];
    let text = render_runs(&a, &b);
    assert!(
        text.contains(
            "Runs: A 0 complete (3 excluded: killed ×2, process exited early) \
             · B 0 complete (1 excluded: scene never started)\n"
        ),
        "{text}"
    );
    for row in &rows(&text)[1..] {
        assert!(row.ends_with("| – | – | insufficient data |"), "{row}");
    }
    assert!(!text.contains("NaN"), "{text}");
}

#[test]
fn every_distinct_exclusion_reason_is_listed_with_its_count() {
    let mut a = vec![complete_run(80.0, 4200, 710, 0.3)];
    a.extend([
        cut_short(Some("process exited early")),
        cut_short(Some("process exited early")),
        cut_short(Some("scene never started")),
    ]);
    let text = render_runs(&a, &[]);
    assert!(
        text.contains(
            "Runs: A 1 complete (3 excluded: process exited early ×2, scene never started) \
             · B 0 complete\n"
        ),
        "{text}"
    );
}

#[test]
fn a_run_without_an_end_record_is_excluded_as_cut_short() {
    let text = render_runs(&[cut_short(None), cut_short(Some("  "))], &[]);
    assert!(
        text.contains("(2 excluded: no end record, no reason recorded)"),
        "{text}"
    );
}

#[test]
fn a_side_with_too_few_runs_still_shows_its_numbers() {
    let a = vec![complete_run(78.0, 4100, 700, 0.25)];
    let b = vec![
        complete_run(60.0, 4150, 650, 0.05),
        complete_run(62.0, 4250, 660, 0.10),
        complete_run(65.0, 4350, 670, 0.15),
    ];
    let text = render_runs(&a, &b);
    assert!(
        text.contains(
            "| frame ms, 4.5–6.5k draws | 78.0 (78.0–78.0) n=1800 | 62.0 (60.0–65.0) n=1800+1800+1800 | insufficient data |"
        ),
        "{text}"
    );
}

#[test]
fn each_verdict_has_its_label() {
    let low = vec![
        complete_run(60.0, 4000, 600, 0.1),
        complete_run(62.0, 4010, 610, 0.1),
        complete_run(65.0, 4020, 620, 0.1),
    ];
    let high = vec![
        complete_run(78.0, 4000, 700, 0.1),
        complete_run(80.0, 4010, 710, 0.1),
        complete_run(84.0, 4020, 720, 0.1),
    ];
    let a_better = render_runs(&low, &high);
    assert!(a_better.contains("| A better |"), "{a_better}");
    assert!(!a_better.contains("| B better |"), "{a_better}");
    let b_better = render_runs(&high, &low);
    assert!(b_better.contains("| B better |"), "{b_better}");
    let tie = render_runs(&high, &high);
    assert!(tie.contains("| no difference |"), "{tie}");
}

/// The comparison of one metric whose four numbers are all `value`.
fn flat(metric: &str, value: f64) -> MetricComparison {
    MetricComparison {
        metric: metric.into(),
        a_median: Some(value),
        b_median: Some(value),
        a_range: Some((value, value)),
        b_range: Some((value, value)),
        a_samples: None,
        b_samples: None,
        verdict: Verdict::NoDifference,
    }
}

#[test]
fn numbers_follow_the_unit_of_each_metric() {
    // Every metric `compare` reports, with the text that 12.4 becomes.
    let expected = [
        ("frame ms, 1–3k draws", "12.4"),
        ("frame ms, 3–4.5k draws", "12.4"),
        ("frame ms, 4.5–6.5k draws", "12.4"),
        ("frame ms, 6.5–9k draws", "12.4"),
        ("frame ms, 9k+ draws", "12.4"),
        ("private MB, peak (private bytes only)", "12"),
        ("working set MB, peak", "12"),
        ("system commit MB, peak", "12"),
        ("system commit above pre-launch MB, peak", "12"),
        (
            "adapter-wide dedicated VRAM, MB — not per process, median",
            "12",
        ),
        ("process dedicated VRAM, MB, median", "12"),
        ("over-budget share of room lines", "1240.0%"),
        ("textures waiting, median", "12"),
        ("dropped draws per frame, median", "12.4"),
    ];
    let names: Vec<String> = compare(&[], &[]).into_iter().map(|m| m.metric).collect();
    assert_eq!(names, expected.map(|(name, _)| name));
    for (name, text) in expected {
        let out = render("A", "B", &[], &[], &[flat(name, 12.4)]);
        let row =
            format!("| {name} | {text} ({text}–{text}) | {text} ({text}–{text}) | no difference |");
        assert!(out.contains(&row), "{out}");
    }
}

#[test]
fn whole_numbers_round_half_up_and_ms_keep_one_decimal() {
    let out = render(
        "A",
        "B",
        &[],
        &[],
        &[
            flat("private MB, peak", 4200.5),
            flat("frame ms, 9k+ draws", 80.04),
            flat("over-budget share", 0.2549),
        ],
    );
    assert!(
        out.contains("| private MB, peak | 4201 (4201–4201) |"),
        "{out}"
    );
    assert!(
        out.contains("| frame ms, 9k+ draws | 80.0 (80.0–80.0) |"),
        "{out}"
    );
    assert!(
        out.contains("| over-budget share | 25.5% (25.5%–25.5%) |"),
        "{out}"
    );
}

#[test]
fn a_value_that_is_not_a_number_prints_a_dash() {
    let mut broken = flat("private MB, peak", 1.0);
    broken.a_median = Some(f64::NAN);
    broken.b_range = Some((f64::NEG_INFINITY, f64::INFINITY));
    let out = render("A", "B", &[], &[], &[broken]);
    assert!(
        out.contains("| private MB, peak | – | 1 | no difference |"),
        "{out}"
    );
    assert!(!out.contains("NaN") && !out.contains("inf"), "{out}");
}

// ---- the command, on folders of run files ----

fn tick(private_mb: u64, vram_used_mb: u32) -> Record {
    Record::Tick(Tick {
        t_s: 3.0,
        process: Some(ProcessSample {
            private_mb,
            working_set_mb: private_mb / 2,
        }),
        system: Some(SystemSample {
            commit_used_mb: 9000,
            commit_limit_mb: 40000,
            avail_phys_mb: 7000,
        }),
        gpu: Some(GpuSample {
            vram_used_mb,
            vram_total_mb: 6144,
            util_pct: 90,
            power_w: Some(5.0),
            temp_c: Some(43),
        }),
        process_gpu: None,
        gpu_age_ms: None,
        process_gpu_age_ms: None,
    })
}

fn frame(frame_ms: f64) -> Record {
    Record::Frame {
        t_s: 2.0,
        line: FrameLine {
            utc: "2026-11-29T03:42:07.120473Z".into(),
            fps: 30.0,
            frame_ms,
            preparing_ms: 1.4,
            gpu_wait_ms: 0.0,
            copy_back_ms: 0.0,
            draws: 5000,
            dropped: 0,
            being_made: 0,
            textures_waiting: None,
        },
    }
}

/// How a run file ends.
enum Ending {
    Complete,
    Reason(&'static str),
    CutShort,
}

fn write_run(dir: &Path, name: &str, frame_ms: f64, private_mb: u64, ending: Ending) {
    write_run_as(dir, name, ("none", "loop"), frame_ms, private_mb, ending);
}

/// A run of `layer` on `route`.
fn write_run_as(
    dir: &Path,
    name: &str,
    (layer, route): (&str, &str),
    frame_ms: f64,
    private_mb: u64,
    ending: Ending,
) {
    let mut records = vec![
        Record::Header(RunHeader {
            label: name.into(),
            layer: layer.into(),
            route: route.into(),
            started_utc: "2026-11-29T03:40:00Z".into(),
            command: vec![],
            switches: None,
            ..RunHeader::default()
        }),
        Record::SceneStart { t_s: 1.0 },
        frame(frame_ms),
        frame(frame_ms),
        frame(frame_ms),
        tick(private_mb, 700),
    ];
    match ending {
        Ending::Complete => records.push(Record::End {
            complete: true,
            reason: "route finished".into(),
        }),
        Ending::Reason(reason) => records.push(Record::End {
            complete: false,
            reason: reason.into(),
        }),
        Ending::CutShort => {}
    }
    let mut file = File::create(dir.join(format!("{name}.jsonl"))).expect("create run file");
    for record in &records {
        write_record(&mut file, record).expect("write record");
    }
}

fn report(args: &[&Path], extra: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scarturtlett-bench"));
    command
        .arg("report")
        .arg("--a")
        .arg(args[0])
        .arg("--b")
        .arg(args[1]);
    command.args(extra);
    command.output().expect("run scarturtlett-bench report")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

#[test]
fn the_command_compares_two_folders() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("slim"), root.path().join("lite"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    for (name, ms, mb) in [("a1", 78.0, 4100), ("a2", 80.0, 4200), ("a3", 84.0, 4300)] {
        write_run(&a, name, ms, mb, Ending::Complete);
    }
    write_run(
        &a,
        "a4",
        500.0,
        99_999,
        Ending::Reason("process exited early"),
    );
    for (name, ms, mb) in [("b1", 60.0, 4150), ("b2", 62.0, 4250), ("b3", 65.0, 4350)] {
        write_run(&b, name, ms, mb, Ending::Complete);
    }
    // Neither of these is a run file.
    fs::write(a.join("notes.txt"), "not a run").unwrap();
    fs::create_dir(a.join("nested.jsonl")).unwrap();

    let output = report(&[&a, &b], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let expected = "\
## slim vs lite

Runs: A 3 complete (1 excluded: process exited early) · B 3 complete

| Metric | A median (min–max) | B median (min–max) | Verdict |
|---|---|---|---|
| frame ms, 1–3k draws | – | – | insufficient data |
| frame ms, 3–4.5k draws | – | – | insufficient data |
| frame ms, 4.5–6.5k draws | 80.0 (78.0–84.0) n=3+3+3 | 62.0 (60.0–65.0) n=3+3+3 | B better |
| frame ms, 6.5–9k draws | – | – | insufficient data |
| frame ms, 9k+ draws | – | – | insufficient data |
| private MB, peak (private bytes only) | 4200 (4100–4300) | 4250 (4150–4350) | no difference |
| working set MB, peak | 2100 (2050–2150) | 2125 (2075–2175) | no difference |
| system commit MB, peak | 9000 (9000–9000) | 9000 (9000–9000) | no difference |
| system commit above pre-launch MB, peak | – | – | insufficient data |
| adapter-wide dedicated VRAM, MB — not per process, median | 700 (700–700) | 700 (700–700) | no difference |
| process dedicated VRAM, MB, median | – | – | insufficient data |
| over-budget share of room lines | – | – | insufficient data |
| textures waiting, median | – | – | insufficient data |
| dropped draws per frame, median | 0.0 (0.0–0.0) | 0.0 (0.0–0.0) | no difference |
";
    assert_eq!(stdout(&output), format!("{expected}{FOOTNOTE}"));
    // The excluded run is named on stderr, so that it can be found.
    let warnings = stderr(&output);
    assert!(
        warnings.contains("a4.jsonl") && warnings.contains("process exited early"),
        "{warnings}"
    );
}

#[test]
fn the_command_takes_the_names_from_the_flags() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("one"), root.path().join("two"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let output = report(&[&a, &b], &["--a-name", "Slim_Shady", "--b-name", "LITE"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).starts_with("## Slim_Shady vs LITE\n\n"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn the_command_on_empty_folders_says_insufficient_data() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let output = report(&[&a, &b], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains("Runs: A 0 complete · B 0 complete\n"),
        "{text}"
    );
    assert_eq!(text.matches("| insufficient data |").count(), 14, "{text}");
    assert!(!text.contains("NaN"), "{text}");
}

#[test]
fn a_run_cut_short_is_excluded_and_named() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    write_run(&a, "cut", 80.0, 4000, Ending::CutShort);
    let output = report(&[&a, &b], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Runs: A 0 complete (1 excluded: no end record) · B 0 complete"),
        "{}",
        stdout(&output)
    );
    assert!(stderr(&output).contains("cut.jsonl"), "{}", stderr(&output));
}

#[test]
fn a_folder_that_does_not_exist_is_an_error_not_an_empty_folder() {
    let root = tempfile::tempdir().unwrap();
    let a = root.path().join("a");
    fs::create_dir(&a).unwrap();
    let missing = root.path().join("typo");
    let output = report(&[&a, &missing], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("typo"), "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

#[test]
fn a_corrupt_run_file_is_an_error_that_names_it() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(
        a.join("bad.jsonl"),
        "{\"type\":\"scene_st\n{\"type\":\"scene_start\",\"t_s\":1.0}\n",
    )
    .unwrap();
    let output = report(&[&a, &b], &[]);
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(
        message.contains("bad.jsonl") && message.contains("line 1"),
        "{message}"
    );
    assert!(stdout(&output).is_empty());
}

// ---- a side that mixes layers, and sides on different routes ----

/// Three complete runs of `layer` on `route` in `dir`, named after `prefix`.
fn write_three(dir: &Path, prefix: &str, layer: &str, route: &str, base_ms: f64) {
    for (index, extra) in [0.0, 2.0, 4.0].into_iter().enumerate() {
        write_run_as(
            dir,
            &format!("{prefix}{index}"),
            (layer, route),
            base_ms + extra,
            4000,
            Ending::Complete,
        );
    }
}

#[test]
fn a_side_that_mixes_layers_is_refused_with_exit_1() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    write_run_as(&a, "a1", ("slim", "cell"), 80.0, 4000, Ending::Complete);
    write_run_as(&a, "a2", ("lite", "cell"), 120.0, 4000, Ending::Complete);
    write_three(&b, "b", "nvidia", "cell", 60.0);

    let output = report(&[&a, &b], &[]);
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(
        message.contains("side A") && message.contains("mixes") && message.contains("lite/cell"),
        "{message}"
    );
    assert!(message.contains("slim/cell"), "{message}");
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
}

#[test]
fn a_side_that_mixes_routes_is_refused_too() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    write_run_as(&a, "a1", ("slim", "cell"), 80.0, 4000, Ending::Complete);
    write_run_as(&a, "a2", ("slim", "still"), 120.0, 4000, Ending::Complete);
    let output = report(&[&a, &b], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("slim/still"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn allow_mixed_pools_the_runs_and_says_so() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    write_run_as(&a, "a1", ("slim", "cell"), 80.0, 4000, Ending::Complete);
    write_run_as(&a, "a2", ("lite", "cell"), 120.0, 4000, Ending::Complete);
    write_three(&b, "b", "nvidia", "cell", 60.0);
    let output = report(&[&a, &b], &["--allow-mixed"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains(
            "**Side A mixes layers or routes (lite/cell, slim/cell): its runs are pooled.**\n"
        ),
        "{}",
        stdout(&output)
    );
}

#[test]
fn different_routes_get_a_warning_line_under_the_run_counts() {
    let root = tempfile::tempdir().unwrap();
    let (a, b) = (
        root.path().join("slim-cell"),
        root.path().join("lite-still"),
    );
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    write_three(&a, "a", "slim", "cell", 80.0);
    write_three(&b, "b", "lite", "still", 120.0);
    let output = report(&[&a, &b], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(
        text.contains(
            "Runs: A 3 complete · B 3 complete\n\n\
             **Routes differ (A: cell, B: still): frame-time rows are indicative only.**\n\n\
             | Metric |"
        ),
        "{text}"
    );
    // Different layers on one route are not a warning.
    let same = tempfile::tempdir().unwrap();
    let c = same.path().join("c");
    fs::create_dir(&c).unwrap();
    write_three(&c, "c", "nvidia", "cell", 70.0);
    let output = report(&[&a, &c], &[]);
    assert!(
        !stdout(&output).contains("Routes differ"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn the_render_warns_about_routes_from_the_summaries_alone() {
    let on = |route: &str| RunSummary {
        layer: "x".into(),
        route: route.into(),
        ..complete_run(80.0, 4000, 700, 0.1)
    };
    let (a, b) = ([on("cell")], [on("still")]);
    let text = render("A", "B", &a, &b, &compare(&a, &b));
    assert!(
        text.contains("**Routes differ (A: cell, B: still)"),
        "{text}"
    );
    let text = render("A", "B", &a, &a, &compare(&a, &a));
    assert!(!text.contains("Routes differ"), "{text}");
}

// ---- --runs and --check-warm ----

/// A run file whose frame lines have the given numbers of pipelines being
/// made, and one sample of the process, the machine and the GPU.
fn write_warm_run(dir: &Path, name: &str, being_made: &[u32], complete: bool) {
    let mut records = vec![
        Record::Header(RunHeader {
            label: name.into(),
            layer: "slim".into(),
            route: "still".into(),
            started_utc: "2026-11-29T03:40:00Z".into(),
            ..RunHeader::default()
        }),
        Record::SceneStart { t_s: 70.5 },
    ];
    for (index, &made) in being_made.iter().enumerate() {
        let line = FrameLine {
            utc: "2026-11-29T03:42:07.120473Z".into(),
            fps: 30.0,
            frame_ms: 100.0 + index as f64,
            preparing_ms: 1.4,
            gpu_wait_ms: 0.0,
            copy_back_ms: 0.0,
            draws: 5000,
            dropped: 300 + made,
            being_made: made,
            textures_waiting: Some(1000),
        };
        records.push(Record::Frame {
            t_s: 80.0 + index as f64,
            line,
        });
    }
    records.push(Record::Tick(Tick {
        t_s: 90.0,
        process: Some(ProcessSample {
            private_mb: 20_000,
            working_set_mb: 22_000,
        }),
        system: Some(SystemSample {
            commit_used_mb: 45_000,
            commit_limit_mb: 46_000,
            avail_phys_mb: 600,
        }),
        gpu: Some(GpuSample {
            vram_used_mb: 5900,
            vram_total_mb: 6144,
            util_pct: 99,
            power_w: None,
            temp_c: None,
        }),
        process_gpu: Some(scarturtlett_metrics::ProcessGpuSample {
            dedicated_mb: 5000,
            shared_mb: 40,
        }),
        gpu_age_ms: None,
        process_gpu_age_ms: None,
    }));
    records.push(Record::End {
        complete,
        reason: if complete {
            "finished"
        } else {
            "process exited early"
        }
        .into(),
    });
    let mut file = File::create(dir.join(format!("{name}.jsonl"))).expect("create run file");
    for record in &records {
        write_record(&mut file, record).expect("write record");
    }
}

fn report_with(extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scarturtlett-bench"))
        .arg("report")
        .args(extra)
        .output()
        .expect("run scarturtlett-bench report")
}

#[test]
fn runs_prints_one_row_per_run_with_every_figure_of_the_baseline_table() {
    let root = tempfile::tempdir().unwrap();
    write_warm_run(root.path(), "1", &[0, 0, 4, 0], true);
    write_warm_run(root.path(), "2", &[0, 0, 0, 0, 0], true);
    write_warm_run(root.path(), "3", &[0, 3], false);
    let dir = root.path().to_str().unwrap();
    let output = report_with(&["--runs", dir, "--vram-budget-mb", "5233"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let rows = rows(&text);
    // The header row and three runs (the separator does not start with a blank).
    assert_eq!(rows.len(), 4, "{text}");
    assert!(rows[0].contains("being_made median / max"), "{}", rows[0]);
    assert!(
        rows[0].contains("Commit used / limit at scene start"),
        "{}",
        rows[0]
    );
    let cells = |row: &str| -> Vec<String> {
        row.trim_matches(|c| c == '|' || c == ' ')
            .split(" | ")
            .map(str::to_owned)
            .collect()
    };
    let head = cells(rows[0]);
    for row in &rows[1..] {
        assert_eq!(cells(row).len(), head.len(), "{row}");
    }
    let column = |name: &str| head.iter().position(|h| h.starts_with(name)).expect(name);
    let first = cells(rows[1]);
    assert_eq!(first[column("Run")], "1");
    assert_eq!(first[column("Result")], "complete");
    assert_eq!(first[column("Route")], "still");
    assert_eq!(first[column("Scene starts at")], "70.5");
    assert_eq!(first[column("Frame lines")], "4");
    assert_eq!(first[column("Lines per band")], "0 / 0 / 4 / 0 / 0");
    assert_eq!(first[column("being_made median")], "0 / 4");
    assert_eq!(first[column("Warm")], "yes");
    assert_eq!(first[column("Private MB")], "20000");
    assert_eq!(first[column("Working set")], "22000");
    assert_eq!(first[column("Commit used / limit")], "45000 / 46000");
    assert_eq!(first[column("Commit headroom")], "1000");
    assert_eq!(first[column("Free RAM")], "600");
    assert_eq!(first[column("Adapter-wide dedicated VRAM")], "5900");
    assert_eq!(first[column("Adapter samples above budget")], "100.0%");
    assert_eq!(first[column("Process dedicated VRAM")], "5000 / 5000");
    assert_eq!(first[column("GPU util")], "99");
    // Median of 300, 300, 304, 300.
    assert_eq!(first[column("Dropped draws")], "300");
    // The cut-short run: its median over two lines is 1.5, so it is not warm.
    let third = cells(rows[3]);
    assert!(third[column("Result")].starts_with("incomplete: process exited early"));
    assert_eq!(third[column("being_made median")], "1.5 / 3");
    assert_eq!(third[column("Warm")], "no");
}

#[test]
fn runs_without_a_budget_leaves_the_budget_column_empty() {
    let root = tempfile::tempdir().unwrap();
    write_warm_run(root.path(), "1", &[0, 0, 0], true);
    let output = report_with(&["--runs", root.path().to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(
        stdout(&output).contains(" | – | 5000 / 5000 |"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn check_warm_says_yes_at_the_second_run_with_median_zero() {
    let root = tempfile::tempdir().unwrap();
    // The first warm-up still makes pipelines; the second does not.
    write_warm_run(root.path(), "w1", &[0, 400, 0, 0, 900], true);
    write_warm_run(root.path(), "w2", &[0, 0, 7, 0, 0], true);
    let output = report_with(&["--check-warm", root.path().to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("| w1 | 0 | 900 |"), "{text}");
    assert!(text.contains("| w2 | 0 | 7 |"), "{text}");
    assert!(text.contains("Warm: yes. Run 2 of 2"), "{text}");
}

#[test]
fn check_warm_asks_for_another_run_and_gives_up_after_three() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().to_str().unwrap();
    write_warm_run(root.path(), "w1", &[0, 400, 0, 0, 900], true);
    // One run: the first only fills the cache.
    let output = report_with(&["--check-warm", dir]);
    assert_eq!(output.status.code(), Some(3));
    assert!(stdout(&output).contains("Warm: no."), "{}", stdout(&output));

    write_warm_run(root.path(), "w2", &[105, 120, 99], true);
    let output = report_with(&["--check-warm", dir]);
    assert_eq!(output.status.code(), Some(3));
    assert!(
        stdout(&output).contains("make another warm-up run (2 of at most 3 done)"),
        "{}",
        stdout(&output)
    );

    write_warm_run(root.path(), "w3", &[50, 60, 70], true);
    let output = report_with(&["--check-warm", dir]);
    assert_eq!(output.status.code(), Some(3));
    assert!(
        stdout(&output).contains("the limit is reached"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn check_warm_does_not_count_a_warm_up_that_did_not_complete() {
    let root = tempfile::tempdir().unwrap();
    write_warm_run(root.path(), "w1", &[0, 400], true);
    write_warm_run(root.path(), "w2", &[0, 0, 0], false);
    let output = report_with(&["--check-warm", root.path().to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(3));
    assert!(
        stdout(&output).contains("| w2 | – | – |"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn one_mode_at_a_time_and_a_mode_is_required() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().to_str().unwrap();
    for extra in [
        &[][..],
        &["--runs", dir, "--check-warm", dir],
        &["--runs", dir, "--a", dir, "--b", dir],
        &["--a", dir],
        &["--vram-budget-mb", "5000"],
    ] {
        let output = report_with(extra);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{extra:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn a_missing_folder_is_an_error_for_runs_and_check_warm_too() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("typo");
    for flag in ["--runs", "--check-warm"] {
        let output = report_with(&[flag, missing.to_str().unwrap()]);
        assert_eq!(output.status.code(), Some(1), "{flag}");
        assert!(stderr(&output).contains("typo"), "{}", stderr(&output));
    }
}
