//! Control of the measured process: is it alive, ask it to close, end it.

use std::io;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW,
    WM_CLOSE,
};
use windows::core::BOOL;

/// A handle on the process that bench measures. It is opened once, when the
/// process is found, and every later question goes through it, so a pid that
/// Windows hands to another process cannot be mistaken for this one.
#[derive(Debug)]
pub struct ProcessHandle {
    handle: HANDLE,
    pid: u32,
}

/// How [`ProcessHandle::shut_down`] ended the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shutdown {
    /// The process had already exited.
    AlreadyGone,
    /// The process exited by itself within the grace period, after the close
    /// request (if it had a window to send it to).
    Exited,
    /// The grace period ran out and the process was terminated.
    Terminated,
}

impl ProcessHandle {
    /// Opens process `pid` for querying, waiting and terminating.
    pub fn open(pid: u32) -> io::Result<Self> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
        // SAFETY: plain call with an access mask and a pid; it has no pointer
        // arguments and returns an error for a pid that does not exist.
        let handle = unsafe { OpenProcess(access, false, pid) }?;
        Ok(Self { handle, pid })
    }

    /// The pid this handle was opened for.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// True while the process has not exited.
    pub fn is_alive(&self) -> bool {
        !self.wait_exit(Duration::ZERO)
    }

    /// Waits until the process exits, for at most `timeout`. Returns whether it
    /// has exited. The wait is made by the kernel against its own clock, not
    /// against the wall clock.
    pub fn wait_exit(&self, timeout: Duration) -> bool {
        // `u32::MAX` would mean "wait for ever".
        let millis =
            u32::try_from(timeout.as_millis()).map_or(u32::MAX - 1, |m| m.min(u32::MAX - 1));
        // SAFETY: `self.handle` is a valid process handle with the
        // synchronize right, owned by this value until it is dropped.
        unsafe { WaitForSingleObject(self.handle, millis) == WAIT_OBJECT_0 }
    }

    /// Posts `WM_CLOSE` to the main window of the process: the first visible
    /// top-level window without an owner. Returns false if there is none.
    pub fn request_close(&self) -> bool {
        let Some(window) = main_window(self.pid) else {
            return false;
        };
        // SAFETY: `window` came from the window enumeration just now; posting
        // a message to a window that has since gone only returns an error.
        unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    /// Ends the process at once.
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: `self.handle` is a valid process handle with the terminate
        // right, owned by this value until it is dropped.
        unsafe { TerminateProcess(self.handle, 1) }.map_err(io::Error::from)
    }

    /// Asks the process to close its window, gives it `grace` to exit, and
    /// terminates it if it has not. Without a window to ask, it goes straight
    /// to waiting.
    pub fn shut_down(&self, grace: Duration) -> Shutdown {
        if !self.is_alive() {
            return Shutdown::AlreadyGone;
        }
        self.request_close();
        if self.wait_exit(grace) {
            return Shutdown::Exited;
        }
        let _ = self.terminate();
        self.wait_exit(TERMINATE_WAIT);
        Shutdown::Terminated
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful OpenProcess, this
        // value is its only owner, and it is closed exactly once, here.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// How long to wait for the exit of a process that has been terminated.
const TERMINATE_WAIT: Duration = Duration::from_secs(5);

/// The first visible top-level window of process `pid` that has no owner.
fn main_window(pid: u32) -> Option<HWND> {
    struct Search {
        pid: u32,
        found: Option<HWND>,
    }

    unsafe extern "system" fn visit(window: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the address of the `Search` that `main_window`
        // passed to EnumWindows and keeps alive until the call returns.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut owner_pid = 0_u32;
        // SAFETY: `window` is a handle given by the enumeration and
        // `owner_pid` is a live, writable u32.
        unsafe { GetWindowThreadProcessId(window, Some(&raw mut owner_pid)) };
        // SAFETY: plain calls on the handle given by the enumeration; they
        // return false or an error if the window has gone in the meantime.
        // `GetWindow` reports "no owner" as an error, so an error and a null
        // owner both mean that the window is a top-level one of its own.
        let is_main = owner_pid == search.pid
            && unsafe { IsWindowVisible(window) }.as_bool()
            && unsafe { GetWindow(window, GW_OWNER) }.map_or(true, |owner| owner.0.is_null());
        if is_main {
            search.found = Some(window);
        }
        // Returning false stops the enumeration.
        BOOL::from(!is_main)
    }

    let mut search = Search { pid, found: None };
    // SAFETY: `visit` matches the callback signature, and `search` outlives the
    // call, during which the enumeration passes its address back to `visit`.
    // Stopping the enumeration early makes the call return an error, which
    // carries no information here.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM((&raw mut search) as isize)) };
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    /// A console program that runs for a minute and has no window.
    fn sleeper() -> Child {
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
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

    #[test]
    fn a_running_process_is_alive_and_has_no_window_to_close() {
        let child = KillOnDrop(sleeper());
        let process = ProcessHandle::open(child.0.id()).expect("open");
        assert_eq!(process.pid(), child.0.id());
        assert!(process.is_alive());
        assert!(!process.wait_exit(Duration::from_millis(50)));
        assert!(!process.request_close());
    }

    #[test]
    fn terminate_ends_the_process() {
        let child = KillOnDrop(sleeper());
        let process = ProcessHandle::open(child.0.id()).expect("open");
        process.terminate().expect("terminate");
        assert!(process.wait_exit(Duration::from_secs(5)));
        assert!(!process.is_alive());
    }

    #[test]
    fn shut_down_terminates_after_the_grace_period() {
        let child = KillOnDrop(sleeper());
        let process = ProcessHandle::open(child.0.id()).expect("open");
        let started = Instant::now();
        assert_eq!(
            process.shut_down(Duration::from_millis(300)),
            Shutdown::Terminated
        );
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(!process.is_alive());
    }

    #[test]
    fn shut_down_of_a_process_that_is_gone_returns_at_once() {
        let mut child = sleeper();
        let process = ProcessHandle::open(child.id()).expect("open");
        child.kill().expect("kill");
        child.wait().expect("reap");
        let started = Instant::now();
        assert_eq!(
            process.shut_down(Duration::from_secs(10)),
            Shutdown::AlreadyGone
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_pid_that_does_not_exist_cannot_be_opened() {
        assert!(ProcessHandle::open(u32::MAX).is_err());
    }
}
