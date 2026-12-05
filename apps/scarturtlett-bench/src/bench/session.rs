//! One measured run, from the moment the process was found to the moment its
//! end is known.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use scarturtlett_metrics::sampler::Reading;
use scarturtlett_metrics::{
    LogEvent, Record, SceneDetector, Step, Tick, parse_line, sample_process, sample_system,
};

use super::args::{BenchArgs, positive_duration};
use super::interrupt;
use super::log_follower::LogFollower;
use super::process::ProcessHandle;
use super::recorder::Recorder;
use super::slow::SlowSamplers;

/// How often the process, its log and the clock are looked at.
const POLL: Duration = Duration::from_millis(25);
/// How many log lines may be read without one being understood before a
/// warning says so. A log with colour codes is read; a log in UTF-16 (what a
/// PowerShell redirection writes) is not, and every line of it is lost.
const UNPARSED_LINES_BEFORE_WARNING: usize = 200;

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub complete: bool,
    pub reason: String,
}

impl Outcome {
    pub fn finished() -> Self {
        Self {
            complete: true,
            reason: "finished".into(),
        }
    }

    pub fn incomplete(reason: impl Into<String>) -> Self {
        Self {
            complete: false,
            reason: reason.into(),
        }
    }
}

/// What came of driving the run of one process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Driven {
    /// The run is over, complete or not.
    Over(Outcome),
    /// The process exited before the scene started. Whether that is the end
    /// of the run is for the caller to decide: the process may have been a
    /// helper that a launcher runs before the real one.
    ExitedBeforeScene {
        /// Whether a frame line of this process had been recorded.
        frames_seen: bool,
    },
}

/// The one-second clock of the samples. Seconds are counted from `base`: the
/// moment the process was found, and, once the scene starts, the moment the
/// scene started.
#[derive(Debug, Clone, Copy)]
struct TickClock {
    base: Instant,
    /// The number of the next tick: it is due `next` seconds after `base`.
    next: u64,
}

impl TickClock {
    fn new(base: Instant) -> Self {
        Self { base, next: 1 }
    }

    fn due(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.base) >= Duration::from_secs(self.next)
    }

    /// When the next tick is due.
    fn due_at(&self) -> Instant {
        let after = Duration::from_secs(self.next);
        self.base.checked_add(after).unwrap_or(self.base)
    }

    /// Called after a tick that was finished at `now`. The next tick is the next
    /// whole second after `now`: if the run was held up (the machine stalled, the
    /// process was suspended), the seconds that have passed meanwhile are
    /// skipped instead of being sampled back to back. A tick does not wait for the
    /// slow samplers, so on its own it ends within a few milliseconds of being
    /// due.
    fn sampled(&mut self, now: Instant) {
        self.next = now.saturating_duration_since(self.base).as_secs() + 1;
    }
}

/// How the slow samplers of a process are started.
type StartSamplers = Box<dyn Fn(u32, Instant) -> SlowSamplers>;

/// The state of one measured run.
pub struct Session<'a> {
    pub args: &'a BenchArgs,
    /// When the command was started: `t_s` is the time since then.
    pub started: Instant,
    pub recorder: Recorder<File>,
    follower: LogFollower,
    detector: SceneDetector,
    /// Draws per frame of the last frame line seen.
    last_draws: Option<u32>,
    /// When the scene started, once it has.
    scene_at: Option<Instant>,
    /// Frame lines recorded since the current process was attached.
    frames_from_process: usize,
    lines_read: usize,
    lines_understood: usize,
    warned_about_the_log: bool,
    /// Starts the slow samplers of a process: the pid, and when the first tick
    /// is due.
    start_samplers: StartSamplers,
}

impl<'a> Session<'a> {
    pub fn new(args: &'a BenchArgs, started: Instant, recorder: Recorder<File>) -> Self {
        Self::with_samplers(args, started, recorder, Box::new(SlowSamplers::start))
    }

    /// Like [`new`](Self::new), with the slow samplers started by
    /// `start_samplers`: the tests use it to run a session without a GPU.
    pub fn with_samplers(
        args: &'a BenchArgs,
        started: Instant,
        recorder: Recorder<File>,
        start_samplers: StartSamplers,
    ) -> Self {
        Self {
            args,
            started,
            recorder,
            follower: LogFollower::for_file(Default::default()),
            detector: SceneDetector::with_threshold(args.scene_draws),
            last_draws: None,
            scene_at: None,
            frames_from_process: 0,
            lines_read: 0,
            lines_understood: 0,
            warned_about_the_log: false,
            start_samplers,
        }
    }

    /// Starts following the log of a process that was just found. What was
    /// seen of an earlier process (a helper that exited) is forgotten.
    pub fn attach(&mut self, follower: LogFollower) {
        self.follower = follower;
        self.detector = SceneDetector::with_threshold(self.args.scene_draws);
        self.last_draws = None;
        self.frames_from_process = 0;
    }

    /// Plays the run of the attached process until it ends or the process
    /// exits before the scene, and says which.
    pub fn drive(&mut self, process: &ProcessHandle, steps: &[Step]) -> anyhow::Result<Driven> {
        // Validated: these are positive and finite.
        let length = positive_duration(self.args.seconds).unwrap_or(Duration::MAX);
        let scene_timeout = positive_duration(self.args.scene_timeout).unwrap_or(Duration::MAX);
        let enter_every = positive_duration(self.args.enter_every).unwrap_or(Duration::MAX);
        let ticks_due = length.as_secs();

        let found_at = Instant::now();
        let mut next_enter = found_at;
        // Samples are taken once a second from the moment the process is
        // found, before the scene too: they show the memory the loading takes
        // (summaries leave them out). When the scene starts the clock is
        // restarted on it, so the ticks of the scene fall on whole seconds
        // after its start.
        let mut clock = TickClock::new(found_at);
        // The slow samplers live as long as this run of the process: they stop
        // when this function returns, however it returns.
        let samplers = (self.start_samplers)(process.pid(), clock.due_at());
        let mut clock_on_scene = false;
        let mut next_step = 0;
        loop {
            if interrupt::requested() {
                return Ok(Driven::Over(Outcome::incomplete("interrupted")));
            }
            // Asked before the log is read: whatever the process wrote before
            // it exited is then in the file by the time it is read.
            let alive = process.is_alive();
            self.pump_log()?;
            if !alive {
                return Ok(if self.scene_at.is_none() {
                    Driven::ExitedBeforeScene {
                        frames_seen: self.frames_from_process > 0,
                    }
                } else {
                    Driven::Over(Outcome::incomplete("process exited early"))
                });
            }
            let now = Instant::now();
            match self.scene_at {
                None => {
                    if now.duration_since(found_at) >= scene_timeout {
                        return Ok(Driven::Over(Outcome::incomplete("scene never started")));
                    }
                    if now >= next_enter {
                        if self
                            .last_draws
                            .is_none_or(|draws| draws < self.args.loading_draws)
                        {
                            self.press("Enter");
                        }
                        next_enter = now + enter_every;
                    }
                    if clock.due(now) {
                        self.tick(process.pid(), &samplers)?;
                        clock.sampled(Instant::now());
                        samplers.expect_tick_at(clock.due_at());
                    }
                }
                Some(scene_at) => {
                    if !clock_on_scene {
                        clock = TickClock::new(scene_at);
                        clock_on_scene = true;
                        samplers.expect_tick_at(clock.due_at());
                    }
                    let into_scene = now.duration_since(scene_at);
                    while let Some(step) = steps.get(next_step)
                        && Duration::try_from_secs_f64(step.at_s).is_ok_and(|due| due <= into_scene)
                    {
                        self.press(&step.line);
                        next_step += 1;
                    }
                    if clock.next <= ticks_due && clock.due(now) {
                        self.tick(process.pid(), &samplers)?;
                        clock.sampled(Instant::now());
                        samplers.expect_tick_at(clock.due_at());
                    }
                    if into_scene >= length {
                        return Ok(Driven::Over(Outcome::finished()));
                    }
                }
            }
            thread::sleep(POLL);
        }
    }

    /// Seconds since the command was started.
    fn t_s(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.started).as_secs_f64()
    }

    /// Reads what the log gained, records it, and starts the scene when the
    /// detector says so.
    fn pump_log(&mut self) -> anyhow::Result<()> {
        let was_following = self.follower.path().is_some();
        let lines = self.follower.poll();
        if !was_following && let Some(path) = self.follower.path() {
            println!("bench: following {}", path.display());
        }
        let now = Instant::now();
        let t_s = self.t_s(now);
        for line in lines {
            self.lines_read += 1;
            let event = parse_line(&line);
            self.lines_understood += usize::from(event.is_some());
            match event {
                Some(LogEvent::Switches(switches)) => self.recorder.switches(switches)?,
                Some(LogEvent::Frame(frame)) => {
                    self.last_draws = Some(frame.draws);
                    self.frames_from_process += 1;
                    if self.detector.feed(&frame) && self.scene_at.is_none() {
                        self.scene_at = Some(now);
                        self.recorder.write(Record::SceneStart { t_s })?;
                        println!("bench: the scene started at {t_s:.1} s");
                    }
                    self.recorder.write(Record::Frame { t_s, line: frame })?;
                }
                Some(LogEvent::Room(room)) => {
                    self.recorder.write(Record::Room { t_s, line: room })?;
                }
                None => {}
            }
        }
        if !self.warned_about_the_log
            && self.lines_understood == 0
            && self.lines_read >= UNPARSED_LINES_BEFORE_WARNING
        {
            self.warned_about_the_log = true;
            eprintln!(
                "bench: warning: {} log lines were read and none was understood. If the log \
                 is written in UTF-16 (a PowerShell redirection does that), write it in \
                 UTF-8 instead; see docs/perf/method.md",
                self.lines_read
            );
        }
        Ok(())
    }

    /// Records a tick: samples the process and the machine (a Win32 call each,
    /// microseconds) and takes the latest finished GPU samples from the slow
    /// samplers, with their age. It never waits for a GPU sample: one that is
    /// missing, failed or too old is recorded as absent.
    fn tick(&mut self, pid: u32, samplers: &SlowSamplers) -> anyhow::Result<()> {
        let now = Instant::now();
        let slow = samplers.read(now);
        let tick = Tick {
            t_s: self.t_s(now),
            process: sample_process(pid),
            system: sample_system(),
            gpu_age_ms: slow.gpu.as_ref().map(Reading::age_ms),
            gpu: slow.gpu.map(|reading| reading.value),
            process_gpu_age_ms: slow.process_gpu.as_ref().map(Reading::age_ms),
            process_gpu: slow.process_gpu.map(|reading| reading.value),
        };
        self.recorder.write(Record::Tick(tick))?;
        Ok(())
    }

    /// Appends a key line, if a keys file was given. A file that cannot be
    /// written is reported and the run goes on: the measurement matters more
    /// than one key press.
    fn press(&self, line: &str) {
        if let Some(path) = &self.args.keys_file
            && let Err(error) = append_line(path, line)
        {
            eprintln!("bench: cannot append to {}: {error}", path.display());
        }
    }
}

/// Appends `line` to the keys file.
fn append_line(path: &Path, line: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().append(true).create(true).open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_lines_are_appended_one_per_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let keys = dir.path().join("keys.txt");
        append_line(&keys, "Enter").expect("append");
        append_line(&keys, "W 1").expect("append");
        assert_eq!(std::fs::read_to_string(keys).expect("read"), "Enter\nW 1\n");
    }

    #[test]
    fn outcomes_say_whether_the_run_is_complete() {
        assert!(Outcome::finished().complete);
        let early = Outcome::incomplete("process exited early");
        assert!(!early.complete);
        assert_eq!(early.reason, "process exited early");
    }

    #[test]
    fn a_tick_is_due_one_second_after_the_base_and_then_every_second() {
        let base = Instant::now();
        let mut clock = TickClock::new(base);
        assert!(!clock.due(base));
        assert!(!clock.due(base + Duration::from_millis(999)));
        assert!(clock.due(base + Duration::from_secs(1)));
        // A sample that ended a little after the due time: the next tick is
        // the following second.
        clock.sampled(base + Duration::from_millis(1030));
        assert_eq!(clock.next, 2);
        assert!(!clock.due(base + Duration::from_millis(1990)));
        assert!(clock.due(base + Duration::from_secs(2)));
    }

    #[test]
    fn seconds_that_a_slow_sample_made_late_are_skipped_not_sampled_back_to_back() {
        let base = Instant::now();
        let mut clock = TickClock::new(base);
        // The tick of second 1 was taken late, and the sample took nearly a
        // second: it ended at 2.02 s. Second 2 has passed; the next is 3.
        clock.sampled(base + Duration::from_millis(2020));
        assert_eq!(clock.next, 3);
        assert!(!clock.due(base + Duration::from_millis(2020)));
        assert!(!clock.due(base + Duration::from_millis(2999)));
        assert!(clock.due(base + Duration::from_secs(3)));
    }

    #[test]
    fn a_clock_whose_base_is_in_the_future_is_never_due_and_does_not_panic() {
        let base = Instant::now() + Duration::from_secs(60);
        let mut clock = TickClock::new(base);
        assert!(!clock.due(Instant::now()));
        clock.sampled(Instant::now());
        assert_eq!(clock.next, 1);
    }

    // ---- the tick does not wait for the slow samplers ----

    use std::fs;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::mpsc;

    use scarturtlett_metrics::sampler::{BackgroundSampler, Cancel, SamplerOptions};
    use scarturtlett_metrics::{GpuSample, ProcessGpuSample, RunHeader, read_run};

    /// A frame line of a layer with 5000 draws per frame; two in a row start
    /// the scene.
    const HEAVY_FRAME: &str = "2026-11-29T03:42:07.120473Z  INFO scarturtlett_gpu::host: 30.0 fps, 33.3 ms/frame (1.4 preparing: copies 0.1 ms 0.0 MB, textures 1.4 ms 14.4 MB; 0.0 on the GPU; 0.0 copying back 0.0 MB), 5000 draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose: ray-tracing passes without the structure builder); heap buffers 0.0 passes 0.0 ms; texture slots written so far: 1408 placed, 8679 of objects; textures picked by index: 662 uploaded so far (227 MB), 572 waiting, 21 passed over unmapped";

    /// A process that lives for the test and is ended when it is dropped.
    struct Idle(Child);

    impl Idle {
        fn start() -> Self {
            Self(
                Command::new("ping")
                    .args(["-n", "120", "127.0.0.1"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("ping is part of Windows"),
            )
        }
    }

    impl Drop for Idle {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A run of `seconds` of scene, as the file holds it.
    struct Played {
        ticks: Vec<Tick>,
        /// How long `drive` took.
        took: Duration,
    }

    impl Played {
        fn gaps(&self) -> Vec<f64> {
            self.ticks
                .windows(2)
                .map(|pair| pair[1].t_s - pair[0].t_s)
                .collect()
        }

        /// The ticks are one second apart and none was skipped: a tick that
        /// waits for a sample would make a gap of two seconds or more.
        fn assert_strict_cadence(&self, seconds: usize) {
            assert_eq!(self.ticks.len(), seconds, "gaps: {:?}", self.gaps());
            let gaps = self.gaps();
            assert!(
                gaps.iter().all(|gap| (0.8..1.2).contains(gap)),
                "gaps: {gaps:?}"
            );
            let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
            assert!((mean - 1.0).abs() < 0.05, "mean gap {mean}; gaps: {gaps:?}");
        }
    }

    fn args_for(dir: &Path, log: &Path, seconds: usize) -> BenchArgs {
        use clap::Parser;
        #[derive(Debug, Parser)]
        struct Wrapper {
            #[command(flatten)]
            bench: BenchArgs,
        }
        let out = dir.join("run.jsonl");
        let seconds = seconds.to_string();
        let line = [
            "bench",
            "--label",
            "t",
            "--layer",
            "fake",
            "--process",
            "ping.exe",
            "--log-file",
            log.to_str().expect("utf-8 path"),
            "--out",
            out.to_str().expect("utf-8 path"),
            "--seconds",
            &seconds,
            "--",
            "ping",
        ];
        Wrapper::try_parse_from(line).expect("parse").bench
    }

    /// Drives a session of `seconds` of scene against an idle process, with the
    /// slow samplers that `start` makes, and reads the run file back.
    fn play(seconds: usize, start: impl Fn(u32, Instant) -> SlowSamplers + 'static) -> Played {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("layer.log");
        fs::write(&log, format!("{HEAVY_FRAME}\n{HEAVY_FRAME}\n")).expect("write the log");
        let args = args_for(dir.path(), &log, seconds);
        let recorder = Recorder::new(
            File::create(&args.out).expect("create the run file"),
            RunHeader::default(),
        );
        let mut session = Session::with_samplers(&args, Instant::now(), recorder, Box::new(start));
        session.attach(LogFollower::for_file(log));
        let idle = Idle::start();
        let process = ProcessHandle::open(idle.0.id()).expect("open the process");
        let began = Instant::now();
        let driven = session.drive(&process, &[]).expect("drive");
        let took = began.elapsed();
        assert_eq!(driven, Driven::Over(Outcome::finished()));
        drop(session);
        let ticks = read_run(&args.out)
            .expect("read the run")
            .into_iter()
            .filter_map(|record| match record {
                Record::Tick(tick) => Some(tick),
                _ => None,
            })
            .collect();
        Played { ticks, took }
    }

    fn gpu_sample(vram_used_mb: u32) -> GpuSample {
        GpuSample {
            vram_used_mb,
            vram_total_mb: 6144,
            util_pct: 50,
            power_w: None,
            temp_c: None,
        }
    }

    fn counters_sample(dedicated_mb: u64) -> ProcessGpuSample {
        ProcessGpuSample {
            dedicated_mb,
            shared_mb: 0,
        }
    }

    /// How many clones of `token` the samplers of a test still hold: a sampler
    /// holds one until its thread has ended.
    fn threads_left(token: &Arc<()>) -> usize {
        Arc::strong_count(token) - 1
    }

    /// A GPU sampler that takes `took` per sample and answers with the number
    /// of the sample as its video memory.
    fn counting(
        took: Duration,
        token: Arc<()>,
    ) -> impl FnMut(&Cancel) -> Option<GpuSample> + Send + 'static {
        let mut done = 0;
        move |cancel| {
            let _held = &token;
            if cancel.wait(took) {
                return None;
            }
            done += 1;
            Some(gpu_sample(done))
        }
    }

    /// The counters of the process, which answer at once.
    fn quick_counters(
        token: Arc<()>,
    ) -> impl FnMut(&Cancel) -> Option<ProcessGpuSample> + Send + 'static {
        let mut done = 0;
        move |_| {
            let _held = &token;
            done += 1;
            Some(counters_sample(done))
        }
    }

    fn samplers(
        gpu: impl FnMut(&Cancel) -> Option<GpuSample> + Send + 'static,
        counters: impl FnMut(&Cancel) -> Option<ProcessGpuSample> + Send + 'static,
        first_tick: Instant,
    ) -> SlowSamplers {
        let options = SamplerOptions::default();
        SlowSamplers::new(
            BackgroundSampler::spawn("gpu", options, Some(first_tick), gpu),
            BackgroundSampler::spawn("counters", options, Some(first_tick), counters),
        )
    }

    #[test]
    fn a_sampler_that_takes_two_and_a_half_seconds_does_not_delay_the_ticks() {
        let token = Arc::new(());
        let held = token.clone();
        let played = play(8, move |_, first_tick| {
            samplers(
                counting(Duration::from_millis(2500), held.clone()),
                quick_counters(held.clone()),
                first_tick,
            )
        });
        played.assert_strict_cadence(8);
        assert!(
            played.took < Duration::from_secs(10),
            "the session took {:?}",
            played.took
        );
        // Nothing had finished at the first ticks.
        for tick in &played.ticks[..2] {
            assert_eq!((&tick.gpu, tick.gpu_age_ms), (&None, None), "{tick:?}");
        }
        // Later ticks carry the latest value, and while that value is not
        // renewed its age grows by the second.
        let with_value: Vec<&Tick> = played.ticks.iter().filter(|t| t.gpu.is_some()).collect();
        assert!(with_value.len() >= 4, "{:?}", played.ticks);
        let mut grew = 0;
        for pair in with_value.windows(2) {
            let same_value = pair[0].gpu == pair[1].gpu;
            if same_value {
                let step = i64::from(pair[1].gpu_age_ms.expect("age"))
                    - i64::from(pair[0].gpu_age_ms.expect("age"));
                assert!((850..1150).contains(&step), "{pair:?}");
                grew += 1;
            }
        }
        assert!(grew >= 1, "no value was seen twice: {:?}", played.ticks);
        // The limit: none is older than 3 s, and every value has an age.
        for tick in &played.ticks {
            assert_eq!(tick.gpu.is_some(), tick.gpu_age_ms.is_some(), "{tick:?}");
            assert!(tick.gpu_age_ms.is_none_or(|age| age <= 3000), "{tick:?}");
        }
        assert_eq!(threads_left(&token), 0, "a sampler thread is left");
    }

    #[test]
    fn a_sampler_that_hangs_gives_no_value_and_does_not_hold_up_the_end() {
        let token = Arc::new(());
        let held = token.clone();
        let played = play(4, move |_, first_tick| {
            let held = held.clone();
            samplers(
                move |cancel| {
                    let _held = &held;
                    cancel.wait(Duration::from_secs(3600));
                    None
                },
                |_| None,
                first_tick,
            )
        });
        played.assert_strict_cadence(4);
        for tick in &played.ticks {
            assert_eq!((&tick.gpu, tick.gpu_age_ms), (&None, None), "{tick:?}");
        }
        // The session ends when the scene has lasted its time, not later.
        assert!(
            played.took < Duration::from_millis(4600),
            "the session took {:?}",
            played.took
        );
        assert_eq!(threads_left(&token), 0, "the hung sampler's thread is left");
    }

    #[test]
    fn a_sampler_that_hangs_and_ignores_the_stop_is_left_behind_after_the_grace() {
        let token = Arc::new(());
        let held = token.clone();
        let (release, released) = mpsc::channel::<()>();
        let released = std::sync::Mutex::new(Some(released));
        let played = play(2, move |_, first_tick| {
            let held = held.clone();
            let released = released.lock().unwrap().take();
            samplers(
                move |_| {
                    let _held = &held;
                    // Deaf to the cancel: waits for the test to let it go.
                    if let Some(released) = &released {
                        let _ = released.recv();
                    }
                    None
                },
                |_| None,
                first_tick,
            )
        });
        played.assert_strict_cadence(2);
        // The end waited for the thread for the grace (a second), no longer.
        assert!(
            played.took < Duration::from_millis(2000 + 1000 + 700),
            "the session took {:?}",
            played.took
        );
        assert_eq!(threads_left(&token), 1, "the deaf sampler is still running");
        drop(release);
        let started = Instant::now();
        while threads_left(&token) > 0 && started.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(threads_left(&token), 0, "it ends once it is let go");
    }

    #[test]
    fn a_sampler_that_fails_and_then_recovers_is_absent_and_then_present_with_a_small_age() {
        let token = Arc::new(());
        let held = token.clone();
        let played = play(6, move |_, first_tick| {
            let held = held.clone();
            let mut calls = 0;
            samplers(
                move |cancel| {
                    let _held = &held;
                    calls += 1;
                    // A failure takes a moment too, as a timeout does.
                    if cancel.wait(Duration::from_millis(50)) || calls <= 2 {
                        return None;
                    }
                    Some(gpu_sample(calls))
                },
                |_| None,
                first_tick,
            )
        });
        played.assert_strict_cadence(6);
        let first_value = played
            .ticks
            .iter()
            .position(|tick| tick.gpu.is_some())
            .expect("it recovers");
        // Two samples failed, so the first two or three ticks have none.
        assert!((2..=3).contains(&first_value), "{:?}", played.ticks);
        for tick in &played.ticks[..first_value] {
            assert_eq!((&tick.gpu, tick.gpu_age_ms), (&None, None), "{tick:?}");
        }
        for tick in &played.ticks[first_value..] {
            let age = tick.gpu_age_ms.expect("a value has an age");
            assert!(age < 600, "{tick:?}");
        }
        assert_eq!(threads_left(&token), 0);
    }

    #[test]
    fn a_fast_sampler_gives_small_ages_on_every_tick_after_the_first() {
        let token = Arc::new(());
        let held = token.clone();
        let played = play(6, move |_, first_tick| {
            samplers(
                counting(Duration::ZERO, held.clone()),
                quick_counters(held.clone()),
                first_tick,
            )
        });
        played.assert_strict_cadence(6);
        for tick in &played.ticks[1..] {
            let age = tick.gpu_age_ms.expect("a gpu value");
            assert!(age < 400, "{tick:?}");
            let age = tick.process_gpu_age_ms.expect("a counters value");
            assert!(age < 400, "{tick:?}");
            assert!(tick.gpu.is_some() && tick.process_gpu.is_some());
        }
        // Every tick sees a newer sample than the one before.
        let seen: Vec<u32> = played
            .ticks
            .iter()
            .filter_map(|tick| tick.gpu.as_ref().map(|gpu| gpu.vram_used_mb))
            .collect();
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
        assert_eq!(threads_left(&token), 0);
    }

    #[test]
    fn a_value_that_is_not_renewed_is_dropped_after_the_staleness_limit() {
        let token = Arc::new(());
        let held = token.clone();
        let played = play(7, move |_, first_tick| {
            let held = held.clone();
            let mut calls = 0;
            samplers(
                move |cancel| {
                    let _held = &held;
                    calls += 1;
                    if calls == 1 {
                        return Some(gpu_sample(1));
                    }
                    // Hung from then on.
                    cancel.wait(Duration::from_secs(3600));
                    None
                },
                |_| None,
                first_tick,
            )
        });
        played.assert_strict_cadence(7);
        let present: Vec<bool> = played.ticks.iter().map(|t| t.gpu.is_some()).collect();
        // Kept while it is within the limit (the first tick can come before a
        // sample on a machine so busy that the thread starts late), gone after.
        assert_eq!(&present[1..3], &[true, true], "{:?}", played.ticks);
        assert_eq!(&present[4..], &[false, false, false], "{:?}", played.ticks);
        for tick in &played.ticks {
            assert!(tick.gpu_age_ms.is_none_or(|age| age <= 3000), "{tick:?}");
        }
        // And the ages grew a second at a time while it was kept.
        let ages: Vec<u32> = played.ticks.iter().filter_map(|t| t.gpu_age_ms).collect();
        assert!(ages.windows(2).all(|pair| pair[1] > pair[0]), "{ages:?}");
        assert_eq!(threads_left(&token), 0);
    }

    #[test]
    fn several_sessions_in_one_process_leave_no_sampler_thread_behind() {
        let token = Arc::new(());
        for _ in 0..3 {
            let held = token.clone();
            let played = play(1, move |_, first_tick| {
                samplers(
                    counting(Duration::from_millis(30), held.clone()),
                    quick_counters(held.clone()),
                    first_tick,
                )
            });
            assert_eq!(played.ticks.len(), 1);
            assert_eq!(threads_left(&token), 0, "a sampler thread is left");
        }
    }
}
