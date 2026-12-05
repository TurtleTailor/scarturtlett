//! The samplers that a tick does not wait for.
//!
//! Two of the things a tick records are slow, and each is on a thread of its
//! own (see [`BackgroundSampler`]), paced by itself:
//!
//! - the GPU as a whole, from `nvidia-smi`: a program is started, which takes
//!   about 55 ms on an idle machine and more than a second under load; and
//! - the GPU memory of the measured process, from the performance counters:
//!   the first query of a process takes about 0.2 s (the counters are set up),
//!   and a query can be slow when many processes hold GPU memory.
//!
//! The other two, the memory of the process and of the machine, are one Win32
//! call each, which take a few microseconds, and stay on the tick. So does
//! reading the log and writing the record: nothing else on the tick can block
//! for a noticeable time.

use std::time::{Duration, Instant};

use scarturtlett_metrics::sampler::{
    BackgroundSampler, Reading, SamplerOptions, sample_gpu_with_cancel,
};
use scarturtlett_metrics::{GpuSample, ProcessGpuSample, sample_process_gpu};

/// How long one `nvidia-smi` sample may take before it is given up and killed.
pub const GPU_TIMEOUT: Duration = Duration::from_millis(800);

/// What a tick reads from the slow samplers: the latest sample of each that is
/// not too old, with its age.
#[derive(Debug, Clone, PartialEq)]
pub struct SlowReadings {
    /// The GPU as a whole.
    pub gpu: Option<Reading<GpuSample>>,
    /// The GPU memory of the measured process.
    pub process_gpu: Option<Reading<ProcessGpuSample>>,
}

/// The slow samplers of one measured process. Dropping it stops both threads.
#[derive(Debug)]
pub struct SlowSamplers {
    gpu: BackgroundSampler<GpuSample>,
    process_gpu: BackgroundSampler<ProcessGpuSample>,
}

impl SlowSamplers {
    /// The samplers of a run: `nvidia-smi`, and the counters of process `pid`.
    /// The first tick is due at `first_tick`, so the first samples are timed
    /// to be fresh when it comes.
    pub fn start(pid: u32, first_tick: Instant) -> Self {
        let options = SamplerOptions::default();
        Self::new(
            BackgroundSampler::spawn("nvidia-smi", options, Some(first_tick), |cancel| {
                sample_gpu_with_cancel(GPU_TIMEOUT, cancel)
            }),
            BackgroundSampler::spawn("gpu-counters", options, Some(first_tick), move |_| {
                sample_process_gpu(pid)
            }),
        )
    }

    /// Samplers that were started by the caller: the tests use this to run a
    /// session without a GPU.
    pub fn new(
        gpu: BackgroundSampler<GpuSample>,
        process_gpu: BackgroundSampler<ProcessGpuSample>,
    ) -> Self {
        Self { gpu, process_gpu }
    }

    /// Says when the next tick is due, so that the next samples finish just
    /// before it.
    pub fn expect_tick_at(&self, at: Instant) {
        self.gpu.expect_read_at(at);
        self.process_gpu.expect_read_at(at);
    }

    /// The latest finished samples, as of `now`. Never waits.
    pub fn read(&self, now: Instant) -> SlowReadings {
        SlowReadings {
            gpu: self.gpu.latest(now),
            process_gpu: self.process_gpu.latest(now),
        }
    }
}

impl Drop for SlowSamplers {
    fn drop(&mut self) {
        // Both are told before either is waited for, so that the time they take
        // to end is not added up.
        self.gpu.signal_stop();
        self.process_gpu.signal_stop();
        let gpu_ended = self.gpu.stop();
        let counters_ended = self.process_gpu.stop();
        if !(gpu_ended && counters_ended) {
            // Only a sample that does not look at its cancel can do this. The
            // thread ends by itself when the sample returns and records nothing.
            eprintln!(
                "bench: warning: a GPU sampler did not stop in time and was left to end by itself"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn the_real_samplers_start_and_stop_without_waiting_for_a_sample() {
        // The first tick is due now, so the first samples start at once and
        // `nvidia-smi` is running when the samplers are dropped.
        let samplers = SlowSamplers::start(std::process::id(), Instant::now());
        thread::sleep(Duration::from_millis(100));
        // Nothing has finished yet, or it has: either way the read is at once.
        let _ = samplers.read(Instant::now());
        let stopping = Instant::now();
        drop(samplers);
        // `nvidia-smi` is killed at once and the counter query is short, so this
        // is far from the second of grace that a sampler that cannot be stopped
        // is given.
        assert!(
            stopping.elapsed() < Duration::from_millis(900),
            "{:?}",
            stopping.elapsed()
        );
    }
}
