//! Measurement library for scarturtlett: log parsing, samplers, run records and comparison.
//!
//! The record types, the parsers, the summaries and the comparison need
//! nothing from Windows. The samplers (process and system memory, the GPU, the
//! process list) are behind the `samplers` cargo feature, which is on by
//! default; a crate that only reads or writes run records can turn it off and
//! does not depend on the Windows API.

#![warn(missing_docs)]

pub mod compare;
pub mod route;
pub mod run;
pub mod sample;
#[cfg(feature = "samplers")]
pub mod sampler;
pub mod scarturtlett_log;

pub use compare::{MIN_FRAMES_PER_BAND, MIN_RUNS_PER_SIDE, MetricComparison, Verdict, compare};
pub use route::{DEFAULT_SCENE_DRAWS, SceneDetector, Step, parse_steps};
pub use run::{
    Band, FORMAT_VERSION, Record, RunHeader, RunSummary, SummaryOptions, Tick, band_of, read_run,
    summarize, summarize_with, write_record,
};
pub use sample::{GpuSample, ProcessGpuSample, ProcessSample, SystemSample, parse_nvidia_smi_csv};
#[cfg(feature = "samplers")]
pub use sampler::{
    find_pid_by_exe_name, find_pids_by_exe_name, sample_gpu, sample_process, sample_process_gpu,
    sample_system,
};
pub use scarturtlett_log::{FrameLine, LogEvent, RoomLine, SwitchesLine, parse_line};
