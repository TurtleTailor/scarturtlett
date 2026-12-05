//! Integration tests of `scarturtlett-bench bench` against the `fake-layer` fixture.
//!
//! `bench` refuses to start when a process with the image name it measures is
//! already running anywhere on the machine, and it finds the measured process
//! by that name. So no test measures the name the fixture is built under:
//! every test (a [`Sandbox`]) copies the built fixture to an image of its own,
//! `fake-layer-<pid>-<n>-<nonce>.exe`, in its own temporary folder, measures
//! that name and starts only that copy. Tests of one binary, several test
//! binaries and several checkouts can therefore run at the same time, with the
//! default number of test threads. When a test ends, the processes of its own
//! image (and only those) are ended and its folder, copy included, is removed.
//!
//! Nothing here looks for, waits for or ends a process named `fake-layer.exe`.

use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fs::{self, File};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use scarturtlett_metrics::{Record, find_pid_by_exe_name, read_run};
use tempfile::TempDir;

/// The name the fixture is built under. Only one test runs it by this name,
/// to check that it does not matter.
const BUILT_IMAGE: &str = "fake-layer.exe";
/// A run that takes longer than this is hung.
const BENCH_DEADLINE: Duration = Duration::from_secs(120);

static BUILT_FIXTURE: OnceLock<PathBuf> = OnceLock::new();
/// Tells the sandboxes of this test binary apart.
static SANDBOXES: AtomicU32 = AtomicU32::new(0);

/// Builds the fixture once and returns the path of the executable as built.
/// Tests copy it and run the copy.
fn built_fixture() -> &'static Path {
    BUILT_FIXTURE.get_or_init(|| {
        // The fixture goes where the binary under test is: the same target
        // folder and the same profile.
        let bench_exe = Path::new(env!("CARGO_BIN_EXE_scarturtlett-bench"));
        let profile_dir = bench_exe.parent().expect("the binary has a folder");
        let target_dir = profile_dir.parent().expect("the profile has a folder");
        let profile = profile_dir.file_name().expect("profile name");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("the package is two levels below the workspace");

        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut build = Command::new(cargo);
        build
            .current_dir(workspace)
            .args([
                "build",
                "--quiet",
                "--package",
                "fake-layer",
                "--target-dir",
            ])
            .arg(target_dir);
        match profile.to_str() {
            Some("debug") => {}
            Some("release") => {
                build.arg("--release");
            }
            Some(other) => {
                build.args(["--profile", other]);
            }
            None => panic!("the profile folder name is not text"),
        }
        let status = build.status().expect("run cargo to build the fixture");
        assert!(status.success(), "cargo build -p fake-layer failed");
        let exe = profile_dir.join(BUILT_IMAGE);
        assert!(exe.is_file(), "{} was not built", exe.display());
        exe
    })
}

/// An image name that no other sandbox, test binary or checkout uses at the
/// same time: the pid of this test binary is unique among the processes that
/// are alive, the counter among the sandboxes of the binary, and the nonce
/// guards against a pid that Windows hands out again.
fn unique_image() -> String {
    let n = SANDBOXES.fetch_add(1, Ordering::Relaxed);
    let nonce = RandomState::new().hash_one(n) & 0xffff_ffff;
    format!("fake-layer-{}-{n}-{nonce:08x}.exe", std::process::id())
}

fn wait_until(deadline: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while !done() {
        if started.elapsed() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

/// One test's private world: a folder with its own copy of the fixture.
struct Sandbox {
    dir: TempDir,
    /// The image name of the copy, which is what `bench` is told to measure.
    image: String,
    /// The copy of the fixture, in the folder.
    fake: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        // Build before the first copy; a later sandbox finds it built.
        let built = built_fixture();
        let dir = TempDir::new().expect("create a temporary folder");
        let image = unique_image();
        let fake = dir.path().join("bin").join(&image);
        fs::create_dir_all(fake.parent().expect("the copy has a folder"))
            .expect("create the folder of the copy");
        fs::copy(built, &fake).expect("copy the fixture");
        // The name must be free: it is new, so a process that has it was not
        // started by this test.
        assert!(
            find_pid_by_exe_name(&image).is_none(),
            "a process named {image} exists before its first start"
        );
        Self { dir, image, fake }
    }

    /// The image name of this sandbox's copy of the fixture.
    fn image(&self) -> &str {
        &self.image
    }

    /// The copy of the fixture, the program every test starts.
    fn fake_exe(&self) -> &Path {
        &self.fake
    }

    /// True while a process of this sandbox's image is running.
    fn fakes_running(&self) -> bool {
        find_pid_by_exe_name(&self.image).is_some()
    }

    /// Ends every process of this sandbox's image, children included, and
    /// waits for them to be gone. Other images are never touched.
    fn kill_fakes(&self) {
        // A launcher can start another one while the first is being ended, so
        // go on until the name is free.
        wait_until(Duration::from_secs(10), || {
            if !self.fakes_running() {
                return true;
            }
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/IM", &self.image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            !self.fakes_running()
        });
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn logs(&self) -> PathBuf {
        self.path("logs")
    }

    fn out(&self) -> PathBuf {
        self.path("run.jsonl")
    }

    /// The arguments of a `bench` run of the fake in `mode`, with `extra`
    /// flags before the `--`.
    fn bench_args(&self, mode: &str, seconds: &str, extra: &[OsString]) -> Vec<OsString> {
        let command: Vec<OsString> = vec![
            self.fake_exe().into(),
            "--log-dir".into(),
            self.logs().into(),
            "--mode".into(),
            mode.into(),
        ];
        self.bench_args_for(&command, seconds, extra)
    }

    /// The arguments of a `bench` run of `command` that measures the fake's
    /// image, with `extra` flags before the `--`.
    fn bench_args_for(
        &self,
        command: &[OsString],
        seconds: &str,
        extra: &[OsString],
    ) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        for (flag, value) in [
            ("--label", "t"),
            ("--layer", "fake"),
            ("--process", self.image()),
            ("--seconds", seconds),
        ] {
            args.extend([flag.into(), value.into()]);
        }
        args.extend(["--log-dir".into(), self.logs().into()]);
        args.extend(["--out".into(), self.out().into()]);
        args.extend(extra.iter().cloned());
        args.push("--".into());
        args.extend(command.iter().cloned());
        args
    }

    /// Starts `scarturtlett-bench bench` with `args` and returns at once.
    fn spawn_bench(&self, args: &[OsString]) -> RunningBench {
        let stdout = self.path("bench.stdout");
        let stderr = self.path("bench.stderr");
        let child = Command::new(env!("CARGO_BIN_EXE_scarturtlett-bench"))
            .arg("bench")
            .args(args)
            .stdin(Stdio::null())
            .stdout(File::create(&stdout).expect("stdout file"))
            .stderr(File::create(&stderr).expect("stderr file"))
            .spawn()
            .expect("start scarturtlett-bench");
        RunningBench {
            child,
            stdout,
            stderr,
            started: Instant::now(),
        }
    }

    /// Runs `scarturtlett-bench bench` with `args` and waits for it to end.
    fn run_bench(&self, args: &[OsString]) -> BenchRun {
        self.spawn_bench(args).finish()
    }

    /// A fake that the test starts itself, so outside any job of `bench`.
    fn start_fake(&self, log_dir_name: &str, extra: &[&str]) -> StartedFake {
        StartedFake(
            Command::new(self.fake_exe())
                .arg("--log-dir")
                .arg(self.path(log_dir_name))
                .args(extra)
                .stdin(Stdio::null())
                .spawn()
                .expect("start a fake"),
        )
    }

    /// The only log file the fake wrote.
    fn fake_log(&self) -> String {
        let mut logs: Vec<PathBuf> = fs::read_dir(self.logs())
            .expect("the log folder exists")
            .map(|entry| entry.expect("entry").path())
            .collect();
        assert_eq!(logs.len(), 1, "expected one log, found {logs:?}");
        fs::read_to_string(logs.remove(0)).expect("read the fake's log")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Whatever a test started must not outlive it. Windows keeps an
        // executable that a process runs from, so the folder goes once the
        // processes are gone, and is tried again for a moment: the exit of a
        // process is not over the instant it is no longer listed.
        self.kill_fakes();
        wait_until(Duration::from_secs(5), || {
            fs::remove_dir_all(self.dir.path()).is_ok() || !self.dir.path().exists()
        });
    }
}

#[derive(Debug)]
struct BenchRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A `bench` that is running.
struct RunningBench {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    started: Instant,
}

impl RunningBench {
    /// Waits until what `bench` has printed holds `needle`.
    fn wait_for_stdout(&self, needle: &str) -> bool {
        wait_until(Duration::from_secs(30), || {
            fs::read_to_string(&self.stdout).is_ok_and(|text| text.contains(needle))
        })
    }

    /// Waits for `bench` to end, and returns how.
    fn finish(mut self) -> BenchRun {
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("wait for scarturtlett-bench") {
                break status;
            }
            if self.started.elapsed() >= BENCH_DEADLINE {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("scarturtlett-bench bench did not finish within {BENCH_DEADLINE:?}");
            }
            thread::sleep(Duration::from_millis(50));
        };
        BenchRun {
            code: status.code(),
            stdout: fs::read_to_string(&self.stdout).unwrap_or_default(),
            stderr: fs::read_to_string(&self.stderr).unwrap_or_default(),
        }
    }
}

impl Drop for RunningBench {
    fn drop(&mut self) {
        // A test that fails while `bench` runs must not leave it behind; once
        // it has ended, this does nothing.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// A fake that a test started by hand; killed when dropped.
struct StartedFake(Child);

impl StartedFake {
    /// True while the fake has not exited.
    fn is_running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}

impl Drop for StartedFake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn ticks(records: &[Record]) -> Vec<f64> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::Tick(tick) => Some(tick.t_s),
            _ => None,
        })
        .collect()
}

/// The gaps between consecutive ticks.
fn tick_gaps(tick_times: &[f64]) -> Vec<f64> {
    tick_times
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect()
}

/// Checks that ticks are taken once a second: every gap between two ticks is
/// between half a second and a second and a half. A tick does not wait for the
/// GPU samplers (they have a thread of their own), so a busy machine, and these
/// tests run side by side with each other and with other test binaries, does
/// not make `bench` skip a second.
fn assert_one_second_cadence(gaps: &[f64]) {
    assert!(
        gaps.iter().all(|gap| (0.5..1.5).contains(gap)),
        "gaps: {gaps:?}"
    );
}

fn frame_count(records: &[Record]) -> usize {
    records
        .iter()
        .filter(|record| matches!(record, Record::Frame { .. }))
        .count()
}

fn scene_start(records: &[Record]) -> Option<f64> {
    records.iter().find_map(|record| match record {
        Record::SceneStart { t_s } => Some(*t_s),
        _ => None,
    })
}

fn end(records: &[Record]) -> (bool, &str) {
    match records.last() {
        Some(Record::End { complete, reason }) => (*complete, reason),
        other => panic!("the run does not end with an End record: {other:?}"),
    }
}

/// The `t_s` of every record that has one, in file order.
fn times(records: &[Record]) -> Vec<f64> {
    records
        .iter()
        .filter_map(|record| match record {
            Record::SceneStart { t_s }
            | Record::Frame { t_s, .. }
            | Record::Room { t_s, .. }
            | Record::Config { t_s, .. } => Some(*t_s),
            Record::Tick(tick) => Some(tick.t_s),
            Record::Header(_) | Record::End { .. } | Record::Switches(_) | Record::Unknown => None,
        })
        .collect()
}

#[test]
fn ok_run_is_complete() {
    let sandbox = Sandbox::new();
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "3", &[]));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    let records = read_run(&sandbox.out()).expect("read the run");
    let Some(Record::Header(header)) = records.first() else {
        panic!(
            "the run does not start with a header: {:?}",
            records.first()
        );
    };
    assert_eq!(header.label, "t");
    assert_eq!(header.layer, "fake");
    assert_eq!(header.route, "none");
    assert_eq!(
        header.command.first().map(String::as_str),
        sandbox.fake_exe().to_str()
    );
    let switches = header.switches.as_ref().expect("the switches were logged");
    assert_eq!(switches.console, "series-s");
    // The version of the format, the memory of the machine before the launch,
    // and the thresholds that were used.
    assert_eq!(header.format, scarturtlett_metrics::FORMAT_VERSION);
    let before = header.pre_launch.as_ref().expect("a pre-launch sample");
    assert!(before.commit_used_mb > 0 && before.avail_phys_mb > 0);
    assert_eq!(header.scene_draws, Some(1000));
    assert_eq!(header.loading_draws, Some(200));

    let scene = scene_start(&records).expect("the scene started");
    let tick_times = ticks(&records);
    let in_scene = tick_times.iter().filter(|&&t| t > scene).count();
    assert!(in_scene >= 2, "ticks: {tick_times:?}");
    assert!(
        frame_count(&records) >= 5,
        "frames: {}",
        frame_count(&records)
    );
    assert_eq!(end(&records), (true, "finished"));
    for record in &records {
        if let Record::Tick(tick) = record {
            let process = tick.process.as_ref().expect("the process was sampled");
            assert!(process.private_mb > 0);
        }
    }

    // The window was asked to close, nothing had to be terminated, and the
    // process is gone.
    assert!(sandbox.fake_log().contains("window closed"));
    assert!(!run.stderr.contains("terminated"), "stderr: {}", run.stderr);
    assert!(
        run.stdout.contains("run complete"),
        "stdout: {}",
        run.stdout
    );
    assert!(!sandbox.fakes_running());
}

#[test]
fn timing_is_monotonic_and_ticks_are_one_second_apart() {
    let sandbox = Sandbox::new();
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "5", &[]));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");

    let all = times(&records);
    assert!(
        all.windows(2).all(|pair| pair[0] <= pair[1]),
        "times: {all:?}"
    );

    // The fake loads for a second, so the scene cannot start sooner.
    let scene = scene_start(&records).expect("the scene started");
    assert!((1.0..10.0).contains(&scene), "scene start: {scene}");
    // The ticks of the scene fall on whole seconds after its start (the ticks
    // before it, from the moment the process was found, do not).
    let tick_times: Vec<f64> = ticks(&records).into_iter().filter(|&t| t > scene).collect();
    assert!(tick_times.len() >= 4, "ticks: {tick_times:?}");
    assert!(
        (tick_times[0] - scene - 1.0).abs() < 0.5,
        "scene {scene}, first tick {}",
        tick_times[0]
    );
    let gaps = tick_gaps(&tick_times);
    assert_one_second_cadence(&gaps);
    let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
    assert!((mean - 1.0).abs() < 0.1, "mean gap: {mean}");
}

#[test]
fn a_tick_that_holds_a_gpu_sample_says_how_old_it_is() {
    let sandbox = Sandbox::new();
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "4", &[]));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");
    let all_ticks: Vec<&scarturtlett_metrics::Tick> = records
        .iter()
        .filter_map(|record| match record {
            Record::Tick(tick) => Some(tick),
            _ => None,
        })
        .collect();
    assert!(all_ticks.len() >= 4, "ticks: {all_ticks:?}");
    // A machine without an NVIDIA driver has no sample at all, and a fake that
    // holds no GPU memory has no counter sample: both are absent, never zero.
    // A sample that a tick does hold comes with its age, and none is older
    // than the limit.
    for tick in &all_ticks {
        assert_eq!(tick.gpu.is_some(), tick.gpu_age_ms.is_some(), "{tick:?}");
        assert_eq!(
            tick.process_gpu.is_some(),
            tick.process_gpu_age_ms.is_some(),
            "{tick:?}"
        );
        let limit =
            u32::try_from(scarturtlett_metrics::sampler::MAX_SAMPLE_AGE.as_millis()).expect("ms");
        for age in [tick.gpu_age_ms, tick.process_gpu_age_ms]
            .into_iter()
            .flatten()
        {
            assert!(age <= limit, "{tick:?}");
        }
    }
    // The summary counts the ticks that had a value, and no more than there are.
    let summary = scarturtlett_metrics::summarize(&records);
    assert!(summary.gpu_ticks <= summary.ticks, "{summary:?}");
    assert!(summary.process_gpu_ticks <= summary.ticks, "{summary:?}");
}

#[test]
fn crash_run_is_marked() {
    let sandbox = Sandbox::new();
    let run = sandbox.run_bench(&sandbox.bench_args("crash", "10", &[]));
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);

    let records = read_run(&sandbox.out()).expect("read the run");
    assert!(
        scene_start(&records).is_some(),
        "the scene started before the crash"
    );
    assert!(ticks(&records).len() < 10);
    assert_eq!(end(&records), (false, "process exited early"));
    assert!(!sandbox.fakes_running());
}

#[test]
fn no_scene_run_is_marked() {
    let sandbox = Sandbox::new();
    let extra: [OsString; 2] = ["--scene-timeout".into(), "3".into()];
    let run = sandbox.run_bench(&sandbox.bench_args("no-scene", "5", &extra));
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);

    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(scene_start(&records), None);
    // Samples are taken once a second from the moment the process is found, not
    // only after the scene starts, so the loading is on record (summaries leave
    // it out).
    let tick_times = ticks(&records);
    assert!(tick_times.len() >= 2, "ticks: {tick_times:?}");
    assert_one_second_cadence(&tick_gaps(&tick_times));
    assert_eq!(
        scarturtlett_metrics::summarize(&records).private_mb_peak,
        None
    );
    assert!(
        frame_count(&records) > 0,
        "the loading frames are still recorded"
    );
    assert_eq!(end(&records), (false, "scene never started"));
    // The process was closed, not left behind.
    assert!(sandbox.fake_log().contains("window closed"));
    assert!(!sandbox.fakes_running());
}

#[test]
fn steps_reach_the_keys_file() {
    let sandbox = Sandbox::new();
    let steps = sandbox.path("steps.txt");
    let keys = sandbox.path("keys.txt");
    // One long line; the second step is due after the run is over.
    fs::write(&steps, "1:W 1;99:S 3").expect("write steps");
    // A leftover of an earlier run must not survive.
    fs::write(&keys, "stale\n").expect("write keys");
    let extra: [OsString; 6] = [
        "--steps-file".into(),
        steps.into(),
        "--keys-file".into(),
        keys.clone().into(),
        "--enter-every".into(),
        "1".into(),
    ];
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "3", &extra));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);

    let content = fs::read_to_string(keys).expect("read keys");
    let lines: Vec<&str> = content.lines().collect();
    let (last, before) = lines.split_last().expect("the keys file has lines");
    assert_eq!(*last, "W 1", "lines: {lines:?}");
    assert!(
        !before.is_empty(),
        "no Enter line before the step: {lines:?}"
    );
    assert!(
        before.iter().all(|line| *line == "Enter"),
        "lines: {lines:?}"
    );
}

#[test]
fn refuses_when_process_already_running() {
    let sandbox = Sandbox::new();
    let mut first = sandbox.start_fake("first-logs", &[]);
    assert!(
        wait_until(Duration::from_secs(10), || sandbox.fakes_running()),
        "the first fake did not start"
    );

    let run = sandbox.run_bench(&sandbox.bench_args("ok", "3", &[]));
    assert_eq!(run.code, Some(2), "stderr: {}", run.stderr);
    let expected = format!("a process named {} is already running", sandbox.image());
    assert!(
        run.stderr.contains(&expected),
        "expected {expected:?} in stderr: {}",
        run.stderr
    );
    // Nothing was recorded, nothing was started, and the other one was left alone.
    assert!(!sandbox.out().exists());
    assert!(!sandbox.logs().exists());
    assert!(
        first.is_running(),
        "bench killed a process it did not start"
    );
}

/// The command of a `bench` that never starts the fake itself: it only keeps
/// the job busy for a while.
fn idle_command() -> Vec<OsString> {
    ["ping", "-n", "30", "127.0.0.1"]
        .map(OsString::from)
        .to_vec()
}

#[test]
fn a_process_that_appears_outside_the_job_is_neither_attached_nor_killed() {
    let sandbox = Sandbox::new();
    let extra: [OsString; 2] = ["--process-wait".into(), "4".into()];
    let bench = sandbox.spawn_bench(&sandbox.bench_args_for(&idle_command(), "3", &extra));
    // The refusal check is over once `bench` has started its command.
    assert!(bench.wait_for_stdout("started"), "bench did not start");
    // The maintainer starts their own copy now: it is not in the job of `bench`.
    let mut outside = sandbox.start_fake("outside-logs", &[]);
    let run = bench.finish();

    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (false, "process never appeared"));
    assert!(scene_start(&records).is_none());
    assert!(
        outside.is_running(),
        "bench killed a process outside its job"
    );
}

#[test]
fn attach_any_restores_the_attachment_to_a_process_outside_the_job() {
    let sandbox = Sandbox::new();
    let extra: [OsString; 3] = ["--attach-any".into(), "--process-wait".into(), "30".into()];
    let bench = sandbox.spawn_bench(&sandbox.bench_args_for(&idle_command(), "3", &extra));
    assert!(bench.wait_for_stdout("started"), "bench did not start");
    // Same log folder as the bench run, so that its log is found by pid.
    let _outside = StartedFake(
        Command::new(sandbox.fake_exe())
            .arg("--log-dir")
            .arg(sandbox.logs())
            .stdin(Stdio::null())
            .spawn()
            .expect("start the fake"),
    );
    let run = bench.finish();
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (true, "finished"));
}

#[test]
fn a_helper_of_the_same_image_that_exits_first_is_not_the_measured_process() {
    let sandbox = Sandbox::new();
    // The command runs a helper (no log, gone after a second), then the real
    // one. `cmd` is a different image, so the first process with the image
    // name that `bench` can see is the helper.
    let fake = sandbox.fake_exe().display().to_string();
    let line = format!(
        "{fake} --mode helper --lifetime 1 & {fake} --log-dir {} --mode ok --ballast-mb 200",
        sandbox.logs().display()
    );
    let command: Vec<OsString> = vec!["cmd".into(), "/c".into(), line.into()];
    let run = sandbox.run_bench(&sandbox.bench_args_for(&command, "3", &[]));
    assert_eq!(
        run.code,
        Some(0),
        "stdout: {}\nstderr: {}",
        run.stdout,
        run.stderr
    );

    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (true, "finished"));
    // The ticks hold the memory of the real process (200 MiB of ballast), not
    // of the helper.
    let in_scene = in_scene_private_mb(&records);
    assert!(!in_scene.is_empty());
    assert!(
        in_scene.iter().all(|&mb| mb >= 200),
        "private MB of the ticks: {in_scene:?}"
    );
    assert!(sandbox.fake_log().contains("window closed"));
    assert!(!sandbox.fakes_running());
}

#[test]
fn a_launcher_that_runs_a_helper_of_the_same_image_first_is_followed_to_the_real_process() {
    let sandbox = Sandbox::new();
    // One fake in `launcher` mode starts a helper of its own image, waits for
    // it, starts the real process and exits.
    let command: Vec<OsString> = vec![
        sandbox.fake_exe().into(),
        "--log-dir".into(),
        sandbox.logs().into(),
        "--mode".into(),
        "launcher".into(),
        "--ballast-mb".into(),
        "200".into(),
    ];
    let run = sandbox.run_bench(&sandbox.bench_args_for(&command, "3", &[]));
    assert_eq!(
        run.code,
        Some(0),
        "stdout: {}\nstderr: {}",
        run.stdout,
        run.stderr
    );

    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (true, "finished"));
    let in_scene = in_scene_private_mb(&records);
    assert!(!in_scene.is_empty());
    assert!(
        in_scene.iter().all(|&mb| mb >= 200),
        "private MB of the ticks: {in_scene:?}"
    );
    assert!(!sandbox.fakes_running());
}

/// The private MB of every tick after the scene started.
fn in_scene_private_mb(records: &[Record]) -> Vec<u64> {
    let scene = scene_start(records).expect("the scene started");
    records
        .iter()
        .filter_map(|record| match record {
            Record::Tick(tick) if tick.t_s > scene => {
                Some(tick.process.as_ref().expect("sampled").private_mb)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_command_that_exits_with_an_error_at_once_ends_the_run_quickly() {
    let sandbox = Sandbox::new();
    let command: Vec<OsString> = ["cmd", "/c", "exit 1"].map(OsString::from).to_vec();
    let started = Instant::now();
    let run = sandbox.run_bench(&sandbox.bench_args_for(&command, "3", &[]));
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(
        end(&records),
        (
            false,
            "command exited with code 1 before the process appeared"
        )
    );
}

#[test]
fn a_command_that_exits_with_success_is_waited_for_until_the_process_wait_is_over() {
    let sandbox = Sandbox::new();
    let command: Vec<OsString> = ["cmd", "/c", "exit 0"].map(OsString::from).to_vec();
    let extra: [OsString; 2] = ["--process-wait".into(), "3".into()];
    let started = Instant::now();
    let run = sandbox.run_bench(&sandbox.bench_args_for(&command, "3", &extra));
    // A launcher may exit after it has started the program: no early verdict.
    assert!(
        started.elapsed() >= Duration::from_secs(3),
        "gave up after {:?}",
        started.elapsed()
    );
    assert_eq!(run.code, Some(3), "stderr: {}", run.stderr);
    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (false, "process never appeared"));
}

#[test]
fn killing_bench_in_the_middle_of_a_run_leaves_nothing_running() {
    let sandbox = Sandbox::new();
    let mut bench = sandbox.spawn_bench(&sandbox.bench_args("ok", "60", &[]));
    assert!(
        wait_until(Duration::from_secs(30), || sandbox.fakes_running()),
        "the fake did not start"
    );
    assert!(bench.wait_for_stdout("is process"), "bench did not attach");
    // A crash of `bench`, or Ctrl-C twice, ends the process at once.
    bench.child.kill().expect("kill bench");
    let _ = bench.child.wait();
    assert!(
        wait_until(Duration::from_secs(5), || !sandbox.fakes_running()),
        "a fake is still running after bench was killed"
    );
}

#[test]
fn an_existing_out_file_is_not_replaced_unless_overwrite_is_given() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.out(), "a measured run\n").expect("write");
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "3", &[]));
    assert_eq!(run.code, Some(1), "stderr: {}", run.stderr);
    assert!(run.stderr.contains("--overwrite"), "stderr: {}", run.stderr);
    assert_eq!(
        fs::read_to_string(sandbox.out()).expect("read"),
        "a measured run\n"
    );
    assert!(!sandbox.fakes_running());
}

#[test]
fn a_running_fixture_with_the_original_image_name_is_irrelevant() {
    let sandbox = Sandbox::new();
    // The unrenamed fixture, as an older test binary (or a person trying the
    // fixture by hand) would have it running right now. It is ended through
    // its own handle, never by its name; `--lifetime` is a safety net.
    let _plain = StartedFake(
        Command::new(built_fixture())
            .arg("--log-dir")
            .arg(sandbox.path("plain-logs"))
            .args(["--lifetime", "60"])
            .stdin(Stdio::null())
            .spawn()
            .expect("start the unrenamed fixture"),
    );
    let run = sandbox.run_bench(&sandbox.bench_args("ok", "3", &[]));
    assert_eq!(
        run.code,
        Some(0),
        "stdout: {}\nstderr: {}",
        run.stdout,
        run.stderr
    );
    let records = read_run(&sandbox.out()).expect("read the run");
    assert_eq!(end(&records), (true, "finished"));
}

#[test]
fn every_sandbox_has_an_image_of_its_own() {
    let first = Sandbox::new();
    let second = Sandbox::new();
    assert_ne!(first.image(), second.image());
    for sandbox in [&first, &second] {
        let image = sandbox.image();
        assert_ne!(image, BUILT_IMAGE);
        assert!(
            image.starts_with(&format!("fake-layer-{}-", std::process::id())),
            "image: {image}"
        );
        assert!(image.ends_with(".exe"), "image: {image}");
        assert!(sandbox.fake_exe().is_file());
        assert_eq!(
            sandbox
                .fake_exe()
                .file_name()
                .and_then(|name| name.to_str()),
            Some(image)
        );
    }
}

#[test]
fn two_runs_at_the_same_time_do_not_see_each_other() {
    let first = Sandbox::new();
    let second = Sandbox::new();
    // Both are started before either ends, so the two fixtures really overlap.
    let first_bench = first.spawn_bench(&first.bench_args("ok", "3", &[]));
    let second_bench = second.spawn_bench(&second.bench_args("ok", "3", &[]));
    let (first_run, second_run) = (first_bench.finish(), second_bench.finish());
    for (sandbox, run) in [(&first, &first_run), (&second, &second_run)] {
        assert_eq!(
            run.code,
            Some(0),
            "stdout: {}\nstderr: {}",
            run.stdout,
            run.stderr
        );
        let records = read_run(&sandbox.out()).expect("read the run");
        assert_eq!(end(&records), (true, "finished"));
        assert!(sandbox.fake_log().contains("window closed"));
        assert!(!sandbox.fakes_running());
    }
}

#[test]
fn ending_a_sandbox_ends_only_its_own_processes_and_removes_its_folder() {
    let mine = Sandbox::new();
    let other = Sandbox::new();
    let mut mine_fake = mine.start_fake("logs", &[]);
    let mut other_fake = other.start_fake("logs", &[]);
    assert!(
        wait_until(Duration::from_secs(10), || {
            mine.fakes_running() && other.fakes_running()
        }),
        "the fakes did not start"
    );
    let (folder, image) = (mine.dir.path().to_owned(), mine.image().to_owned());
    drop(mine);

    assert!(!mine_fake.is_running(), "the fake outlived its sandbox");
    assert!(find_pid_by_exe_name(&image).is_none());
    assert!(!folder.exists(), "{} was not removed", folder.display());
    assert!(
        other_fake.is_running() && other.fakes_running(),
        "the end of one sandbox touched another one's process"
    );
}

#[test]
fn missing_arguments_are_a_usage_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_scarturtlett-bench"))
        .arg("bench")
        .output()
        .expect("start scarturtlett-bench");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--label"), "stderr: {stderr}");
}
