//! The job object that holds the command `bench` starts.
//!
//! `bench` starts the command inside a Windows job object, and only ever
//! looks at, samples or ends processes that are in it. A launcher that starts a
//! short helper of the same image first, a program that the maintainer starts by
//! hand while a run is waiting, and a program of the same name that was already
//! running are all told apart by one question: is the process in the job?
//!
//! The job is created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so when the
//! last handle to it closes (the end of the run, a panic, a crash or the end
//! of the `bench` process by any means) Windows ends every process still in
//! it. Nothing is left running that `bench` started.
//!
//! The command is assigned to the job right after it is spawned, so a child
//! that it starts in the very first instants (before the assignment) is not in
//! the job; a launcher is not expected to do that.

use std::io;
use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::core::{BOOL, PCWSTR};

/// A job object whose processes are ended when it is closed.
#[derive(Debug)]
pub struct Job {
    handle: HANDLE,
}

impl Job {
    /// Creates an anonymous job that ends its processes when it closes.
    pub fn new() -> io::Result<Self> {
        // SAFETY: no security attributes and no name: an anonymous job with
        // the default security; the call has no pointer arguments to check.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }?;
        let job = Self { handle };
        let info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation:
                windows::Win32::System::JobObjects::JOBOBJECT_BASIC_LIMIT_INFORMATION {
                    LimitFlags: JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    ..Default::default()
                },
            ..Default::default()
        };
        // SAFETY: `job.handle` is a valid job handle; `info` is a live
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION, the structure that the class
        // `JobObjectExtendedLimitInformation` takes, and its exact size is
        // passed.
        unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }?;
        Ok(job)
    }

    /// Puts the process that `process` is a handle of (with the rights to set
    /// its quota and to terminate it, as a child handle from `spawn` has) into
    /// the job. Its children, from then on, are in it too.
    pub fn assign(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: both handles are valid; the call has no pointer arguments.
        unsafe { AssignProcessToJobObject(self.handle, process) }.map_err(io::Error::from)
    }

    /// True if process `pid` is in the job. A process that cannot be opened or
    /// that has exited is not.
    pub fn contains(&self, pid: u32) -> bool {
        // SAFETY: plain call with an access mask and a pid; it has no pointer
        // arguments and returns an error for a pid that does not exist.
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let mut inside = BOOL(0);
        // SAFETY: `process` and `self.handle` are valid handles and `inside`
        // is a live, writable BOOL.
        let asked = unsafe { IsProcessInJob(process, Some(self.handle), &raw mut inside) };
        // SAFETY: `process` came from the successful OpenProcess above, and is
        // closed exactly once, here.
        let _ = unsafe { CloseHandle(process) };
        asked.is_ok() && inside.as_bool()
    }

    /// How many processes are in the job and have not exited.
    pub fn active_processes(&self) -> u32 {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: `self.handle` is a valid job handle and `info` is a live,
        // writable JOBOBJECT_BASIC_ACCOUNTING_INFORMATION of the size passed,
        // the structure that the class takes.
        let queried = unsafe {
            QueryInformationJobObject(
                Some(self.handle),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        };
        // If the job cannot be asked, assume that it is not empty: the caller
        // then waits instead of giving up.
        if queried.is_ok() {
            info.ActiveProcesses
        } else {
            1
        }
    }

    /// Ends every process in the job at once. The job stays open and usable.
    pub fn terminate(&self) {
        // SAFETY: `self.handle` is a valid job handle; no pointer arguments.
        let _ = unsafe { TerminateJobObject(self.handle, 1) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful CreateJobObjectW,
        // this value is its only owner, and it is closed exactly once, here.
        // Closing the last handle ends the processes in the job.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsRawHandle;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// A console program that runs for about half a minute and has no window.
    fn sleeper() -> Child {
        Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start ping")
    }

    struct KillOnDrop(Child);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let started = Instant::now();
        while !done() {
            if started.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    fn assign(job: &Job, child: &Child) {
        job.assign(HANDLE(child.as_raw_handle()))
            .expect("assign to the job");
    }

    #[test]
    fn a_process_in_the_job_is_in_it_and_one_outside_is_not() {
        let job = Job::new().expect("job");
        let inside = KillOnDrop(sleeper());
        let outside = KillOnDrop(sleeper());
        assign(&job, &inside.0);
        assert!(job.contains(inside.0.id()));
        assert!(!job.contains(outside.0.id()));
        assert!(!job.contains(std::process::id()));
        assert!(!job.contains(u32::MAX));
        assert_eq!(job.active_processes(), 1);
    }

    #[test]
    fn the_children_of_a_process_in_the_job_are_in_it_too() {
        let job = Job::new().expect("job");
        let parent = KillOnDrop(
            Command::new("cmd")
                .args(["/c", "ping -n 30 127.0.0.1 > nul"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .expect("start cmd"),
        );
        assign(&job, &parent.0);
        // The ping that cmd starts is not the parent, and is in the job.
        assert!(
            wait_until(Duration::from_secs(10), || job.active_processes() >= 2),
            "the child of cmd is not in the job: {} active",
            job.active_processes()
        );
        let pings = scarturtlett_metrics::find_pids_by_exe_name("ping.exe");
        assert!(pings.iter().any(|&pid| job.contains(pid)), "{pings:?}");
    }

    #[test]
    fn closing_the_job_ends_what_is_in_it() {
        let job = Job::new().expect("job");
        let mut child = sleeper();
        assign(&job, &child);
        assert!(child.try_wait().expect("state").is_none());
        drop(job);
        assert!(
            wait_until(Duration::from_secs(5), || child
                .try_wait()
                .expect("state")
                .is_some()),
            "the process outlived its job"
        );
    }

    #[test]
    fn terminate_ends_the_processes_and_leaves_the_job_usable() {
        let job = Job::new().expect("job");
        let mut child = sleeper();
        assign(&job, &child);
        job.terminate();
        assert!(wait_until(Duration::from_secs(5), || child
            .try_wait()
            .expect("state")
            .is_some()));
        assert!(wait_until(Duration::from_secs(5), || job
            .active_processes()
            == 0));
        // Another process can still be put into it.
        let other = KillOnDrop(sleeper());
        assign(&job, &other.0);
        assert_eq!(job.active_processes(), 1);
    }

    #[test]
    fn an_empty_job_has_no_active_processes() {
        let job = Job::new().expect("job");
        assert_eq!(job.active_processes(), 0);
    }
}
