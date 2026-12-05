//! The command line of `scarturtlett-bench bench`.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::bail;
use clap::{ArgGroup, Args};

/// Arguments of `scarturtlett-bench bench`. Everything after `--` is the command that
/// starts the measured program.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("log_source")
        .required(true)
        .multiple(false)
        .args(["log_dir", "log_file"])
))]
pub struct BenchArgs {
    /// Short name of the run, for example `baseline-3`.
    #[arg(long)]
    pub(super) label: String,
    /// The layer under test, for example `none` or `native-d3d12`.
    #[arg(long)]
    pub(super) layer: String,
    /// Image name of the process to measure, for example `scarturtlett.exe`.
    #[arg(long, value_name = "IMAGE.EXE")]
    pub(super) process: String,
    /// Folder in which the process writes its `play-<date>-<pid>.log`.
    #[arg(long, value_name = "DIR")]
    pub(super) log_dir: Option<PathBuf>,
    /// The log to follow, for a layer that does not write a
    /// `play-<date>-<pid>.log`: the file its log is appended to, or the one its
    /// standard error is redirected to. It is emptied at the start. Use this
    /// or `--log-dir`.
    #[arg(long, value_name = "FILE")]
    pub(super) log_file: Option<PathBuf>,
    /// Run file to write, in JSON Lines. A file that already holds something is
    /// not replaced unless `--overwrite` is given: reusing a label would
    /// destroy a measured run.
    #[arg(long, value_name = "FILE.JSONL")]
    pub(super) out: PathBuf,
    /// Replace an existing, non-empty `--out` file.
    #[arg(long)]
    pub(super) overwrite: bool,
    /// How long to measure, in seconds after the scene starts.
    #[arg(long, value_name = "N")]
    pub(super) seconds: f64,
    /// Name of the route that is played, for the run header.
    #[arg(long, value_name = "NAME", default_value = "none")]
    pub(super) route: String,
    /// Keyboard steps, as `<seconds after the scene starts>:<line>` items
    /// separated by `;`, for example `95:S 3;101.59:D 0.25`.
    #[arg(long, value_name = "FILE")]
    pub(super) steps_file: Option<PathBuf>,
    /// File that the key sender reads. It is emptied at the start; `bench`
    /// appends `Enter` while the process loads and the steps once it plays.
    #[arg(long, value_name = "FILE")]
    pub(super) keys_file: Option<PathBuf>,
    /// Give up if the scene has not started this long after the process
    /// appeared, in seconds.
    #[arg(long, value_name = "S", default_value_t = 420.0)]
    pub(super) scene_timeout: f64,
    /// While the process loads, append `Enter` to the keys file this often, in
    /// seconds.
    #[arg(long, value_name = "S", default_value_t = 8.0)]
    pub(super) enter_every: f64,
    /// Give up if the process has not appeared this long after the command was
    /// started, in seconds. Only a process that the command started (inside
    /// the job object that `bench` puts it in) is measured.
    #[arg(long, value_name = "S", default_value_t = 240.0)]
    pub(super) process_wait: f64,
    /// Also accept a process that is not in the job object of the command, for a
    /// launcher that starts the program outside it (through a service or
    /// WMI, say). Such a process is then measured and, at the end, closed and
    /// if need be terminated, whoever started it; the refusal when a process
    /// of the image is already running stays.
    #[arg(long)]
    pub(super) attach_any: bool,
    /// From this many draws per frame, two frame lines in a row start the
    /// scene. The default was chosen for the one title measured so far. Written
    /// into the run header.
    #[arg(long, value_name = "N", default_value_t = scarturtlett_metrics::DEFAULT_SCENE_DRAWS)]
    pub(super) scene_draws: u32,
    /// Below this many draws per frame the process is still loading and `Enter`
    /// is sent to it. Written into the run header.
    #[arg(long, value_name = "N", default_value_t = 200)]
    pub(super) loading_draws: u32,
    /// Print a warning before the launch if the free RAM, or the room left
    /// under the commit limit, is below this many MiB: such a run pages, and
    /// its frame times include that.
    #[arg(long, value_name = "MB", default_value_t = 4096)]
    pub(super) warn_free_mb: u64,
    /// The program to start, and its arguments.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub(super) command: Vec<String>,
}

impl BenchArgs {
    /// Checks what clap cannot: the numbers, and flags that need each other.
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        for (flag, value) in [
            ("--seconds", self.seconds),
            ("--scene-timeout", self.scene_timeout),
            ("--enter-every", self.enter_every),
            ("--process-wait", self.process_wait),
        ] {
            if positive_duration(value).is_none() {
                bail!("{flag} must be a positive number of seconds, not {value}");
            }
        }
        for (flag, value) in [
            ("--scene-draws", self.scene_draws),
            ("--loading-draws", self.loading_draws),
        ] {
            if value == 0 {
                bail!("{flag} must be at least 1");
            }
        }
        if self.steps_file.is_some() && self.keys_file.is_none() {
            bail!("--steps-file needs --keys-file: the steps are appended to it");
        }
        if self.process.trim().is_empty() {
            bail!("--process must name an image, for example scarturtlett.exe");
        }
        if self
            .command
            .first()
            .is_none_or(|program| program.is_empty())
        {
            bail!("no command to start was given after --");
        }
        Ok(())
    }
}

/// `seconds` as a duration, if it is a finite number above zero that a
/// duration can hold.
pub(super) fn positive_duration(seconds: f64) -> Option<Duration> {
    if seconds > 0.0 {
        Duration::try_from_secs_f64(seconds).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Wrapper {
        #[command(flatten)]
        bench: BenchArgs,
    }

    const REQUIRED: [&str; 13] = [
        "bench",
        "--label",
        "a",
        "--layer",
        "b",
        "--process",
        "x.exe",
        "--log-dir",
        "logs",
        "--out",
        "run.jsonl",
        "--seconds",
        "30",
    ];

    fn parse(extra: &[&str], command: &[&str]) -> Result<BenchArgs, clap::Error> {
        let args = REQUIRED.iter().chain(extra).chain(&["--"]).chain(command);
        Wrapper::try_parse_from(args).map(|wrapper| wrapper.bench)
    }

    #[test]
    fn the_defaults_are_the_documented_ones() {
        let args = parse(&[], &["scarturtlett.exe", "--route", "loop"]).expect("parse");
        assert_eq!(args.scene_timeout, 420.0);
        assert_eq!(args.enter_every, 8.0);
        assert_eq!(args.process_wait, 240.0);
        assert!(!args.attach_any);
        assert!(!args.overwrite);
        assert_eq!((args.scene_draws, args.loading_draws), (1000, 200));
        assert_eq!(args.warn_free_mb, 4096);
        assert_eq!(args.route, "none");
        assert_eq!(args.steps_file, None);
        assert_eq!(args.keys_file, None);
        // Flags after `--` belong to the command.
        assert_eq!(args.command, ["scarturtlett.exe", "--route", "loop"]);
        args.validate().expect("valid");
    }

    #[test]
    fn every_flag_is_read() {
        let extra = [
            "--route",
            "loop",
            "--steps-file",
            "s.txt",
            "--keys-file",
            "k.txt",
            "--scene-timeout",
            "9.5",
            "--enter-every",
            "2",
            "--process-wait",
            "30",
            "--attach-any",
            "--overwrite",
            "--scene-draws",
            "700",
            "--loading-draws",
            "50",
            "--warn-free-mb",
            "8000",
        ];
        let args = parse(&extra, &["cmd"]).expect("parse");
        assert_eq!(args.process_wait, 30.0);
        assert!(args.attach_any && args.overwrite);
        assert_eq!((args.scene_draws, args.loading_draws), (700, 50));
        assert_eq!(args.warn_free_mb, 8000);
        assert_eq!(args.route, "loop");
        assert_eq!(args.steps_file, Some(PathBuf::from("s.txt")));
        assert_eq!(args.keys_file, Some(PathBuf::from("k.txt")));
        assert_eq!(args.scene_timeout, 9.5);
        assert_eq!(args.enter_every, 2.0);
        assert_eq!(args.seconds, 30.0);
        args.validate().expect("valid");
    }

    #[test]
    fn a_named_log_file_stands_in_for_the_log_folder() {
        // REQUIRED holds `--log-dir logs` at positions 7 and 8.
        let without_folder = REQUIRED
            .iter()
            .enumerate()
            .filter(|(at, _)| !(7..=8).contains(at))
            .map(|(_, arg)| *arg);
        let line: Vec<&str> = without_folder
            .chain(["--log-file", "layer.log", "--", "cmd"])
            .collect();
        let args = Wrapper::try_parse_from(line).expect("parse").bench;
        assert_eq!(args.log_file, Some(PathBuf::from("layer.log")));
        assert_eq!(args.log_dir, None);
        args.validate().expect("valid");
    }

    #[test]
    fn exactly_one_log_source_is_required() {
        // Both: REQUIRED already has `--log-dir logs`.
        assert!(parse(&["--log-file", "layer.log"], &["cmd"]).is_err());
        // Neither.
        let neither: Vec<&str> = REQUIRED
            .iter()
            .enumerate()
            .filter(|(at, _)| !(7..=8).contains(at))
            .map(|(_, arg)| *arg)
            .chain(["--", "cmd"])
            .collect();
        assert!(Wrapper::try_parse_from(neither).is_err());
    }

    #[test]
    fn a_command_is_required() {
        assert!(parse(&[], &[]).is_err());
    }

    #[test]
    fn a_required_flag_is_required() {
        // The same line without `--label a`.
        let without_label = REQUIRED
            .iter()
            .enumerate()
            .filter(|(at, _)| !(1..=2).contains(at))
            .map(|(_, arg)| arg)
            .chain(&["--", "cmd"]);
        assert!(Wrapper::try_parse_from(without_label).is_err());
    }

    #[test]
    fn bad_numbers_are_rejected() {
        type Setter = fn(&mut BenchArgs, f64);
        let flags: [(&str, Setter); 4] = [
            ("--seconds", |args, value| args.seconds = value),
            ("--scene-timeout", |args, value| args.scene_timeout = value),
            ("--enter-every", |args, value| args.enter_every = value),
            ("--process-wait", |args, value| args.process_wait = value),
        ];
        for (flag, set) in flags {
            for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
                let mut args = parse(&[], &["cmd"]).expect("parse");
                set(&mut args, bad);
                let error = args.validate().expect_err(&format!("{flag} {bad}"));
                assert!(error.to_string().contains(flag), "{error}");
            }
        }
    }

    #[test]
    fn the_draw_thresholds_must_be_at_least_one() {
        for flag in ["--scene-draws", "--loading-draws"] {
            let args = parse(&[flag, "0"], &["cmd"]).expect("parse");
            let error = args.validate().expect_err(flag);
            assert!(error.to_string().contains(flag), "{error}");
        }
    }

    #[test]
    fn steps_need_a_keys_file() {
        let args = parse(&["--steps-file", "s.txt"], &["cmd"]).expect("parse");
        let error = args.validate().expect_err("no keys file");
        assert!(error.to_string().contains("--keys-file"), "{error}");
    }

    #[test]
    fn an_empty_command_or_image_is_rejected() {
        assert!(parse(&[], &[""]).expect("parse").validate().is_err());
        let mut args = parse(&[], &["cmd"]).expect("parse");
        args.process = " ".into();
        assert!(args.validate().is_err());
    }

    #[test]
    fn positive_duration_accepts_only_finite_positive_numbers() {
        assert_eq!(positive_duration(1.5), Some(Duration::from_millis(1500)));
        for bad in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(positive_duration(bad), None, "{bad}");
        }
    }
}
