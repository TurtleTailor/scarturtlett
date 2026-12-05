//! Samplers: process and system memory through Win32, the GPU as a whole
//! through `nvidia-smi`, and the GPU memory of one process through the
//! performance counters.
//!
//! The GPU samplers can be slow (a program is started; the counters can take a
//! moment), so a one-second tick does not call them: [`BackgroundSampler`] runs
//! one on a thread of its own and a tick reads the latest finished sample, with
//! its age.
//!
//! Every wait in this module is measured with [`std::time::Instant`], a
//! monotonic clock, so a change of the wall clock cannot stretch or cut a
//! timeout.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
    PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::sample::{GpuSample, ProcessSample, SystemSample, parse_nvidia_smi_csv};

mod background;
mod process_gpu;

pub use background::{BackgroundSampler, Cancel, MAX_SAMPLE_AGE, Reading, SamplerOptions};
pub use process_gpu::sample_process_gpu;

const MIB: u64 = 1024 * 1024;

/// How often a running child is checked while waiting for it.
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How long to wait for the output of a child that has already exited. A
/// grandchild that inherited the pipe could otherwise hold it open forever.
const OUTPUT_GRACE: Duration = Duration::from_secs(1);

const NVIDIA_SMI: &str = "nvidia-smi";
const NVIDIA_SMI_ARGS: [&str; 2] = [
    "--query-gpu=memory.total,memory.used,utilization.gpu,power.draw,temperature.gpu",
    "--format=csv,noheader,nounits",
];

/// A Win32 handle that is closed when dropped.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful Win32 call, this
        // guard is its only owner, and it is closed exactly once, here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Reads the memory of process `pid`. `None` if the process does not exist or
/// cannot be queried.
pub fn sample_process(pid: u32) -> Option<ProcessSample> {
    // SAFETY: plain call with a desired-access mask and a pid; it has no
    // pointer arguments and returns an error for a pid that does not exist.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let process = OwnedHandle(handle);

    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `process` is a valid open handle. `counters` is a live,
    // writable PROCESS_MEMORY_COUNTERS_EX, whose layout starts with
    // PROCESS_MEMORY_COUNTERS, and `size` is its exact byte size, so the
    // call writes only inside it.
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            process.0,
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
    };
    ok.as_bool().then_some(ProcessSample {
        private_mb: counters.PrivateUsage as u64 / MIB,
        working_set_mb: counters.WorkingSetSize as u64 / MIB,
    })
}

/// Reads the memory of the whole machine. `None` if the system call fails,
/// which it only does for a wrong structure size: a sample of zeros would look
/// like data.
pub fn sample_system() -> Option<SystemSample> {
    let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
    let mut info = PERFORMANCE_INFORMATION {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `info` is a live, writable PERFORMANCE_INFORMATION and `size`
    // is its exact byte size, so the call writes only inside it.
    let ok = unsafe { K32GetPerformanceInfo(&raw mut info, size) };
    if !ok.as_bool() {
        return None;
    }
    let mb = |pages: usize| pages as u64 * info.PageSize as u64 / MIB;
    Some(SystemSample {
        commit_used_mb: mb(info.CommitTotal),
        commit_limit_mb: mb(info.CommitLimit),
        avail_phys_mb: mb(info.PhysicalAvailable),
    })
}

/// Reads the first NVIDIA GPU by running `nvidia-smi`. `None` if the program
/// is missing, fails, reports a field as unavailable, or does not finish
/// within `timeout`, in which case it is killed.
pub fn sample_gpu(timeout: Duration) -> Option<GpuSample> {
    sample_gpu_with(NVIDIA_SMI, timeout, None)
}

/// Like [`sample_gpu`], but ends at once, killing `nvidia-smi` if it is running,
/// when `cancel` is set: for a sampler on a thread that is being stopped.
pub fn sample_gpu_with_cancel(timeout: Duration, cancel: &Cancel) -> Option<GpuSample> {
    sample_gpu_with(NVIDIA_SMI, timeout, Some(cancel))
}

fn sample_gpu_with(program: &str, timeout: Duration, cancel: Option<&Cancel>) -> Option<GpuSample> {
    let output = run_capture(program, &NVIDIA_SMI_ARGS, timeout, cancel)?;
    // One line per GPU; the first is the one that is sampled.
    let first = output.lines().find(|line| !line.trim().is_empty())?;
    parse_nvidia_smi_csv(first)
}

/// The pid of the first process whose image name is `name`, compared without
/// regard to case, as in the details tab of the task manager.
pub fn find_pid_by_exe_name(name: &str) -> Option<u32> {
    find_pids_by_exe_name(name).first().copied()
}

/// The pids of every process whose image name is `name`, compared without
/// regard to case, in the order of the process snapshot. Empty if there is none
/// or if the list could not be read.
pub fn find_pids_by_exe_name(name: &str) -> Vec<u32> {
    let mut found = Vec::new();
    if name.is_empty() {
        return found;
    }
    let wanted = name.to_lowercase();
    // SAFETY: plain call with a flag mask and a pid; it has no pointer
    // arguments and returns an error instead of a handle on failure.
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return found;
    };
    let snapshot = OwnedHandle(snapshot);

    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snapshot` is a valid snapshot handle and `entry` is a live,
    // writable PROCESSENTRY32W whose `dwSize` is set, as the call requires.
    let mut more = unsafe { Process32FirstW(snapshot.0, &raw mut entry) }.is_ok();
    while more {
        let image = &entry.szExeFile;
        let len = image.iter().position(|&c| c == 0).unwrap_or(image.len());
        if String::from_utf16_lossy(&image[..len]).to_lowercase() == wanted {
            found.push(entry.th32ProcessID);
        }
        // SAFETY: same handle and entry as above, still valid and writable.
        more = unsafe { Process32NextW(snapshot.0, &raw mut entry) }.is_ok();
    }
    found
}

/// Runs `program` with `args` and returns what it wrote to standard output,
/// if it exited successfully within `timeout`. A program that does not exist,
/// fails, or overruns (it is then killed) gives `None`, and so does one that is
/// still running when `cancel` is set (it is killed too).
fn run_capture(
    program: &str,
    args: &[&str],
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Option<String> {
    if cancel.is_some_and(Cancel::is_cancelled) {
        return None;
    }
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .ok()?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    // The pipe is drained on another thread, so a child that writes more than
    // the pipe buffer holds cannot block before it exits. If the child times
    // out, the thread ends by itself when the killed child's pipe closes.
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });

    let status = wait_with_timeout(&mut child, timeout, cancel)?;
    if !status.success() {
        return None;
    }
    let bytes = receiver.recv_timeout(OUTPUT_GRACE).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Waits for `child` to exit for at most `timeout`. On overrun, or as soon as
/// `cancel` is set, the child is killed and reaped, and the result is `None`.
fn wait_with_timeout(
    child: &mut Child,
    timeout: Duration,
    cancel: Option<&Cancel>,
) -> Option<ExitStatus> {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {}
            Err(_) => break,
        }
        let elapsed = started.elapsed();
        if elapsed >= timeout {
            break;
        }
        let nap = POLL_INTERVAL.min(timeout - elapsed);
        match cancel {
            // Wakes at once when the cancel is set.
            Some(cancel) => {
                if cancel.wait(nap) {
                    break;
                }
            }
            None => thread::sleep(nap),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process_has_memory() {
        // A test process that runs on one thread holds less than 1 MiB of
        // private memory, which rounds down to 0, so hold some on purpose.
        let ballast = vec![1_u8; 8 * 1024 * 1024];
        let sample = sample_process(std::process::id()).expect("own process can be sampled");
        std::hint::black_box(&ballast);
        assert!(sample.private_mb > 0);
        assert!(sample.working_set_mb > 0);
    }

    #[test]
    fn missing_process_is_none() {
        assert_eq!(sample_process(u32::MAX), None);
    }

    #[test]
    fn system_commit_is_sane() {
        let sample = sample_system().expect("the system call works");
        assert!(sample.commit_used_mb > 0);
        assert!(sample.commit_limit_mb >= sample.commit_used_mb);
        assert!(sample.avail_phys_mb > 0);
    }

    #[test]
    fn gpu_sampler_times_out() {
        let started = Instant::now();
        assert_eq!(sample_gpu(Duration::from_millis(0)), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    // Beyond the brief: the timeout path, a missing program and the real GPU.

    #[test]
    fn a_child_that_outlives_the_timeout_is_killed() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("ping is part of Windows");
        let started = Instant::now();
        assert_eq!(
            wait_with_timeout(&mut child, Duration::from_millis(200), None),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let status = child.try_wait().expect("child state is readable");
        assert!(
            status.is_some(),
            "the child must have been killed and reaped"
        );
    }

    #[test]
    fn a_child_that_finishes_in_time_reports_its_output() {
        let out = run_capture(
            "cmd",
            &["/C", "echo", "hello"],
            Duration::from_secs(10),
            None,
        );
        assert_eq!(out.as_deref().map(str::trim), Some("hello"));
    }

    #[test]
    fn a_child_that_fails_has_no_output() {
        assert_eq!(
            run_capture("cmd", &["/C", "exit", "3"], Duration::from_secs(10), None),
            None
        );
    }

    #[test]
    fn a_missing_program_is_none() {
        let program = "scarturtlett-metrics-no-such-program";
        assert_eq!(sample_gpu_with(program, Duration::from_secs(1), None), None);
        assert_eq!(
            run_capture(program, &[], Duration::from_secs(1), None),
            None
        );
    }

    // Cancelling a sample: the child is ended at once, never left behind.

    /// A copy of `ping.exe` under an image name of its own, so that a test can
    /// tell whether a process that it ran is still there without being
    /// confused by other tests that run `ping`.
    fn private_ping(dir: &std::path::Path) -> std::path::PathBuf {
        let system = std::env::var_os("SystemRoot").expect("Windows sets SystemRoot");
        let original = std::path::Path::new(&system)
            .join("System32")
            .join("PING.EXE");
        let copy = dir.join(format!(
            "scarturtlett-metrics-cancel-{}.exe",
            std::process::id()
        ));
        std::fs::copy(original, &copy).expect("copy ping");
        copy
    }

    #[test]
    fn a_cancel_that_arrives_while_waiting_ends_the_child_at_once() {
        let mut child = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("ping is part of Windows");
        let cancel = Cancel::new();
        let canceller = cancel.clone();
        let later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let started = Instant::now();
        // A timeout far beyond what the test can wait for.
        let status = wait_with_timeout(&mut child, Duration::from_secs(600), Some(&cancel));
        later.join().expect("the canceller ends");
        assert_eq!(status, None);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(
            child.try_wait().expect("child state is readable").is_some(),
            "the child must have been killed and reaped"
        );
    }

    #[test]
    fn a_program_that_is_run_for_a_cancelled_sample_leaves_no_process_behind() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = private_ping(dir.path());
        let image = program
            .file_name()
            .and_then(|name| name.to_str())
            .expect("utf-8 name")
            .to_owned();
        let cancel = Cancel::new();
        let canceller = cancel.clone();
        let later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            canceller.cancel();
        });
        let started = Instant::now();
        let output = run_capture(
            program.to_str().expect("utf-8 path"),
            &["-n", "30", "127.0.0.1"],
            Duration::from_secs(600),
            Some(&cancel),
        );
        later.join().expect("the canceller ends");
        assert_eq!(output, None);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(
            find_pids_by_exe_name(&image).is_empty(),
            "the program is still running after the cancel"
        );
    }

    #[test]
    fn a_sample_that_is_cancelled_before_it_starts_runs_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let program = private_ping(dir.path());
        let cancel = Cancel::new();
        cancel.cancel();
        let started = Instant::now();
        assert_eq!(
            run_capture(
                program.to_str().expect("utf-8 path"),
                &["-n", "30", "127.0.0.1"],
                Duration::from_secs(600),
                Some(&cancel)
            ),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            sample_gpu_with_cancel(Duration::from_secs(20), &cancel),
            None
        );
    }

    #[test]
    fn the_real_gpu_sampler_stops_with_its_background_thread() {
        // The sampler of the bench, with `nvidia-smi` or without it: stopping
        // takes a moment and leaves nothing running.
        let mut sampler =
            BackgroundSampler::spawn("gpu-test", SamplerOptions::default(), None, |cancel| {
                sample_gpu_with_cancel(Duration::from_secs(20), cancel)
            });
        thread::sleep(Duration::from_millis(30));
        let started = Instant::now();
        assert!(sampler.stop());
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn gpu_sampler_reads_nvidia_smi_when_it_is_installed() {
        // `None` is legitimate on a machine without an NVIDIA driver, so this
        // only checks the values when a sample comes back.
        if let Some(gpu) = sample_gpu(Duration::from_secs(20)) {
            println!("sampled GPU: {gpu:?}");
            assert!(gpu.vram_total_mb > 0);
            assert!(gpu.vram_used_mb <= gpu.vram_total_mb);
            assert!(gpu.util_pct <= 100);
        }
    }

    #[test]
    fn find_pid_by_exe_name_finds_the_test_process_ignoring_case() {
        let exe = std::env::current_exe().expect("own path is known");
        let name = exe
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf-8 name");
        assert!(find_pid_by_exe_name(name).is_some());
        assert!(find_pid_by_exe_name(&name.to_uppercase()).is_some());
    }

    #[test]
    fn find_pid_by_exe_name_of_an_unknown_image_is_none() {
        assert_eq!(
            find_pid_by_exe_name("scarturtlett-metrics-no-such-image.exe"),
            None
        );
        assert_eq!(find_pid_by_exe_name(""), None);
        assert!(find_pids_by_exe_name("scarturtlett-metrics-no-such-image.exe").is_empty());
        assert!(find_pids_by_exe_name("").is_empty());
    }

    #[test]
    fn find_pids_by_exe_name_lists_every_process_of_the_image() {
        let exe = std::env::current_exe().expect("own path is known");
        let name = exe
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf-8 name");
        let me = std::process::id();
        assert!(find_pids_by_exe_name(name).contains(&me));
        assert!(find_pids_by_exe_name(&name.to_uppercase()).contains(&me));
        // Two programs of the same image: both are listed.
        let start = || {
            Command::new("ping")
                .args(["-n", "20", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .expect("ping is part of Windows")
        };
        let (mut first, mut second) = (start(), start());
        let listed = find_pids_by_exe_name("ping.exe");
        let both = listed.contains(&first.id()) && listed.contains(&second.id());
        let _ = first.kill();
        let _ = second.kill();
        let _ = first.wait();
        let _ = second.wait();
        assert!(both, "listed: {listed:?}");
    }
}
