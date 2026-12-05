//! scarturtlett measurement command line: `bench`, `report` and `probe`.
//!
//! The runtime itself is the `scarturtlett` binary (`apps/scarturtlett`); this
//! one only measures it and compares the measurements.

mod bench;
mod probe;
mod report;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "scarturtlett-bench", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run a measured session of a compatibility layer and record it.
    Bench(Box<bench::BenchArgs>),
    /// Compare two sets of recorded runs, list the runs of a folder, or check
    /// that a cache is warm.
    Report(report::ReportArgs),
    /// Print the capabilities and memory budget of the GPU adapters.
    Probe(probe::ProbeArgs),
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let code = usage_exit_code(&error);
            let _ = error.print();
            return ExitCode::from(code);
        }
    };
    match cli.command {
        Command::Bench(args) => bench::run(*args),
        Command::Report(args) => report::run(args),
        Command::Probe(args) => probe::run(args),
    }
}

/// The exit code for a command line that clap answered itself. `--help` and
/// `--version` succeed; a mistake exits with 1, not with the 2 that clap would
/// choose, because `bench` uses 2 for "refused: already running".
fn usage_exit_code(error: &clap::Error) -> u8 {
    u8::from(error.use_stderr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn a_usage_mistake_exits_with_1_and_help_with_0() {
        // Code 2 means "refused" for bench, so clap's own code is not used.
        let mistake =
            Cli::try_parse_from(["scarturtlett-bench", "bench"]).expect_err("no arguments");
        assert_eq!(usage_exit_code(&mistake), 1);
        let unknown =
            Cli::try_parse_from(["scarturtlett-bench", "frobnicate"]).expect_err("unknown");
        assert_eq!(usage_exit_code(&unknown), 1);
        for flag in ["--help", "--version"] {
            let answer = Cli::try_parse_from(["scarturtlett-bench", flag]).expect_err(flag);
            assert_eq!(usage_exit_code(&answer), 0, "{flag}");
        }
    }

    #[test]
    fn probe_takes_no_arguments() {
        assert!(Cli::try_parse_from(["scarturtlett-bench", "probe"]).is_ok());
        for line in [
            &["scarturtlett-bench", "probe", "frobnicate"][..],
            &["scarturtlett-bench", "probe", "--repeats", "10"],
        ] {
            let mistake = Cli::try_parse_from(line).expect_err("a usage mistake");
            assert_eq!(usage_exit_code(&mistake), 1, "{line:?}");
        }
    }

    #[test]
    fn exposes_every_subcommand() {
        let cmd = Cli::command();
        let names: Vec<&str> = cmd.get_subcommands().map(|c| c.get_name()).collect();
        assert_eq!(names, ["bench", "report", "probe"]);
    }
}
