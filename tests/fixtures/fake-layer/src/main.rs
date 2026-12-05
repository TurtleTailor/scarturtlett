//! Test fixture that imitates a compatibility layer for the `bench` tests.
//!
//! ```text
//! fake-layer --log-dir <dir> [--mode ok|crash|no-scene|helper|launcher]
//!            [--lifetime <seconds>] [--ballast-mb <n>]
//! ```
//!
//! It opens a small window, so a test can close it with `WM_CLOSE`, creates
//! `play-<date>-<pid>.log` in the log folder, writes the switches header and
//! then one frame line every 200 ms, in the format of the real layers' logs.
//!
//! - `ok`: 4 draws per frame for the first second, then 5000.
//! - `crash`: like `ok`, and exits with code 3 two seconds after the heavy
//!   frames begin.
//! - `no-scene`: 4 draws per frame, always.
//! - `helper`: no window and no log (so `--log-dir` is optional); lives for
//!   `--lifetime` seconds (default 2) and exits with code 0. It stands for a
//!   short program of the same image name that a launcher runs before the real
//!   one.
//! - `launcher`: no window and no log. Starts a `helper` (same image), waits
//!   for it to exit, starts the real process (`--mode ok` with the same
//!   `--log-dir`, `--lifetime` and `--ballast-mb`), and exits with code 0.
//!
//! `--ballast-mb` makes the process hold that many MiB of touched memory, so a
//! test can tell which process was measured.
//!
//! `--lifetime` (default 120) is a safety net: the fake exits with code 4 after
//! that many seconds, so a test that failed to stop it cannot leave it running.
//! When its window is closed it writes a marker line to the log and exits with
//! code 0.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio, exit};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
    PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};
use windows::core::w;

const SWITCHES: &str = "# console=series-s build=release switches: VICTORY_AMBIENT=1.35 VICTORY_DLSS=1 VICTORY_DLSS_MODE=performance";
/// Written to the log when the window is closed, so a test can tell a graceful
/// close from a kill.
const CLOSED_MARKER: &str = "# fake-layer: window closed";

/// How often a frame line is written.
const FRAME_EVERY: Duration = Duration::from_millis(200);
/// How long the fake draws almost nothing before the scene starts.
const LOADING: Duration = Duration::from_secs(1);
/// How long `crash` mode lives after the heavy frames begin.
const CRASH_AFTER_SCENE: Duration = Duration::from_secs(2);
const LOADING_DRAWS: u32 = 4;
const SCENE_DRAWS: u32 = 5000;
const DEFAULT_LIFETIME: Duration = Duration::from_secs(120);
/// How long a `helper` lives unless told otherwise.
const HELPER_LIFETIME: Duration = Duration::from_secs(2);

/// What the fake does after it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ok,
    Crash,
    NoScene,
    Helper,
    Launcher,
}

impl Mode {
    /// The name the command line uses.
    fn name(self) -> &'static str {
        match self {
            Mode::Ok => "ok",
            Mode::Crash => "crash",
            Mode::NoScene => "no-scene",
            Mode::Helper => "helper",
            Mode::Launcher => "launcher",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    /// The folder of the log; a `helper` needs none.
    log_dir: Option<PathBuf>,
    mode: Mode,
    /// `None` when not given: a `helper` then lives 2 s and the others 120 s.
    lifetime: Option<Duration>,
    ballast_mb: u64,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut args = args.into_iter();
    let (mut log_dir, mut mode, mut lifetime, mut ballast_mb) = (None, Mode::Ok, None, 0);
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--log-dir" => log_dir = Some(PathBuf::from(value()?)),
            "--mode" => {
                mode = match value()?.as_str() {
                    "ok" => Mode::Ok,
                    "crash" => Mode::Crash,
                    "no-scene" => Mode::NoScene,
                    "helper" => Mode::Helper,
                    "launcher" => Mode::Launcher,
                    other => return Err(format!("unknown mode {other}")),
                };
            }
            "--lifetime" => {
                let text = value()?;
                let seconds: u64 = text
                    .parse()
                    .map_err(|_| format!("{text} is not a whole number of seconds"))?;
                lifetime = Some(Duration::from_secs(seconds));
            }
            "--ballast-mb" => {
                let text = value()?;
                ballast_mb = text
                    .parse()
                    .map_err(|_| format!("{text} is not a whole number of MiB"))?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if log_dir.is_none() && mode != Mode::Helper {
        return Err("--log-dir is required".into());
    }
    Ok(Args {
        log_dir,
        mode,
        lifetime,
        ballast_mb,
    })
}

fn switches_line() -> String {
    SWITCHES.to_owned()
}

/// One frame line in the format of the real logs, with `draws` draw calls.
fn frame_line(utc: &str, draws: u32) -> String {
    format!(
        "{utc}  INFO scarturtlett_gpu::host: 30.0 fps, 33.3 ms/frame (1.4 preparing: copies 0.1 ms 0.0 MB, textures 1.4 ms 14.4 MB; 0.0 on the GPU; 0.0 copying back 0.0 MB), {draws} draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose: ray-tracing passes without the structure builder); heap buffers 0.0 passes 0.0 ms; texture slots written so far: 1408 placed, 8679 of objects; textures picked by index: 662 uploaded so far (227 MB), 572 waiting, 21 passed over unmapped"
    )
}

/// The year, month and day of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Days since 0000-03-01, split into 400-year eras.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// The wall clock, which labels the log lines and the log name as it does in the
/// real layers; nothing here is measured with it.
#[allow(clippy::disallowed_methods)]
fn wall_clock() -> SystemTime {
    SystemTime::now()
}

/// `2026-11-29T03:42:07.120473Z`, the timestamp the real logs start with.
fn utc_stamp(at: SystemTime) -> String {
    let since_epoch = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since_epoch.as_secs() as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let in_day = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60,
        since_epoch.subsec_micros()
    )
}

/// `play-<date>-<pid>.log`, the name pattern of the real layers' logs.
fn log_file_name(at: SystemTime, pid: u32) -> String {
    let stamp = utc_stamp(at);
    let date: String = stamp.chars().take(10).filter(|c| *c != '-').collect();
    format!("play-{date}-{pid}.log")
}

/// Draws per frame that the fake reports `since_start` after it started.
fn draws_at(mode: Mode, since_start: Duration) -> u32 {
    let scene = matches!(mode, Mode::Ok | Mode::Crash) && since_start >= LOADING;
    if scene { SCENE_DRAWS } else { LOADING_DRAWS }
}

static LOG: OnceLock<Mutex<File>> = OnceLock::new();

/// Appends one line to the log and flushes it.
fn log(line: &str) {
    if let Some(file) = LOG.get() {
        let mut file = file.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = file.write_all(format!("{line}\n").as_bytes());
        let _ = file.flush();
    }
}

/// Writes the log until the process ends. Runs on its own thread, so the main
/// thread can serve the window.
fn write_log(mode: Mode, lifetime: Duration) -> ! {
    let started = Instant::now();
    let mut scene_started = None;
    loop {
        thread::sleep(FRAME_EVERY);
        let elapsed = started.elapsed();
        if elapsed >= lifetime {
            exit(4);
        }
        let draws = draws_at(mode, elapsed);
        if draws == SCENE_DRAWS && scene_started.is_none() {
            scene_started = Some(Instant::now());
        }
        if mode == Mode::Crash && scene_started.is_some_and(|at| at.elapsed() >= CRASH_AFTER_SCENE)
        {
            exit(3);
        }
        log(&frame_line(&utc_stamp(wall_clock()), draws));
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLOSE => {
            log(CLOSED_MARKER);
            // SAFETY: forwards the message this procedure received, unchanged.
            // The default procedure destroys the window.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_DESTROY => {
            // SAFETY: plain call; it posts the quit message to this thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwards the message this procedure received, unchanged.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Opens the window and serves it until it is destroyed.
fn run_window() -> windows::core::Result<()> {
    // SAFETY: plain call; with no module name it returns this process's handle.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: w!("FakeLayerWindow"),
        ..Default::default()
    };
    // SAFETY: `class` is a fully initialised WNDCLASSW; its class name is a
    // static string and its window procedure is a function of this program.
    if unsafe { RegisterClassW(&raw const class) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // SAFETY: the class was registered above and every other argument is a
    // plain value or a null handle, which the call accepts.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("FakeLayerWindow"),
            w!("fake layer"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            320,
            200,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;
    // SAFETY: `window` is the valid window just created on this thread.
    let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
    let mut message = MSG::default();
    // SAFETY: `message` is a live, writable MSG; the loop runs on the thread
    // that owns the window, and ends when the quit message arrives.
    while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.as_bool() {
        // SAFETY: `message` was just filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
    Ok(())
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("fake-layer: {message}");
            exit(1);
        }
    };
    // Memory that is held and touched, so that it is in the private bytes and
    // the working set; kept until the process ends.
    let holds_memory = matches!(args.mode, Mode::Ok | Mode::Crash | Mode::NoScene);
    let ballast_mb = if holds_memory { args.ballast_mb } else { 0 };
    let ballast = vec![1_u8; usize::try_from(ballast_mb).unwrap_or(0) * 1024 * 1024];
    std::hint::black_box(&ballast);

    match args.mode {
        Mode::Helper => {
            thread::sleep(args.lifetime.unwrap_or(HELPER_LIFETIME));
            exit(0);
        }
        Mode::Launcher => run_launcher(&args),
        Mode::Ok | Mode::Crash | Mode::NoScene => {}
    }

    let log_dir = args.log_dir.expect("parse_args requires it");
    let path = log_dir.join(log_file_name(wall_clock(), std::process::id()));
    let file = fs::create_dir_all(&log_dir)
        .and_then(|()| OpenOptions::new().create(true).append(true).open(&path));
    let Ok(file) = file else {
        eprintln!("fake-layer: cannot create {}", path.display());
        exit(1);
    };
    let _ = LOG.set(Mutex::new(file));
    log(&switches_line());

    let (mode, lifetime) = (args.mode, args.lifetime.unwrap_or(DEFAULT_LIFETIME));
    thread::spawn(move || write_log(mode, lifetime));
    if let Err(error) = run_window() {
        eprintln!("fake-layer: window failed: {error}");
        exit(1);
    }
    std::hint::black_box(&ballast);
    exit(0);
}

/// Starts a short-lived helper of the same image, waits for it, starts the real
/// process of the same image and exits. Never returns.
fn run_launcher(args: &Args) -> ! {
    let Ok(me) = std::env::current_exe() else {
        eprintln!("fake-layer: cannot find its own path");
        exit(1);
    };
    let helper = Command::new(&me)
        .args(["--mode", Mode::Helper.name()])
        .stdin(Stdio::null())
        .spawn();
    match helper {
        Ok(mut helper) => {
            let _ = helper.wait();
        }
        Err(error) => {
            eprintln!("fake-layer: cannot start the helper: {error}");
            exit(1);
        }
    }
    let mut real = Command::new(&me);
    real.args(["--mode", Mode::Ok.name()])
        .args(["--ballast-mb", &args.ballast_mb.to_string()])
        .stdin(Stdio::null());
    if let Some(log_dir) = &args.log_dir {
        real.arg("--log-dir").arg(log_dir);
    }
    if let Some(lifetime) = args.lifetime {
        real.args(["--lifetime", &lifetime.as_secs().to_string()]);
    }
    if let Err(error) = real.spawn() {
        eprintln!("fake-layer: cannot start the real process: {error}");
        exit(1);
    }
    exit(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use scarturtlett_metrics::{LogEvent, parse_line};

    fn args(list: &[&str]) -> Result<Args, String> {
        parse_args(list.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn frame_lines_are_read_by_the_real_parser() {
        let utc = utc_stamp(UNIX_EPOCH + Duration::from_micros(1_000_000_000_123_456));
        let Some(LogEvent::Frame(frame)) = parse_line(&frame_line(&utc, 5000)) else {
            panic!("the real parser does not read the fake frame line");
        };
        assert_eq!(frame.draws, 5000);
        assert_eq!(frame.utc, "2001-09-09T01:46:40.123456Z");
        assert_eq!(frame.textures_waiting, Some(572));
    }

    #[test]
    fn the_switches_line_is_read_by_the_real_parser() {
        let Some(LogEvent::Switches(switches)) = parse_line(&switches_line()) else {
            panic!("the real parser does not read the fake switches line");
        };
        assert_eq!(switches.console, "series-s");
        assert!(!switches.switches.is_empty());
    }

    #[test]
    fn utc_stamp_handles_leap_days_and_the_epoch() {
        assert_eq!(utc_stamp(UNIX_EPOCH), "1970-01-01T00:00:00.000000Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc_stamp(leap), "2000-02-29T00:00:00.000000Z");
    }

    #[test]
    fn log_name_matches_the_play_pattern() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        assert_eq!(log_file_name(at, 4321), "play-20010909-4321.log");
    }

    #[test]
    fn draws_follow_the_mode() {
        let early = Duration::from_millis(800);
        let later = Duration::from_millis(1200);
        for mode in [Mode::Ok, Mode::Crash] {
            assert_eq!(draws_at(mode, early), 4);
            assert_eq!(draws_at(mode, later), 5000);
        }
        for mode in [Mode::NoScene, Mode::Helper, Mode::Launcher] {
            assert_eq!(draws_at(mode, later), 4);
        }
    }

    #[test]
    fn arguments_are_parsed() {
        let parsed = args(&["--log-dir", "logs", "--mode", "crash"]).expect("valid");
        assert_eq!(parsed.log_dir, Some(PathBuf::from("logs")));
        assert_eq!(parsed.mode, Mode::Crash);
        assert_eq!(args(&["--log-dir", "x"]).expect("valid").mode, Mode::Ok);
        assert_eq!(args(&["--log-dir", "x"]).expect("valid").lifetime, None);
        let lifetime = args(&["--log-dir", "x", "--lifetime", "7"]).expect("valid");
        assert_eq!(lifetime.lifetime, Some(Duration::from_secs(7)));
        let ballast = args(&["--log-dir", "x", "--ballast-mb", "200"]).expect("valid");
        assert_eq!(ballast.ballast_mb, 200);
    }

    #[test]
    fn a_helper_needs_no_log_folder_but_the_others_do() {
        let helper = args(&["--mode", "helper"]).expect("valid");
        assert_eq!((helper.mode, helper.log_dir), (Mode::Helper, None));
        for mode in ["ok", "crash", "no-scene", "launcher"] {
            assert!(args(&["--mode", mode]).is_err(), "{mode}");
        }
        let launcher = args(&["--mode", "launcher", "--log-dir", "d"]).expect("valid");
        assert_eq!(launcher.mode, Mode::Launcher);
        assert_eq!(Mode::Launcher.name(), "launcher");
        assert_eq!(Mode::Helper.name(), "helper");
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(args(&[]).is_err());
        assert!(args(&["--log-dir", "x", "--mode", "weird"]).is_err());
        assert!(args(&["--log-dir"]).is_err());
        assert!(args(&["--log-dir", "x", "--lifetime", "soon"]).is_err());
        assert!(args(&["--log-dir", "x", "--ballast-mb", "lots"]).is_err());
        assert!(args(&["--nope"]).is_err());
    }
}
