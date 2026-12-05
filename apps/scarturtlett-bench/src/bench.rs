//! `scarturtlett-bench bench`: starts a program, follows its log, samples it once a
//! second and writes a run record.
//!
//! Every interval here is measured with [`Instant`], a monotonic clock, so a
//! jump of the wall clock cannot change a `t_s` or a timeout. The wall clock
//! only labels the run (`started_utc`) and the log file is found by its time
//! of modification.
//!
//! The one-second tick never waits for a slow sampler: `nvidia-smi` and the
//! per-process GPU counters each run on a thread of their own (see `slow`),
//! and a tick records the latest sample that had finished, with its age, or
//! nothing if there is none or it is older than three seconds.
//!
//! The command is started inside a job object (see [`job`]), and `bench` only
//! ever measures, closes or ends a process that is in it: a process of the
//! same image that was already running makes `bench` refuse to start; one that
//! appears outside the job is ignored (unless `--attach-any` is given); a
//! short helper of the same image that the command runs first is followed by
//! the real process, which is then the one measured; and when `bench` ends in
//! any way, or is interrupted, Windows ends what is left in the job.
//!
//! Exit codes: 0 for a complete run, 1 for a usage or file error, 2 when the
//! process was already running and nothing was started, 3 for a run that was
//! recorded but did not complete.
//!
//! The work is split in submodules: `args` (the command line), `job` (the job
//! object), `interrupt` (Ctrl-C), `session` (the run itself), `log_follower`
//! (the growing log), `process` (the measured process), `recorder` (the run
//! file) and `slow` (the samplers that a tick does not wait for).

mod args;
mod interrupt;
mod job;
mod log_follower;
mod process;
mod recorder;
mod session;
mod slow;

use std::fs::{self, File};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use scarturtlett_metrics::{
    Record, RunHeader, SystemSample, find_pids_by_exe_name, parse_steps, sample_process,
    sample_system,
};
use windows::Win32::Foundation::HANDLE;

pub use args::BenchArgs;
use args::positive_duration;
use job::Job;
use log_follower::{LogFollower, LogSnapshot};
use process::{ProcessHandle, Shutdown};
use recorder::{Recorder, utc_label};
use session::{Driven, Outcome, Session};

const EXIT_COMPLETE: u8 = 0;
const EXIT_ERROR: u8 = 1;
const EXIT_REFUSED: u8 = 2;
const EXIT_INCOMPLETE: u8 = 3;

/// How long the process gets to exit after its window is asked to close,
/// before it is terminated.
const CLOSE_GRACE: Duration = Duration::from_secs(15);
/// How often the process list is searched while waiting for the process.
const PROCESS_POLL: Duration = Duration::from_millis(50);
/// How long a command that has exited with an error, and left nothing running
/// in the job, is given before the run is called failed: the process list is
/// a snapshot, and a process started a moment ago may not be in it yet.
const FAILED_COMMAND_GRACE: Duration = Duration::from_secs(1);
/// How long the command is given to end by itself, once the process is gone:
/// a launcher usually exits when the program does. What is still running after
/// that is ended with the job.
const COMMAND_EXIT_GRACE: Duration = Duration::from_secs(5);

/// Runs the command and returns the process exit code.
pub fn run(args: BenchArgs) -> ExitCode {
    match execute(&args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("scarturtlett-bench bench: {error:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

fn execute(args: &BenchArgs) -> anyhow::Result<u8> {
    args.validate()?;
    let steps = match &args.steps_file {
        Some(path) => {
            let text = fs::read_to_string(path)
                .with_context(|| format!("cannot read the steps file {}", path.display()))?;
            parse_steps(&text)
        }
        None => Vec::new(),
    };
    // A process of the image that is already running is not ours, and it
    // cannot be told from the one that the command starts: refuse.
    if !find_pids_by_exe_name(&args.process).is_empty() {
        eprintln!(
            "scarturtlett-bench bench: a process named {} is already running",
            args.process
        );
        return Ok(EXIT_REFUSED);
    }
    ensure_out_is_free(&args.out, args.overwrite)?;

    let out = create_file(&args.out)?;
    if let Some(keys) = &args.keys_file {
        create_file(keys)?;
    }
    if let Some(log) = &args.log_file {
        create_file(log)?;
    }
    let before = args
        .log_dir
        .as_deref()
        .map(LogSnapshot::take)
        .unwrap_or_default();

    // The machine as it is before anything of the run starts, so that what the
    // run adds to the system commit can be told from what was there.
    let pre_launch = sample_system();
    if let Some(sample) = &pre_launch
        && let Some(warning) = low_memory_warning(sample, args.warn_free_mb)
    {
        eprintln!("bench: warning: {warning}");
    }
    interrupt::install();
    let started = Instant::now();
    let header = RunHeader {
        label: args.label.clone(),
        layer: args.layer.clone(),
        route: args.route.clone(),
        started_utc: label_now(),
        command: args.command.clone(),
        switches: None,
        pre_launch,
        scene_draws: Some(args.scene_draws),
        loading_draws: Some(args.loading_draws),
        ..RunHeader::default()
    };
    let recorder = Recorder::new(out, header);

    // The job exists before the command does, and everything that the command
    // starts is in it.
    let job = Job::new().context("cannot create the job object")?;
    let mut child = Command::new(&args.command[0])
        .args(&args.command[1..])
        .spawn()
        .with_context(|| format!("cannot start {}", args.command[0]))?;
    if let Err(error) = job.assign(HANDLE(child.as_raw_handle())) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow!(
            "cannot put {} into a job object: {error}",
            args.command[0]
        ));
    }
    println!(
        "bench: started {}; waiting for {}",
        args.command[0], args.process
    );
    // Validated: positive and finite.
    let deadline = started + positive_duration(args.process_wait).unwrap_or(Duration::MAX / 4);

    let mut session = Session::new(args, started, recorder);
    let mut measured: Option<ProcessHandle> = None;
    let mut attached_before = false;
    let outcome = loop {
        let pid = match wait_for_process(args, &job, &mut child, deadline) {
            Waited::Found(pid) => pid,
            Waited::Gave(outcome) => break outcome,
        };
        let process = match ProcessHandle::open(pid) {
            Ok(process) => process,
            Err(error) => {
                // A process that is still there but cannot be opened ends the
                // run; one that exited between the list and the open (a
                // helper, say) is looked for again.
                if candidates(&args.process, &job, args.attach_any).contains(&pid) {
                    break Outcome::incomplete(format!("cannot open process {pid}: {error}"));
                }
                continue;
            }
        };
        println!("bench: {} is process {pid}", args.process);
        // A named log file is one file for the whole run: its follower goes
        // on where it was. The log of a process in a log folder is found by
        // the pid.
        if !(attached_before && args.log_file.is_some()) {
            session.attach(log_follower_for(args, before.clone(), pid));
        }
        attached_before = true;
        match session.drive(&process, &steps)? {
            Driven::Over(outcome) => {
                measured = Some(process);
                break outcome;
            }
            Driven::ExitedBeforeScene { frames_seen } => {
                if may_look_again(args, &job, frames_seen, deadline) {
                    println!(
                        "bench: process {pid} exited before the scene; \
                         looking for another process of {}",
                        args.process
                    );
                    continue;
                }
                break Outcome::incomplete("process exited early");
            }
        }
    };
    let concluded = conclude(&mut session.recorder, &outcome, args);
    // Whatever happened, nothing that the run started must be left running.
    wind_down(args, &job, &mut child, measured.as_ref());
    concluded
    // `job` is dropped here, which ends whatever is still in it.
}

/// The follower of the run's log: the named file if one was given, else the
/// `play-<date>-<pid>.log` of process `pid` in the log folder.
fn log_follower_for(args: &BenchArgs, before: LogSnapshot, pid: u32) -> LogFollower {
    match (&args.log_file, &args.log_dir) {
        (Some(file), _) => LogFollower::for_file(file.clone()),
        (None, Some(dir)) => LogFollower::new(dir.clone(), before, pid),
        // The command line needs one of the two; this is a folder with no
        // log in it.
        (None, None) => LogFollower::new(PathBuf::new(), before, pid),
    }
}

/// Writes the `End` record and maps the outcome to an exit code.
fn conclude(
    recorder: &mut Recorder<File>,
    outcome: &Outcome,
    args: &BenchArgs,
) -> anyhow::Result<u8> {
    recorder
        .write(Record::End {
            complete: outcome.complete,
            reason: outcome.reason.clone(),
        })
        .with_context(|| format!("cannot write {}", args.out.display()))?;
    if outcome.complete {
        println!("bench: run complete; record in {}", args.out.display());
        Ok(EXIT_COMPLETE)
    } else {
        eprintln!(
            "bench: run incomplete ({}); record in {}",
            outcome.reason,
            args.out.display()
        );
        Ok(EXIT_INCOMPLETE)
    }
}

/// Creates `path` empty, and its folder if needed.
fn create_file(path: &Path) -> anyhow::Result<File> {
    if let Some(folder) = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
    {
        fs::create_dir_all(folder)
            .with_context(|| format!("cannot create the folder {}", folder.display()))?;
    }
    File::create(path).with_context(|| format!("cannot create {}", path.display()))
}

/// Refuses to replace a run file that holds something, unless told to.
fn ensure_out_is_free(path: &Path, overwrite: bool) -> anyhow::Result<()> {
    let holds_something = fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    if holds_something && !overwrite {
        bail!(
            "{} already holds a run; use another label, or pass --overwrite to replace it",
            path.display()
        );
    }
    Ok(())
}

/// The wall-clock time as the label of the run.
#[allow(clippy::disallowed_methods)]
fn label_now() -> String {
    // A label only: nothing is measured with it.
    utc_label(std::time::SystemTime::now())
}

/// A warning if the machine is short of memory before the launch: free RAM
/// or the room left under the commit limit below `min_mb`. A run that starts
/// like that pages, and its frame times include the paging.
fn low_memory_warning(sample: &SystemSample, min_mb: u64) -> Option<String> {
    let headroom = sample.commit_limit_mb.saturating_sub(sample.commit_used_mb);
    if sample.avail_phys_mb >= min_mb && headroom >= min_mb {
        return None;
    }
    Some(format!(
        "before the launch only {} MB of RAM are free and {} MB are left under the commit \
         limit of {} MB (the warning is below {min_mb} MB); a run that starts like this \
         pages, and its frame times include that",
        sample.avail_phys_mb, headroom, sample.commit_limit_mb
    ))
}

/// What the wait for the process came to.
#[derive(Debug, PartialEq, Eq)]
enum Waited {
    /// The pid of the process to measure.
    Found(u32),
    /// The run ends here, with this outcome.
    Gave(Outcome),
}

/// The pids of the processes with image name `image` that may be measured: the
/// ones in `job`, or any if `attach_any`.
fn candidates(image: &str, job: &Job, attach_any: bool) -> Vec<u32> {
    find_pids_by_exe_name(image)
        .into_iter()
        .filter(|&pid| attach_any || job.contains(pid))
        .collect()
}

/// Of several candidates, the one with the most private memory: a wrapper that
/// stays next to the real program is smaller than it. Ties go to the first.
fn choose(found: &[u32]) -> Option<(u32, Vec<u32>)> {
    let size = |pid: u32| sample_process(pid).map_or(0, |sample| sample.private_mb);
    let best = found
        .iter()
        .copied()
        .enumerate()
        .max_by_key(|&(index, pid)| (size(pid), std::cmp::Reverse(index)))
        .map(|(_, pid)| pid)?;
    Some((best, found.iter().copied().filter(|&p| p != best).collect()))
}

/// Waits for a process of the image to appear in the job, until `deadline`.
/// Gives up early if the command has exited with an error and nothing is left
/// running in the job that could still start the program. A command that exits
/// with success is waited for to the end: a launcher may exit after it has
/// started the program.
fn wait_for_process(args: &BenchArgs, job: &Job, child: &mut Child, deadline: Instant) -> Waited {
    let mut failed_since: Option<Instant> = None;
    loop {
        if interrupt::requested() {
            return Waited::Gave(Outcome::incomplete("interrupted"));
        }
        let found = candidates(&args.process, job, args.attach_any);
        if let Some((pid, others)) = choose(&found) {
            if !others.is_empty() {
                println!(
                    "bench: {} processes of {}; measuring {pid} (the largest), not {others:?}",
                    found.len(),
                    args.process
                );
            }
            return Waited::Found(pid);
        }
        let now = Instant::now();
        match child.try_wait() {
            Ok(Some(status)) if !status.success() && job.active_processes() == 0 => {
                let since = *failed_since.get_or_insert(now);
                if now.duration_since(since) >= FAILED_COMMAND_GRACE {
                    return Waited::Gave(Outcome::incomplete(format!(
                        "command exited with code {} before the process appeared",
                        exit_code_text(status)
                    )));
                }
            }
            _ => failed_since = None,
        }
        let left = deadline.saturating_duration_since(now);
        if left.is_zero() {
            return Waited::Gave(Outcome::incomplete("process never appeared"));
        }
        thread::sleep(PROCESS_POLL.min(left));
    }
}

fn exit_code_text(status: ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
}

/// Whether to look for another process of the image after the one that was
/// measured exited before the scene started. That is a helper that a launcher
/// ran before the real program, unless the real one died while it was loading:
/// it is looked for if the time to find the process is not used up, and
/// - no frame line was recorded from it (a helper writes none), and something
///   in the job is still running that can start the program; or
/// - another process of the image is there already.
fn may_look_again(args: &BenchArgs, job: &Job, frames_seen: bool, deadline: Instant) -> bool {
    if Instant::now() >= deadline {
        return false;
    }
    if !candidates(&args.process, job, args.attach_any).is_empty() {
        return true;
    }
    if frames_seen {
        return false;
    }
    // With nothing alive in the job, nothing can start the program any more.
    args.attach_any || job.active_processes() > 0
}

/// Ends the run's processes: the measured one is asked to close and, if it
/// does not, terminated; so is any other process of the image in the job; the
/// command is given a moment to end by itself. After an interruption all of
/// it is ended at once. Whatever is left is ended when the job closes.
fn wind_down(args: &BenchArgs, job: &Job, child: &mut Child, measured: Option<&ProcessHandle>) {
    if interrupt::requested() {
        job.terminate();
        return;
    }
    if let Some(process) = measured {
        report_shutdown(args, process.shut_down(CLOSE_GRACE));
    }
    let measured_pid = measured.map(ProcessHandle::pid);
    for pid in find_pids_by_exe_name(&args.process) {
        if Some(pid) == measured_pid || !job.contains(pid) {
            continue;
        }
        if let Ok(other) = ProcessHandle::open(pid) {
            report_shutdown(args, other.shut_down(CLOSE_GRACE));
        }
    }
    let waited = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if waited.elapsed() >= COMMAND_EXIT_GRACE {
            println!(
                "bench: the command is still running {} s after the process; ending it",
                COMMAND_EXIT_GRACE.as_secs()
            );
            break;
        }
        thread::sleep(PROCESS_POLL);
    }
}

fn report_shutdown(args: &BenchArgs, shutdown: Shutdown) {
    match shutdown {
        Shutdown::AlreadyGone | Shutdown::Exited => {}
        Shutdown::Terminated => eprintln!(
            "bench: {} did not exit within {} s of the close request and was terminated",
            args.process,
            CLOSE_GRACE.as_secs()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::SystemTime;

    /// A job with a console program of the given image in it: `ping`.
    struct Fixture {
        job: Job,
        child: Child,
    }

    impl Fixture {
        fn with(program: &str, args: &[&str]) -> Self {
            let job = Job::new().expect("job");
            let child = Command::new(program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the program");
            job.assign(HANDLE(child.as_raw_handle())).expect("assign");
            Self { job, child }
        }

        fn ping() -> Self {
            Self::with("ping", &["-n", "30", "127.0.0.1"])
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn args_measuring(dir: &Path, image: &str) -> BenchArgs {
        let mut args = args_for(dir);
        args.process = image.into();
        args
    }

    #[test]
    fn waiting_for_a_process_that_does_not_exist_times_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_measuring(dir.path(), "no-such-image-8b1f.exe");
        let mut fixture = Fixture::ping();
        let started = Instant::now();
        let waited = wait_for_process(
            &args,
            &fixture.job,
            &mut fixture.child,
            started + Duration::from_millis(200),
        );
        assert_eq!(
            waited,
            Waited::Gave(Outcome::incomplete("process never appeared"))
        );
        assert!(started.elapsed() >= Duration::from_millis(200));
        // Only a bound against a hang: the wait ends at its deadline.
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_process_of_the_image_in_the_job_is_found() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_measuring(dir.path(), "ping.exe");
        let mut fixture = Fixture::ping();
        let pid = fixture.child.id();
        let waited = wait_for_process(
            &args,
            &fixture.job,
            &mut fixture.child,
            Instant::now() + Duration::from_secs(10),
        );
        assert_eq!(waited, Waited::Found(pid));
    }

    /// A program that is running outside every job, under an image name of its
    /// own, ended when this is dropped.
    struct Outside {
        child: Child,
    }

    impl Outside {
        /// Starts a copy of `ping` named `image` in `dir`.
        fn start(dir: &Path, image: &str) -> Self {
            let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            let source = Path::new(&root).join("System32").join("PING.EXE");
            let copy = dir.join(image);
            fs::copy(&source, &copy).expect("copy ping under its own name");
            let child = Command::new(&copy)
                .args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the copy");
            Self { child }
        }
    }

    impl Drop for Outside {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[test]
    fn a_process_of_the_image_outside_the_job_is_not_found_unless_attach_any() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The image is a copy of ping under a name made from this process's id,
        // so no other process on the machine has it. (This test used to look
        // for its own test binary, whose name is the same in every checkout: a
        // second checkout running the same tests at the same time made
        // `attach_any` find that process instead, and the test failed at random.)
        let image = format!("scarturtlett-bench-outside-{}.exe", std::process::id());
        let outside = Outside::start(dir.path(), &image);
        let mut args = args_measuring(dir.path(), &image);
        // The job holds a ping of another image; the copy is not in it.
        let mut fixture = Fixture::ping();
        // Nothing is found, so the wait runs to its deadline: a short deadline
        // is enough, and a slow machine cannot make it fail (a deadline that has
        // passed still leaves the one look the loop makes first, and only a bug
        // that finds the process outside the job can change the answer).
        let soon = Instant::now() + Duration::from_millis(200);
        assert_eq!(
            wait_for_process(&args, &fixture.job, &mut fixture.child, soon),
            Waited::Gave(Outcome::incomplete("process never appeared"))
        );
        // Found is what must happen. How long the look takes on a loaded
        // machine, and how long the copy takes to start, is not what is tested:
        // the wait polls and returns the moment the process is seen, so the
        // deadline is only a bound against a hang.
        args.attach_any = true;
        let patient = Instant::now() + Duration::from_secs(60);
        assert_eq!(
            wait_for_process(&args, &fixture.job, &mut fixture.child, patient),
            Waited::Found(outside.child.id())
        );
    }

    #[test]
    fn a_command_that_failed_and_left_nothing_running_ends_the_wait_with_its_code() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_measuring(dir.path(), "no-such-image-8b1f.exe");
        let mut fixture = Fixture::with("cmd", &["/c", "exit 7"]);
        let started = Instant::now();
        let waited = wait_for_process(
            &args,
            &fixture.job,
            &mut fixture.child,
            started + Duration::from_secs(60),
        );
        assert_eq!(
            waited,
            Waited::Gave(Outcome::incomplete(
                "command exited with code 7 before the process appeared"
            ))
        );
        // Well under the 60 s deadline: it gave up on the command's exit code,
        // after its one second of grace, not at the deadline.
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_command_that_exited_with_success_is_waited_for_to_the_deadline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_measuring(dir.path(), "no-such-image-8b1f.exe");
        let mut fixture = Fixture::with("cmd", &["/c", "exit 0"]);
        let started = Instant::now();
        let waited = wait_for_process(
            &args,
            &fixture.job,
            &mut fixture.child,
            started + Duration::from_millis(2500),
        );
        assert_eq!(
            waited,
            Waited::Gave(Outcome::incomplete("process never appeared"))
        );
        assert!(started.elapsed() >= Duration::from_millis(2500));
    }

    #[test]
    fn of_several_candidates_the_one_with_the_most_private_memory_is_chosen() {
        assert_eq!(choose(&[]), None);
        assert_eq!(choose(&[4_000_000_000]), Some((4_000_000_000, vec![])));
        // This test program holds more private memory than a ping does.
        let ping = Fixture::ping();
        let (me, other) = (std::process::id(), ping.child.id());
        assert_eq!(choose(&[other, me]), Some((me, vec![other])));
        assert_eq!(choose(&[me, other]), Some((me, vec![other])));
        // Without a size for either (a pid that does not exist), the first.
        assert_eq!(
            choose(&[u32::MAX - 1, u32::MAX - 2]),
            Some((u32::MAX - 1, vec![u32::MAX - 2]))
        );
    }

    #[test]
    fn looking_again_needs_budget_and_either_another_process_or_a_job_that_is_alive() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut args = args_measuring(dir.path(), "no-such-image-8b1f.exe");
        let later = Instant::now() + Duration::from_secs(60);
        let before = Instant::now() - Duration::from_secs(1);
        let alive = Fixture::ping();
        // Nothing seen from the process, something alive in the job: look again.
        assert!(may_look_again(&args, &alive.job, false, later));
        // The time is up.
        assert!(!may_look_again(&args, &alive.job, false, before));
        // Frame lines were recorded, so it was the real program, and it died.
        assert!(!may_look_again(&args, &alive.job, true, later));
        // Nothing is alive in the job that could start another.
        let empty = Job::new().expect("job");
        assert!(!may_look_again(&args, &empty, false, later));
        // Unless a process outside the job may be attached.
        args.attach_any = true;
        assert!(may_look_again(&args, &empty, false, later));
        // Another process of the image is already there: look at it, even
        // after frame lines.
        let me = std::env::current_exe().expect("own path");
        args.process = me
            .file_name()
            .and_then(|n| n.to_str())
            .expect("name")
            .to_owned();
        assert!(may_look_again(&args, &empty, true, later));
    }

    #[test]
    fn create_file_makes_the_folder_and_empties_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("run.jsonl");
        fs::write(&path, "old").expect("write");
        create_file(&path).expect("create");
        assert_eq!(fs::read_to_string(&path).expect("read"), "");
        let nested = dir.path().join("a").join("b").join("run.jsonl");
        create_file(&nested).expect("create with folders");
        assert!(nested.is_file());
    }

    #[test]
    fn a_run_file_that_holds_something_is_kept_unless_overwrite_is_given() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("run.jsonl");
        // Missing or empty: free.
        ensure_out_is_free(&path, false).expect("missing");
        fs::write(&path, "").expect("write");
        ensure_out_is_free(&path, false).expect("empty");
        // Holding a run: refused, and the message names the way out.
        fs::write(&path, "{}\n").expect("write");
        let error = ensure_out_is_free(&path, false).expect_err("refused");
        assert!(error.to_string().contains("--overwrite"), "{error}");
        ensure_out_is_free(&path, true).expect("overwrite");
        assert_eq!(fs::read_to_string(&path).expect("read"), "{}\n");
    }

    #[test]
    fn a_machine_short_of_memory_is_warned_about() {
        let sample = |avail: u64, used: u64| SystemSample {
            commit_used_mb: used,
            commit_limit_mb: 46_584,
            avail_phys_mb: avail,
        };
        // Plenty of both.
        assert_eq!(low_memory_warning(&sample(9000, 20_000), 4096), None);
        // The reference layer's start in the first measurements: 601 MB free,
        // 850 MB under the limit.
        let warning = low_memory_warning(&sample(601, 45_734), 4096).expect("warned");
        assert!(
            warning.contains("601") && warning.contains("850"),
            "{warning}"
        );
        // Either one low is enough.
        assert!(low_memory_warning(&sample(9000, 45_734), 4096).is_some());
        assert!(low_memory_warning(&sample(601, 20_000), 4096).is_some());
        // A used charge above the limit does not underflow.
        assert!(low_memory_warning(&sample(9000, 50_000), 4096).is_some());
        // A limit of zero turns the warning off.
        assert_eq!(low_memory_warning(&sample(0, 0), 0), None);
    }

    #[test]
    fn a_run_that_does_not_complete_exits_with_3_and_writes_the_end_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_for(dir.path());
        let mut recorder = recorder_for(&args);
        let outcome = Outcome::incomplete("process never appeared");
        let code = conclude(&mut recorder, &outcome, &args).expect("conclude");
        assert_eq!(code, EXIT_INCOMPLETE);
        let records = scarturtlett_metrics::read_run(&args.out).expect("read");
        assert!(matches!(records.first(), Some(Record::Header(_))));
        assert_eq!(
            records.last(),
            Some(&Record::End {
                complete: false,
                reason: "process never appeared".into()
            })
        );
    }

    #[test]
    fn a_complete_run_exits_with_0() {
        let dir = tempfile::tempdir().expect("tempdir");
        let args = args_for(dir.path());
        let mut recorder = recorder_for(&args);
        let code = conclude(&mut recorder, &Outcome::finished(), &args).expect("conclude");
        assert_eq!(code, EXIT_COMPLETE);
    }

    #[test]
    fn a_named_log_file_is_followed_and_a_log_folder_is_searched_by_pid() {
        use clap::Parser;
        #[derive(Debug, Parser)]
        struct Wrapper {
            #[command(flatten)]
            bench: BenchArgs,
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let named = dir.path().join("layer.log");
        let by_file = |log_flag: [&str; 2]| {
            let mut line = vec![
                "bench",
                "--label",
                "t",
                "--layer",
                "fake",
                "--process",
                "x.exe",
                "--out",
                "run.jsonl",
                "--seconds",
                "1",
            ];
            line.extend(log_flag);
            line.extend(["--", "cmd"]);
            Wrapper::try_parse_from(line).expect("parse").bench
        };

        // A named file: the pid does not matter and the name is free.
        let args = by_file(["--log-file", named.to_str().expect("utf-8 path")]);
        fs::write(&named, "line one\n").expect("write");
        let mut follower = log_follower_for(&args, LogSnapshot::default(), 4242);
        assert_eq!(follower.poll(), ["line one"]);

        // A log folder: only the file of the pid is read.
        let args = by_file(["--log-dir", dir.path().to_str().expect("utf-8 path")]);
        fs::write(dir.path().join("play-1-4242.log"), "of the pid\n").expect("write");
        let mut follower = log_follower_for(&args, LogSnapshot::default(), 4242);
        assert_eq!(follower.poll(), ["of the pid"]);
    }

    #[allow(clippy::disallowed_methods)]
    fn recorder_for(args: &BenchArgs) -> Recorder<File> {
        let header = RunHeader {
            label: "t".into(),
            layer: "fake".into(),
            route: "none".into(),
            started_utc: utc_label(SystemTime::now()),
            command: args.command.clone(),
            ..RunHeader::default()
        };
        Recorder::new(create_file(&args.out).expect("create"), header)
    }

    fn args_for(dir: &Path) -> BenchArgs {
        use clap::Parser;
        #[derive(Debug, Parser)]
        struct Wrapper {
            #[command(flatten)]
            bench: BenchArgs,
        }
        let out = dir.join("run.jsonl");
        let args = [
            "bench",
            "--label",
            "t",
            "--layer",
            "fake",
            "--process",
            "x.exe",
            "--log-dir",
            "logs",
            "--out",
            out.to_str().expect("utf-8 path"),
            "--seconds",
            "1",
            "--",
            "cmd",
        ];
        Wrapper::try_parse_from(args).expect("parse").bench
    }
}
