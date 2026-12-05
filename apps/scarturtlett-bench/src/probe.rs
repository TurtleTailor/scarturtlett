//! `scarturtlett-bench probe`: what the GPU offers.
//!
//! `probe` reports the capabilities and memory budget of every GPU adapter
//! (`adapter`). It is the only probe: the others measured the primitives of a
//! memory and graphics core that is no longer part of this repository.

mod adapter;

use std::process::ExitCode;

use clap::Args;

/// Arguments of `scarturtlett-bench probe`: none.
#[derive(Debug, Args)]
pub struct ProbeArgs {}

/// Runs the command and returns the process exit code.
pub fn run(_args: ProbeArgs) -> ExitCode {
    adapter::run()
}
