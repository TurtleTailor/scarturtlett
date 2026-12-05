//! Ctrl-C and Ctrl-Break while a run is going.
//!
//! The first one only raises a flag, which the loops of `bench` look at every
//! few tens of milliseconds: the run is then written down as interrupted, the
//! job object is closed (which ends the processes in it) and `bench` exits
//! with the code of an incomplete run. A second one is not handled, so the
//! default handler ends `bench` at once, and Windows closes the job with it.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows::core::BOOL;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// True once Ctrl-C or Ctrl-Break has been pressed.
pub fn requested() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Installs the handler. A failure only means that Ctrl-C ends `bench` the
/// default way, which still closes the job object.
pub fn install() {
    // SAFETY: `handler` is a function of this program with the signature the
    // call expects, and stays valid for the life of the process.
    let _ = unsafe { SetConsoleCtrlHandler(Some(handler), true) };
}

unsafe extern "system" fn handler(ctrl_type: u32) -> BOOL {
    BOOL::from(on_signal(ctrl_type, &INTERRUPTED))
}

/// What to do with a console event: `true` means "handled, do not end the
/// process", and is the answer to the first Ctrl-C or Ctrl-Break only. The
/// second one, and every other event (the console window closing, a logoff, a
/// shutdown), gets `false`, so the default handler ends the process, which
/// closes the job object.
fn on_signal(ctrl_type: u32, flag: &AtomicBool) -> bool {
    if ctrl_type != CTRL_C_EVENT && ctrl_type != CTRL_BREAK_EVENT {
        return false;
    }
    !flag.swap(true, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Console::CTRL_CLOSE_EVENT;

    #[test]
    fn the_first_ctrl_c_is_handled_and_the_second_ends_the_process() {
        let flag = AtomicBool::new(false);
        assert!(on_signal(CTRL_C_EVENT, &flag));
        assert!(flag.load(Ordering::Relaxed));
        assert!(!on_signal(CTRL_C_EVENT, &flag));
        assert!(!on_signal(CTRL_BREAK_EVENT, &flag));
    }

    #[test]
    fn ctrl_break_counts_like_ctrl_c() {
        let flag = AtomicBool::new(false);
        assert!(on_signal(CTRL_BREAK_EVENT, &flag));
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn other_events_are_left_to_the_default_handler() {
        let flag = AtomicBool::new(false);
        assert!(!on_signal(CTRL_CLOSE_EVENT, &flag));
        assert!(!flag.load(Ordering::Relaxed));
    }

    #[test]
    fn nothing_is_requested_until_a_signal_comes() {
        // The flag of the process: no test here raises it.
        assert!(!requested());
    }
}
