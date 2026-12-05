//! Records of one measured run: the JSON Lines file format, the draw-count
//! bands, and the summary of a run.
//!
//! A run file holds one JSON object per line, each tagged with a `"type"`
//! field. Every interval in a record is measured from a monotonic clock; the
//! wall-clock strings (`started_utc`, the log timestamps) are labels only.
//!
//! The format has a version ([`FORMAT_VERSION`], in the header). A reader
//! ignores a record type it does not know ([`Record::Unknown`]) and a field
//! it does not know, and a field that an older file lacks has a default, so a
//! run file written by an older or a newer tool can still be summarised.
//!
//! Because of that, compatibility never depends on the number: adding an
//! optional field or a record type does not need a new one. The number says
//! what the fields *mean*, so it is raised when the meaning of a field that
//! already exists changes (as it did from 0 to 1, when a system sample that
//! could not be taken stopped being written as zeros), and every version has
//! an entry in the list on [`FORMAT_VERSION`].

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::sample::{GpuSample, ProcessGpuSample, ProcessSample, SystemSample};
use crate::scarturtlett_log::{FrameLine, RoomLine, SwitchesLine};

/// The version of the run file format that this crate writes. Files written
/// before the field existed read as 0.
///
/// - 1: the header carries the format, a system sample from before the launch
///   and the thresholds that bench used; a tick may carry a per-process GPU
///   sample and lacks the system sample when it could not be taken; a switches
///   line that arrives late is its own record; unknown records are skipped.
/// - 2: the GPU samples of a tick are no longer taken at the tick. `gpu` and
///   `process_gpu` are the latest samples that a background thread had
///   finished, no older than the staleness limit (3 s by default), and
///   `gpu_age_ms` and `process_gpu_age_ms` say how long before the tick each
///   one was finished. A GPU sample that is missing or too old is absent
///   (`None`) rather than repeated.
pub const FORMAT_VERSION: u32 = 2;

/// What a run was: the first record of a run file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunHeader {
    /// The version of the file format ([`FORMAT_VERSION`]); 0 in a file that
    /// has none.
    #[serde(default)]
    pub format: u32,
    /// Short name of the run, for example `baseline-3`.
    pub label: String,
    /// The layer under test, for example `none` or `native-d3d12`.
    pub layer: String,
    /// The route that was played, for example `slim-shady-loop`.
    pub route: String,
    /// Wall-clock start of the run, as a label.
    pub started_utc: String,
    /// The command line that started the measured process.
    pub command: Vec<String>,
    /// The `# console=... switches:` header the process logged, if seen.
    pub switches: Option<SwitchesLine>,
    /// The memory of the machine just before the command was started, so that
    /// what a run adds to the system commit can be told from what was there.
    #[serde(default)]
    pub pre_launch: Option<SystemSample>,
    /// Draws per frame from which a frame counted as part of the scene, as
    /// bench was told; `None` in a file that does not say.
    #[serde(default)]
    pub scene_draws: Option<u32>,
    /// Below this many draws per frame the process counted as still loading,
    /// and Enter was sent to it; `None` in a file that does not say.
    #[serde(default)]
    pub loading_draws: Option<u32>,
}

impl Default for RunHeader {
    fn default() -> Self {
        Self {
            format: FORMAT_VERSION,
            label: String::new(),
            layer: String::new(),
            route: String::new(),
            started_utc: String::new(),
            command: Vec::new(),
            switches: None,
            pre_launch: None,
            scene_draws: None,
            loading_draws: None,
        }
    }
}

/// One periodic sample of the process, the machine and the GPU.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    /// Seconds since the run started, from a monotonic clock.
    pub t_s: f64,
    /// The measured process; `None` when it could not be sampled.
    pub process: Option<ProcessSample>,
    /// The whole machine; `None` when the system call failed (an older file
    /// holds zeros then).
    pub system: Option<SystemSample>,
    /// The GPU as a whole, from `nvidia-smi`; `None` when it gave no sample.
    /// From format 2 on it is the latest sample that had finished when the
    /// tick was taken, not one taken at the tick: see `gpu_age_ms`.
    pub gpu: Option<GpuSample>,
    /// The GPU memory of the measured process alone, from the performance
    /// counters; `None` when they gave nothing (the process holds no GPU
    /// memory yet, or the counters do not exist). Older files lack it. From
    /// format 2 on, like `gpu`, the latest finished sample: see
    /// `process_gpu_age_ms`.
    #[serde(default)]
    pub process_gpu: Option<ProcessGpuSample>,
    /// How long before this tick the `gpu` sample was finished, in
    /// milliseconds; `None` when `gpu` is `None`, and in a file of format 1 or
    /// older, whose samples were taken at the tick. Not written when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_age_ms: Option<u32>,
    /// The same for `process_gpu`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_gpu_age_ms: Option<u32>,
}

/// One line of a run file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Record {
    /// What the run was.
    Header(RunHeader),
    /// The `# console=... switches:` line of the process log, when it arrived
    /// after other records and could no longer go into the header. Summaries
    /// do not use it.
    Switches(SwitchesLine),
    /// The moment the scene under test started; samples before it are loading
    /// and are not summarised.
    SceneStart {
        /// Seconds since the run started.
        t_s: f64,
    },
    /// A periodic sample.
    Tick(Tick),
    /// A frame summary line from the process log.
    Frame {
        /// Seconds since the run started.
        t_s: f64,
        /// The parsed log line.
        line: FrameLine,
    },
    /// A texture queue room line from the process log.
    Room {
        /// Seconds since the run started.
        t_s: f64,
        /// The parsed log line.
        line: RoomLine,
    },
    /// A change of the settings while the run was going: a file edit or an A/B
    /// toggle. It carries plain strings, so this crate does not depend on the
    /// crate that holds the settings. Summaries do not use it yet.
    Config {
        /// Seconds since the run started.
        t_s: f64,
        /// The settings' generation after the change.
        generation: u64,
        /// The active A/B side after the change, `A` or `B`; `None` when no
        /// A/B toggle is defined.
        side: Option<String>,
        /// The names of the keys that changed.
        changed: Vec<String>,
    },
    /// The end of the run. A run file without this record was cut short.
    End {
        /// Whether the route was played to its end.
        complete: bool,
        /// Why the run ended, in words.
        reason: String,
    },
    /// A record of a type that this version does not know, written by a newer
    /// tool. It is read and ignored, so that a new record type does not make
    /// every older reader reject the file.
    #[serde(other)]
    Unknown,
}

/// Writes `record` as one JSON line.
///
/// The line is handed to the writer in a single call and the writer is then
/// flushed, so a process killed between records leaves only whole lines.
pub fn write_record(w: &mut impl Write, r: &Record) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(r)?;
    line.push(b'\n');
    w.write_all(&line)?;
    w.flush()
}

/// Reads a run file.
///
/// The last non-blank line may be cut off, because the writer can be killed
/// mid-line; it is dropped instead of being an error, and a run that loses its
/// `End` record that way is reported incomplete. An unreadable line anywhere
/// else is an error that names the line. A record of an unknown type is read
/// as [`Record::Unknown`].
pub fn read_run(path: &Path) -> anyhow::Result<Vec<Record>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("could not read run file {}", path.display()))?;
    let lines: Vec<(usize, &[u8])> = bytes
        .split(|&byte| byte == b'\n')
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim_ascii()))
        .filter(|(_, line)| !line.is_empty())
        .collect();
    let mut records = Vec::with_capacity(lines.len());
    for (position, &(number, line)) in lines.iter().enumerate() {
        match serde_json::from_slice::<Record>(line) {
            Ok(record) => records.push(record),
            // A cut-off final line is what a killed writer leaves behind.
            Err(_) if position + 1 == lines.len() => {}
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "{}: line {number} is not a run record",
                    path.display()
                )));
            }
        }
    }
    Ok(records)
}

/// A range of draw calls per frame. Frame times are only comparable between
/// frames that draw about the same amount.
///
/// The edges were set for the one title measured so far, from the spread of
/// draws per frame in its scene; they are constants of this crate, not
/// something a run can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Band {
    /// 1000 to 2999 draws per frame.
    D1to3k,
    /// 3000 to 4499 draws per frame.
    D3to4_5k,
    /// 4500 to 6499 draws per frame.
    D4_5to6_5k,
    /// 6500 to 8999 draws per frame.
    D6_5to9k,
    /// 9000 draws per frame or more.
    D9kPlus,
}

impl Band {
    /// Every band, from the fewest draws to the most.
    pub const ALL: [Band; 5] = [
        Band::D1to3k,
        Band::D3to4_5k,
        Band::D4_5to6_5k,
        Band::D6_5to9k,
        Band::D9kPlus,
    ];

    /// The band as it is written in reports, for example `1–3k draws`.
    pub fn label(self) -> &'static str {
        match self {
            Band::D1to3k => "1–3k draws",
            Band::D3to4_5k => "3–4.5k draws",
            Band::D4_5to6_5k => "4.5–6.5k draws",
            Band::D6_5to9k => "6.5–9k draws",
            Band::D9kPlus => "9k+ draws",
        }
    }
}

/// The band of a frame that draws `draws` times. Frames below 1000 draws are
/// in no band.
pub fn band_of(draws: u32) -> Option<Band> {
    match draws {
        0..1000 => None,
        1000..3000 => Some(Band::D1to3k),
        3000..4500 => Some(Band::D3to4_5k),
        4500..6500 => Some(Band::D4_5to6_5k),
        6500..9000 => Some(Band::D6_5to9k),
        9000.. => Some(Band::D9kPlus),
    }
}

/// What one run came to, over the samples taken after the scene started.
///
/// Sizes are in MiB. Every field after the first few has a default, so a
/// summary saved by an older version still loads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunSummary {
    /// The run's label, from its header (empty if it has none).
    pub label: String,
    /// The layer under test, from the header (empty if it has none).
    pub layer: String,
    /// The route that was played, from the header (empty if it has none).
    #[serde(default)]
    pub route: String,
    /// Whether the run ended with a complete `End` record.
    pub complete: bool,
    /// Why the run ended, from its last `End` record; `None` for a run that
    /// has none because it was cut short. Reports give it as the reason a run
    /// is left out.
    #[serde(default)]
    pub end_reason: Option<String>,
    /// When the scene started, in seconds since the command was started.
    #[serde(default)]
    pub scene_start_s: Option<f64>,
    /// How many frame lines the run holds after the scene started, whatever
    /// their draw count.
    #[serde(default)]
    pub frame_lines: usize,
    /// How many ticks the run holds after the scene started. 0 in a summary
    /// saved before the ticks were counted.
    #[serde(default)]
    pub ticks: usize,
    /// How many of those ticks carry an `nvidia-smi` sample. The GPU figures
    /// below (`vram_in_use_mb_median`, `gpu_util_pct_median`,
    /// `vram_over_budget_share`) are over these ticks only: a tick without a
    /// sample (none had finished yet, it failed, or the latest was too old)
    /// is left out, not counted as zero. Each tick counts the latest sample
    /// it saw, so a sample that a slow sampler could not renew counts for
    /// every second that it was the latest known.
    #[serde(default)]
    pub gpu_ticks: usize,
    /// How many of those ticks carry a per-process GPU memory sample; the
    /// `process_*` figures are over these ticks only.
    #[serde(default)]
    pub process_gpu_ticks: usize,
    /// Per band: the median frame time in milliseconds and how many frame
    /// lines it is the median of. A frame line is a mean over about five
    /// seconds, so the number is a median of such means. A band with no frame
    /// has no entry.
    pub frame_ms_median_by_band: BTreeMap<Band, (f64, usize)>,
    /// The median frame time of all frame lines of the run, whatever their
    /// draw count.
    #[serde(default)]
    pub frame_ms_median: Option<f64>,
    /// Median over the frame lines of the host pipelines being made; 0 in a
    /// run whose pipeline cache was warm.
    #[serde(default)]
    pub being_made_median: Option<f64>,
    /// Highest number of host pipelines being made on a frame line.
    #[serde(default)]
    pub being_made_max: Option<u32>,
    /// Median over the frame lines of the draws dropped per frame (draws left
    /// out for lack of a host pipeline).
    #[serde(default)]
    pub dropped_median: Option<f64>,
    /// Highest private bytes of the process. Private bytes leave out memory
    /// that the process maps from shared sections; see
    /// [`ProcessSample::private_mb`] and `working_set_mb_peak`.
    pub private_mb_peak: Option<u64>,
    /// Highest working set of the process: what is resident, shared sections
    /// included.
    #[serde(default)]
    pub working_set_mb_peak: Option<u64>,
    /// Highest system commit charge, the whole machine.
    #[serde(default)]
    pub commit_used_mb_peak: Option<u64>,
    /// The highest system commit charge minus the charge just before the
    /// command was started: what the run (and everything else that started or
    /// grew meanwhile) added. `None` without a pre-launch sample in the header.
    #[serde(default)]
    pub commit_delta_mb_peak: Option<u64>,
    /// The smallest distance between the commit limit and the commit charge:
    /// the headroom before the machine refuses an allocation. Low means that
    /// the machine was out of memory and paging, and frame times include it.
    #[serde(default)]
    pub commit_headroom_mb_min: Option<u64>,
    /// The commit charge and the commit limit of the first sample after the
    /// scene started.
    #[serde(default)]
    pub commit_at_start_mb: Option<(u64, u64)>,
    /// The smallest available physical memory ("free RAM") of the run.
    #[serde(default)]
    pub avail_phys_mb_min: Option<u64>,
    /// Median of the dedicated video memory in use on the whole adapter, all
    /// processes together, from `nvidia-smi`, in MiB. It cannot exceed the
    /// adapter's total, so a demand above it is invisible: it is not a
    /// per-process figure.
    pub vram_in_use_mb_median: Option<u32>,
    /// Share of the adapter-wide samples above the budget given in
    /// [`SummaryOptions::vram_budget_mb`]; `None` when no budget was given.
    #[serde(default)]
    pub vram_over_budget_share: Option<f64>,
    /// Median GPU utilisation, in percent (the share of time something was
    /// running, not shader occupancy).
    #[serde(default)]
    pub gpu_util_pct_median: Option<u32>,
    /// Median of the dedicated video memory held by the measured process
    /// alone, from the performance counters, in MiB.
    #[serde(default)]
    pub process_vram_mb_median: Option<u32>,
    /// Highest dedicated video memory held by the measured process, in MiB.
    #[serde(default)]
    pub process_vram_mb_peak: Option<u64>,
    /// Highest shared (system) memory that the measured process gave to the
    /// GPU, in MiB.
    #[serde(default)]
    pub process_shared_gpu_mb_peak: Option<u64>,
    /// Share of the layer's own room lines whose in-use figure is above the
    /// budget printed on the same line, from 0 to 1. These are the layer's
    /// figures, and the budget moves during a run. It is not the share of
    /// lines that said "no room" (that is `no_room_share`).
    pub over_budget_share: Option<f64>,
    /// Share of the room lines that say `no room`, from 0 to 1.
    #[serde(default)]
    pub no_room_share: Option<f64>,
    /// Median number of textures waiting in the upload queue.
    pub textures_waiting_median: Option<u32>,
}

/// What a summary is told that the run records do not hold.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SummaryOptions {
    /// The video memory budget of the adapter, in MiB, for the share of
    /// samples above it. The budget is what Windows offers at the moment; `bench`
    /// does not record it, so it is given when the summary is made.
    pub vram_budget_mb: Option<u32>,
}

/// Summarises a run. Only records after the first `SceneStart` count; a run
/// that never started its scene has no measurements.
pub fn summarize(records: &[Record]) -> RunSummary {
    summarize_with(records, SummaryOptions::default())
}

/// Like [`summarize`], with what the records do not hold.
pub fn summarize_with(records: &[Record], options: SummaryOptions) -> RunSummary {
    let header = records.iter().find_map(|record| match record {
        Record::Header(header) => Some(header),
        _ => None,
    });
    let pre_launch_commit = header
        .and_then(|header| header.pre_launch.as_ref())
        .map(|sample| sample.commit_used_mb);
    // The last `End` decides; a run with none was cut short.
    let (complete, end_reason) = records
        .iter()
        .rev()
        .find_map(|record| match record {
            Record::End { complete, reason } => Some((*complete, Some(reason.clone()))),
            _ => None,
        })
        .unwrap_or((false, None));
    let scene = records
        .iter()
        .position(|record| matches!(record, Record::SceneStart { .. }));
    let scene_start_s = scene.and_then(|at| match &records[at] {
        Record::SceneStart { t_s } => Some(*t_s),
        _ => None,
    });
    let in_scene = match scene {
        Some(start) => &records[start + 1..],
        None => &[],
    };

    let mut frame_ms_by_band: BTreeMap<Band, Vec<f64>> = BTreeMap::new();
    let (mut frame_ms, mut being_made, mut dropped) = (Vec::new(), Vec::new(), Vec::new());
    let mut being_made_max = None;
    let mut frame_lines = 0_usize;
    let mut ticks = 0_usize;
    let mut textures_waiting = Vec::new();
    let (mut private_mb, mut working_set_mb) = (Vec::new(), Vec::new());
    let mut commits: Vec<(u64, u64)> = Vec::new();
    let mut avail_phys_mb = Vec::new();
    let (mut vram_used_mb, mut gpu_util_pct) = (Vec::new(), Vec::new());
    let (mut process_vram_mb, mut process_shared_mb) = (Vec::new(), Vec::new());
    let (mut rooms, mut over_budget, mut no_room) = (0_usize, 0_usize, 0_usize);
    for record in in_scene {
        match record {
            Record::Frame { line, .. } => {
                frame_lines += 1;
                frame_ms.push(line.frame_ms);
                being_made.push(f64::from(line.being_made));
                being_made_max = being_made_max.max(Some(line.being_made));
                dropped.push(f64::from(line.dropped));
                if let Some(band) = band_of(line.draws) {
                    frame_ms_by_band
                        .entry(band)
                        .or_default()
                        .push(line.frame_ms);
                }
                textures_waiting.extend(line.textures_waiting);
            }
            Record::Tick(tick) => {
                ticks += 1;
                private_mb.extend(tick.process.as_ref().map(|p| p.private_mb));
                working_set_mb.extend(tick.process.as_ref().map(|p| p.working_set_mb));
                // A zero limit is the all-zero sample that older tools wrote
                // when the system call failed: not data.
                if let Some(system) = tick.system.as_ref().filter(|s| s.commit_limit_mb > 0) {
                    commits.push((system.commit_used_mb, system.commit_limit_mb));
                    avail_phys_mb.push(system.avail_phys_mb);
                }
                if let Some(gpu) = &tick.gpu {
                    vram_used_mb.push(gpu.vram_used_mb);
                    gpu_util_pct.push(gpu.util_pct);
                }
                if let Some(own) = &tick.process_gpu {
                    process_vram_mb.push(own.dedicated_mb);
                    process_shared_mb.push(own.shared_mb);
                }
            }
            Record::Room { line, .. } => {
                rooms += 1;
                over_budget += usize::from(line.in_use_mb > line.budget_mb);
                no_room += usize::from(!line.has_room);
            }
            Record::Header(_)
            | Record::Switches(_)
            | Record::SceneStart { .. }
            | Record::Config { .. }
            | Record::End { .. }
            | Record::Unknown => {}
        }
    }

    let commit_used_mb_peak = commits.iter().map(|&(used, _)| used).max();
    let share = |count: usize, of: usize| (of > 0).then(|| count as f64 / of as f64);
    RunSummary {
        label: header.map(|h| h.label.clone()).unwrap_or_default(),
        layer: header.map(|h| h.layer.clone()).unwrap_or_default(),
        route: header.map(|h| h.route.clone()).unwrap_or_default(),
        complete,
        end_reason,
        scene_start_s,
        frame_lines,
        ticks,
        gpu_ticks: vram_used_mb.len(),
        process_gpu_ticks: process_vram_mb.len(),
        frame_ms_median_by_band: frame_ms_by_band
            .into_iter()
            .filter_map(|(band, values)| Some((band, (median(&values)?, values.len()))))
            .collect(),
        frame_ms_median: median(&frame_ms),
        being_made_median: median(&being_made),
        being_made_max,
        dropped_median: median(&dropped),
        private_mb_peak: private_mb.into_iter().max(),
        working_set_mb_peak: working_set_mb.into_iter().max(),
        commit_used_mb_peak,
        commit_delta_mb_peak: pre_launch_commit
            .zip(commit_used_mb_peak)
            .map(|(before, peak)| peak.saturating_sub(before)),
        commit_headroom_mb_min: commits
            .iter()
            .map(|&(used, limit)| limit.saturating_sub(used))
            .min(),
        commit_at_start_mb: commits.first().copied(),
        avail_phys_mb_min: avail_phys_mb.into_iter().min(),
        vram_over_budget_share: options.vram_budget_mb.and_then(|budget| {
            share(
                vram_used_mb.iter().filter(|&&used| used > budget).count(),
                vram_used_mb.len(),
            )
        }),
        vram_in_use_mb_median: median_u32(vram_used_mb),
        gpu_util_pct_median: median_u32(gpu_util_pct),
        process_vram_mb_median: median_u32(
            process_vram_mb
                .iter()
                .map(|&mb| u32::try_from(mb).unwrap_or(u32::MAX))
                .collect(),
        ),
        process_vram_mb_peak: process_vram_mb.into_iter().max(),
        process_shared_gpu_mb_peak: process_shared_mb.into_iter().max(),
        over_budget_share: share(over_budget, rooms),
        no_room_share: share(no_room, rooms),
        textures_waiting_median: median_u32(textures_waiting),
    }
}

/// The median of the finite values: the middle one, or for an even count the
/// mean of the two middle ones. `None` if there is no finite value.
pub(crate) fn median(values: &[f64]) -> Option<f64> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        count if count % 2 == 1 => Some(sorted[middle]),
        _ => Some((sorted[middle - 1] + sorted[middle]) / 2.0),
    }
}

/// Like [`median`] for whole numbers; the mean of the two middle values of an
/// even count is rounded half up.
fn median_u32(mut values: Vec<u32>) -> Option<u32> {
    values.sort_unstable();
    let middle = values.len() / 2;
    match values.len() {
        0 => None,
        count if count % 2 == 1 => Some(values[middle]),
        _ => {
            let sum = u64::from(values[middle - 1]) + u64::from(values[middle]);
            // At most u32::MAX, since it is the mean of two u32 values.
            Some(sum.div_ceil(2) as u32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> RunHeader {
        RunHeader {
            label: "baseline-1".into(),
            layer: "none".into(),
            route: "slim-shady-loop".into(),
            started_utc: "2026-11-29T03:40:00Z".into(),
            command: vec!["scarturtlett.exe".into(), "--route".into(), "loop".into()],
            switches: Some(SwitchesLine {
                console: "series-s".into(),
                build: "release".into(),
                switches: vec![("VICTORY_DLSS".into(), "1".into())],
            }),
            ..RunHeader::default()
        }
    }

    fn frame_line(draws: u32, frame_ms: f64, waiting: Option<u32>) -> FrameLine {
        FrameLine {
            utc: "2026-11-29T03:42:07.120473Z".into(),
            fps: 30.0,
            frame_ms,
            preparing_ms: 1.4,
            gpu_wait_ms: 0.0,
            copy_back_ms: 0.0,
            draws,
            dropped: 0,
            being_made: 0,
            textures_waiting: waiting,
        }
    }

    fn room_line(in_use_mb: u32, budget_mb: u32) -> RoomLine {
        RoomLine {
            utc: "2026-11-29T03:42:02.053127Z".into(),
            in_use_mb,
            committed_mb: Some(2763),
            line_mb: 4709,
            budget_mb,
            has_room: in_use_mb <= budget_mb,
        }
    }

    fn frame(t_s: f64, draws: u32, frame_ms: f64) -> Record {
        Record::Frame {
            t_s,
            line: frame_line(draws, frame_ms, None),
        }
    }

    fn waiting(t_s: f64, count: u32) -> Record {
        Record::Frame {
            t_s,
            line: frame_line(5000, 80.0, Some(count)),
        }
    }

    fn room(t_s: f64, in_use_mb: u32, budget_mb: u32) -> Record {
        Record::Room {
            t_s,
            line: room_line(in_use_mb, budget_mb),
        }
    }

    fn system(commit_used_mb: u64, commit_limit_mb: u64, avail_phys_mb: u64) -> SystemSample {
        SystemSample {
            commit_used_mb,
            commit_limit_mb,
            avail_phys_mb,
        }
    }

    fn tick(t_s: f64, private_mb: Option<u64>, vram_used_mb: Option<u32>) -> Record {
        Record::Tick(Tick {
            t_s,
            process: private_mb.map(|private_mb| ProcessSample {
                private_mb,
                working_set_mb: private_mb / 2,
            }),
            system: Some(system(9000, 40000, 7000)),
            gpu: vram_used_mb.map(|vram_used_mb| GpuSample {
                vram_used_mb,
                vram_total_mb: 6144,
                util_pct: 90,
                power_w: Some(5.31),
                temp_c: Some(43),
            }),
            process_gpu: None,
            gpu_age_ms: None,
            process_gpu_age_ms: None,
        })
    }

    /// A tick with the memory figures of the machine and of the process, and
    /// no GPU.
    fn memory_tick(t_s: f64, working_set_mb: u64, system: Option<SystemSample>) -> Record {
        Record::Tick(Tick {
            t_s,
            process: Some(ProcessSample {
                private_mb: 100,
                working_set_mb,
            }),
            system,
            gpu: None,
            process_gpu: None,
            gpu_age_ms: None,
            process_gpu_age_ms: None,
        })
    }

    fn scene_start(t_s: f64) -> Record {
        Record::SceneStart { t_s }
    }

    fn end(complete: bool) -> Record {
        Record::End {
            complete,
            reason: if complete { "route finished" } else { "killed" }.into(),
        }
    }

    fn sample_records() -> Vec<Record> {
        vec![
            Record::Header(header()),
            scene_start(12.5),
            tick(13.0, Some(4100), Some(732)),
            tick(14.0, None, None),
            frame(14.2, 5000, 33.3),
            room(15.0, 688, 5233),
            end(true),
        ]
    }

    fn write_all(records: &[Record]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for record in records {
            write_record(&mut bytes, record).expect("writing to memory");
        }
        bytes
    }

    fn band_summary(records: &[Record]) -> BTreeMap<Band, (f64, usize)> {
        summarize(records).frame_ms_median_by_band
    }

    fn read_back(bytes: Vec<u8>) -> anyhow::Result<Vec<Record>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.jsonl");
        std::fs::write(&path, bytes).unwrap();
        read_run(&path)
    }

    #[test]
    fn band_edges() {
        assert_eq!(band_of(999), None);
        assert_eq!(band_of(1000), Some(Band::D1to3k));
        assert_eq!(band_of(2999), Some(Band::D1to3k));
        assert_eq!(band_of(3000), Some(Band::D3to4_5k));
        assert_eq!(band_of(4499), Some(Band::D3to4_5k));
        assert_eq!(band_of(4500), Some(Band::D4_5to6_5k));
        assert_eq!(band_of(6499), Some(Band::D4_5to6_5k));
        assert_eq!(band_of(6500), Some(Band::D6_5to9k));
        assert_eq!(band_of(8999), Some(Band::D6_5to9k));
        assert_eq!(band_of(9000), Some(Band::D9kPlus));
        assert_eq!(band_of(u32::MAX), Some(Band::D9kPlus));
        assert_eq!(band_of(0), None);
    }

    #[test]
    fn jsonl_round_trip() {
        let mut records = sample_records();
        // Both shapes of a configuration change: with and without A/B sides.
        records.insert(
            records.len() - 1,
            Record::Config {
                t_s: 16.25,
                generation: 3,
                side: Some("B".into()),
                changed: vec!["render.upscale".into(), "pool_mb".into()],
            },
        );
        records.insert(
            records.len() - 1,
            Record::Config {
                t_s: 17.0,
                generation: 4,
                side: None,
                changed: vec![],
            },
        );
        // A late switches line, a tick without a system sample and one with a
        // per-process GPU sample.
        records.insert(
            2,
            Record::Switches(SwitchesLine {
                console: "series-s".into(),
                build: "release".into(),
                switches: vec![("A".into(), "1".into())],
            }),
        );
        records.insert(
            3,
            Record::Tick(Tick {
                t_s: 13.5,
                process: None,
                system: None,
                gpu: None,
                process_gpu: Some(ProcessGpuSample {
                    dedicated_mb: 4096,
                    shared_mb: 12,
                }),
                gpu_age_ms: None,
                process_gpu_age_ms: None,
            }),
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.jsonl");
        std::fs::write(&path, write_all(&records)).unwrap();
        assert_eq!(read_run(&path).unwrap(), records);
    }

    #[test]
    fn read_run_skips_torn_last_line() {
        let records = sample_records();
        let mut bytes = write_all(&records);
        bytes.extend_from_slice(br#"{"type":"frame","t_s":16.0,"line":{"utc":"2026-11-29T03:4"#);
        assert_eq!(read_back(bytes).unwrap(), records);
    }

    #[test]
    fn summary_ignores_frames_before_scene_start() {
        let records = vec![
            Record::Header(header()),
            frame(1.0, 5000, 1000.0),
            tick(2.0, Some(99_999), Some(6000)),
            room(3.0, 9999, 5233),
            waiting(3.5, 4000),
            scene_start(4.0),
            frame(5.0, 5000, 80.0),
            end(true),
        ];
        let summary = summarize(&records);
        assert_eq!(
            summary.frame_ms_median_by_band,
            BTreeMap::from([(Band::D4_5to6_5k, (80.0, 1))])
        );
        assert_eq!(summary.private_mb_peak, None);
        assert_eq!(summary.working_set_mb_peak, None);
        assert_eq!(summary.commit_used_mb_peak, None);
        assert_eq!(summary.vram_in_use_mb_median, None);
        assert_eq!(summary.over_budget_share, None);
        assert_eq!(summary.textures_waiting_median, None);
        assert_eq!(summary.frame_lines, 1);
    }

    #[test]
    fn summary_median_by_band() {
        let records = vec![
            scene_start(0.0),
            frame(1.0, 5000, 90.0),
            frame(2.0, 5000, 70.0),
            frame(3.0, 5000, 80.0),
        ];
        assert_eq!(
            band_summary(&records),
            BTreeMap::from([(Band::D4_5to6_5k, (80.0, 3))])
        );
    }

    #[test]
    fn summary_over_budget_share() {
        let records = vec![
            scene_start(0.0),
            room(1.0, 688, 5233),
            room(2.0, 5300, 5233),
            room(3.0, 5233, 5233),
            room(4.0, 100, 5233),
        ];
        assert_eq!(summarize(&records).over_budget_share, Some(0.25));
    }

    #[test]
    fn over_budget_is_in_use_above_the_budget_of_the_same_line_not_no_room() {
        // The last room line of a real run: 5774 in use against a budget of
        // 5119, and the layer still says `room`. The two shares differ.
        let say_no_room = |t_s: f64| Record::Room {
            t_s,
            line: RoomLine {
                has_room: false,
                ..room_line(100, 5233)
            },
        };
        let over_but_room = |t_s: f64| Record::Room {
            t_s,
            line: RoomLine {
                has_room: true,
                ..room_line(5774, 5119)
            },
        };
        let records = vec![
            scene_start(0.0),
            over_but_room(1.0),
            over_but_room(2.0),
            say_no_room(3.0),
            room(4.0, 688, 5233),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.over_budget_share, Some(0.5));
        assert_eq!(summary.no_room_share, Some(0.25));
        assert_eq!(summarize(&[scene_start(0.0)]).no_room_share, None);
    }

    #[test]
    fn summary_without_end_record_is_incomplete() {
        let mut records = sample_records();
        records.pop();
        assert!(!summarize(&records).complete);
        assert!(summarize(&sample_records()).complete);
    }

    // Beyond the brief: the rest of the summary rules and the file format.

    #[test]
    fn summary_takes_label_layer_and_route_from_the_header() {
        let summary = summarize(&sample_records());
        assert_eq!(summary.label, "baseline-1");
        assert_eq!(summary.layer, "none");
        assert_eq!(summary.route, "slim-shady-loop");
        let headerless = summarize(&[scene_start(0.0)]);
        assert_eq!(
            (
                headerless.label.as_str(),
                headerless.layer.as_str(),
                headerless.route.as_str()
            ),
            ("", "", "")
        );
    }

    #[test]
    fn summary_carries_the_reason_of_the_last_end_record() {
        assert_eq!(
            summarize(&sample_records()).end_reason.as_deref(),
            Some("route finished")
        );
        let mut records = sample_records();
        records.pop();
        assert_eq!(summarize(&records).end_reason, None);
        records.push(end(false));
        records.push(Record::End {
            complete: false,
            reason: "process exited early".into(),
        });
        assert_eq!(
            summarize(&records).end_reason.as_deref(),
            Some("process exited early")
        );
    }

    #[test]
    fn a_summary_saved_before_end_reason_existed_still_loads() {
        let json = r#"{"label":"a","layer":"none","complete":true,
            "frame_ms_median_by_band":{},"private_mb_peak":null,
            "vram_in_use_mb_median":null,"over_budget_share":null,
            "textures_waiting_median":null}"#;
        let summary: RunSummary = serde_json::from_str(json).unwrap();
        assert_eq!(summary.end_reason, None);
        // And every field added since has its default.
        assert_eq!(summary.route, "");
        assert_eq!(summary.frame_lines, 0);
        assert_eq!(summary.working_set_mb_peak, None);
        assert_eq!(summary.no_room_share, None);
    }

    #[test]
    fn summary_of_an_end_that_is_not_complete_is_incomplete() {
        let mut records = sample_records();
        records.pop();
        records.push(end(false));
        assert!(!summarize(&records).complete);
    }

    #[test]
    fn summary_median_of_an_even_count_is_the_mean_of_the_middle_two() {
        let records = vec![
            scene_start(0.0),
            frame(1.0, 5000, 70.0),
            frame(2.0, 5000, 90.0),
            frame(3.0, 5000, 80.0),
            frame(4.0, 5000, 100.0),
        ];
        assert_eq!(
            band_summary(&records),
            BTreeMap::from([(Band::D4_5to6_5k, (85.0, 4))])
        );
    }

    #[test]
    fn summary_has_no_entry_for_a_band_without_frames_or_below_1000_draws() {
        let records = vec![
            scene_start(0.0),
            frame(1.0, 999, 10.0),
            frame(2.0, 1000, 20.0),
            frame(3.0, 9000, 90.0),
        ];
        assert_eq!(
            band_summary(&records),
            BTreeMap::from([(Band::D1to3k, (20.0, 1)), (Band::D9kPlus, (90.0, 1))])
        );
    }

    #[test]
    fn summary_without_a_scene_start_has_no_measurements() {
        let records = vec![
            Record::Header(header()),
            frame(1.0, 5000, 80.0),
            tick(2.0, Some(4000), Some(700)),
            room(3.0, 5300, 5233),
            end(true),
        ];
        let summary = summarize(&records);
        assert!(summary.complete);
        assert!(summary.frame_ms_median_by_band.is_empty());
        assert_eq!(summary.private_mb_peak, None);
        assert_eq!(summary.over_budget_share, None);
        assert_eq!(summary.scene_start_s, None);
        assert_eq!(summary.frame_lines, 0);
    }

    #[test]
    fn summary_private_peak_vram_median_and_textures_waiting() {
        let records = vec![
            scene_start(0.0),
            tick(1.0, Some(4100), Some(700)),
            tick(2.0, Some(4800), Some(900)),
            tick(3.0, Some(4300), Some(800)),
            tick(4.0, None, None),
            waiting(5.0, 10),
            waiting(6.0, 30),
            frame(7.0, 5000, 80.0),
            waiting(8.0, 20),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.private_mb_peak, Some(4800));
        assert_eq!(summary.vram_in_use_mb_median, Some(800));
        assert_eq!(summary.gpu_util_pct_median, Some(90));
        assert_eq!(summary.textures_waiting_median, Some(20));
    }

    #[test]
    fn summary_integer_median_of_an_even_count_rounds_half_up() {
        let records = vec![
            scene_start(0.0),
            tick(1.0, None, Some(700)),
            tick(2.0, None, Some(701)),
        ];
        assert_eq!(summarize(&records).vram_in_use_mb_median, Some(701));
    }

    #[test]
    fn summary_survives_a_json_round_trip() {
        let summary = summarize(&[
            Record::Header(header()),
            scene_start(0.0),
            frame(1.0, 5000, 80.0),
            frame(2.0, 9500, 120.5),
            room(3.0, 5300, 5233),
            tick(4.0, Some(4100), Some(700)),
            end(true),
        ]);
        let json = serde_json::to_string(&summary).unwrap();
        assert_eq!(serde_json::from_str::<RunSummary>(&json).unwrap(), summary);
    }

    #[test]
    fn the_working_set_the_commit_and_the_headroom_are_summarised() {
        let records = vec![
            Record::Header(RunHeader {
                pre_launch: Some(system(20_000, 46_000, 9_000)),
                ..header()
            }),
            // Before the scene: not counted.
            memory_tick(1.0, 99_999, Some(system(45_900, 46_000, 10))),
            scene_start(2.0),
            memory_tick(3.0, 22_000, Some(system(45_734, 46_584, 601))),
            memory_tick(4.0, 22_500, Some(system(46_007, 46_584, 560))),
            // The limit grew (a page file was extended), and one sample failed.
            memory_tick(5.0, 21_900, Some(system(45_000, 47_630, 1_440))),
            memory_tick(6.0, 21_000, None),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.working_set_mb_peak, Some(22_500));
        assert_eq!(summary.commit_used_mb_peak, Some(46_007));
        // 46007 - 20000: what the run (and anything else) added.
        assert_eq!(summary.commit_delta_mb_peak, Some(26_007));
        // The closest approach to the limit: 46584 - 46007.
        assert_eq!(summary.commit_headroom_mb_min, Some(577));
        assert_eq!(summary.commit_at_start_mb, Some((45_734, 46_584)));
        assert_eq!(summary.avail_phys_mb_min, Some(560));
    }

    #[test]
    fn without_a_pre_launch_sample_there_is_no_commit_delta() {
        let records = vec![
            Record::Header(header()),
            scene_start(1.0),
            memory_tick(2.0, 10, Some(system(9000, 40_000, 7000))),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.commit_used_mb_peak, Some(9000));
        assert_eq!(summary.commit_delta_mb_peak, None);
        // A commit below the pre-launch charge is no negative number.
        let records = vec![
            Record::Header(RunHeader {
                pre_launch: Some(system(20_000, 40_000, 7000)),
                ..header()
            }),
            scene_start(1.0),
            memory_tick(2.0, 10, Some(system(9000, 40_000, 7000))),
        ];
        assert_eq!(summarize(&records).commit_delta_mb_peak, Some(0));
    }

    #[test]
    fn an_all_zero_system_sample_from_an_older_tool_is_not_data() {
        let records = vec![
            scene_start(1.0),
            memory_tick(2.0, 10, Some(system(0, 0, 0))),
            memory_tick(3.0, 10, Some(system(9000, 40_000, 7000))),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.avail_phys_mb_min, Some(7000));
        assert_eq!(summary.commit_headroom_mb_min, Some(31_000));
        assert_eq!(summary.commit_at_start_mb, Some((9000, 40_000)));
    }

    #[test]
    fn the_pipelines_being_made_and_the_dropped_draws_are_summarised() {
        let with = |being_made: u32, dropped: u32| {
            let mut line = frame_line(5000, 80.0, None);
            line.being_made = being_made;
            line.dropped = dropped;
            Record::Frame { t_s: 1.0, line }
        };
        let records = vec![
            // Before the scene: not counted.
            with(900, 900),
            scene_start(2.0),
            with(0, 270),
            with(0, 350),
            with(243, 300),
            with(0, 310),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.frame_lines, 4);
        assert_eq!(summary.being_made_median, Some(0.0));
        assert_eq!(summary.being_made_max, Some(243));
        assert_eq!(summary.dropped_median, Some(305.0));
        assert_eq!(summary.scene_start_s, Some(2.0));
        assert_eq!(summary.frame_ms_median, Some(80.0));
        // A median above zero is not rounded away.
        let records = vec![scene_start(0.0), with(10, 0), with(201, 0)];
        assert_eq!(summarize(&records).being_made_median, Some(105.5));
    }

    #[test]
    fn the_process_own_gpu_memory_is_summarised() {
        let own = |t_s: f64, dedicated_mb: u64, shared_mb: u64| {
            Record::Tick(Tick {
                t_s,
                process: None,
                system: None,
                gpu: None,
                process_gpu: Some(ProcessGpuSample {
                    dedicated_mb,
                    shared_mb,
                }),
                gpu_age_ms: None,
                process_gpu_age_ms: None,
            })
        };
        let records = vec![
            own(0.5, 9999, 9999),
            scene_start(1.0),
            own(2.0, 4000, 10),
            own(3.0, 5200, 300),
            own(4.0, 4800, 40),
            memory_tick(5.0, 1, None),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.process_vram_mb_median, Some(4800));
        assert_eq!(summary.process_vram_mb_peak, Some(5200));
        assert_eq!(summary.process_shared_gpu_mb_peak, Some(300));
        assert_eq!(summarize(&[scene_start(0.0)]).process_vram_mb_median, None);
    }

    #[test]
    fn the_share_of_adapter_samples_over_a_budget_needs_the_budget() {
        let records = vec![
            scene_start(0.0),
            tick(1.0, None, Some(5000)),
            tick(2.0, None, Some(5300)),
            tick(3.0, None, Some(5233)),
            tick(4.0, None, Some(5900)),
        ];
        assert_eq!(summarize(&records).vram_over_budget_share, None);
        let options = SummaryOptions {
            vram_budget_mb: Some(5233),
        };
        // Equal to the budget is not over it.
        assert_eq!(
            summarize_with(&records, options).vram_over_budget_share,
            Some(0.5)
        );
        assert_eq!(
            summarize_with(&[scene_start(0.0)], options).vram_over_budget_share,
            None
        );
    }

    #[test]
    fn write_record_writes_one_tagged_json_line() {
        let bytes = write_all(&[scene_start(12.5)]);
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(text, "{\"type\":\"scene_start\",\"t_s\":12.5}\n");
    }

    #[test]
    fn every_record_kind_has_its_own_type_tag() {
        let text = String::from_utf8(write_all(&sample_records())).unwrap();
        let tags = [
            "header",
            "scene_start",
            "tick",
            "tick",
            "frame",
            "room",
            "end",
        ];
        assert_eq!(text.lines().count(), tags.len());
        for (line, tag) in text.lines().zip(tags) {
            assert!(
                line.starts_with(&format!("{{\"type\":\"{tag}\"")),
                "line: {line}"
            );
        }
    }

    #[test]
    fn a_config_record_is_one_tagged_line() {
        let record = Record::Config {
            t_s: 16.25,
            generation: 3,
            side: Some("B".into()),
            changed: vec!["x".into()],
        };
        let text = String::from_utf8(write_all(&[record])).unwrap();
        assert_eq!(
            text,
            "{\"type\":\"config\",\"t_s\":16.25,\"generation\":3,\"side\":\"B\",\"changed\":[\"x\"]}\n"
        );
    }

    #[test]
    fn summaries_ignore_config_and_switches_records() {
        let plain = vec![scene_start(0.0), frame(1.0, 5000, 80.0), end(true)];
        let mut with_config = plain.clone();
        with_config.insert(
            1,
            Record::Config {
                t_s: 0.5,
                generation: 1,
                side: None,
                changed: vec!["x".into()],
            },
        );
        with_config.insert(
            1,
            Record::Switches(SwitchesLine {
                console: "series-s".into(),
                build: "release".into(),
                switches: vec![],
            }),
        );
        assert_eq!(summarize(&with_config), summarize(&plain));
    }

    #[test]
    fn f64_values_survive_the_file_exactly() {
        let t_s = 0.1 + 0.2;
        let records = vec![
            Record::SceneStart { t_s },
            frame(1.0 / 3.0, 5000, 33.333_333_333_333_336),
        ];
        assert_eq!(read_back(write_all(&records)).unwrap(), records);
    }

    #[test]
    fn read_run_of_an_empty_file_is_empty_and_of_a_missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.jsonl");
        std::fs::write(&empty, b"").unwrap();
        assert_eq!(read_run(&empty).unwrap(), vec![]);
        assert!(read_run(&dir.path().join("missing.jsonl")).is_err());
    }

    #[test]
    fn read_run_skips_blank_lines_and_accepts_crlf() {
        let text = String::from_utf8(write_all(&sample_records())).unwrap();
        let spaced = text.replace('\n', "\r\n\r\n");
        assert_eq!(read_back(spaced.into_bytes()).unwrap(), sample_records());
    }

    #[test]
    fn read_run_drops_a_last_line_cut_inside_a_multibyte_character() {
        let records = sample_records();
        let mut bytes = write_all(&records);
        // `é` is two bytes; keep only the first.
        bytes.extend_from_slice(b"{\"type\":\"end\",\"complete\":true,\"reason\":\"caf\xC3");
        assert_eq!(read_back(bytes).unwrap(), records);
    }

    #[test]
    fn read_run_names_a_bad_line_that_is_not_the_last() {
        let mut bytes = write_all(&sample_records()[..2]);
        bytes.extend_from_slice(b"{\"type\":\"scene_st\n");
        bytes.extend_from_slice(&write_all(&sample_records()[2..]));
        let error = read_back(bytes).unwrap_err().to_string();
        assert!(error.contains("line 3"), "error: {error}");
    }

    #[test]
    fn a_run_that_loses_its_end_record_to_a_torn_line_is_incomplete() {
        let mut bytes = write_all(&sample_records()[..6]);
        bytes.extend_from_slice(b"{\"type\":\"end\",\"compl");
        assert!(!summarize(&read_back(bytes).unwrap()).complete);
    }

    #[test]
    fn a_record_of_a_type_this_version_does_not_know_is_read_and_ignored() {
        // A newer tool wrote a record type of its own in the middle of the file.
        let mut bytes = write_all(&sample_records()[..3]);
        bytes.extend_from_slice(b"{\"type\":\"native_frame\",\"t_s\":13.5,\"cpu_ms\":1.5}\n");
        bytes.extend_from_slice(&write_all(&sample_records()[3..]));
        let records = read_back(bytes).expect("an unknown record is not an error");
        assert_eq!(records.len(), sample_records().len() + 1);
        assert_eq!(records[3], Record::Unknown);
        let known: Vec<Record> = records
            .iter()
            .filter(|record| **record != Record::Unknown)
            .cloned()
            .collect();
        assert_eq!(known, sample_records());
        assert_eq!(summarize(&records), summarize(&sample_records()));
    }

    #[test]
    fn a_known_record_type_with_the_wrong_shape_is_still_an_error() {
        let mut bytes = write_all(&sample_records()[..2]);
        bytes.extend_from_slice(b"{\"type\":\"scene_start\",\"t_s\":\"soon\"}\n");
        bytes.extend_from_slice(&write_all(&sample_records()[2..]));
        let error = read_back(bytes).unwrap_err().to_string();
        assert!(error.contains("line 3"), "error: {error}");
    }

    #[test]
    fn the_header_has_a_format_version_and_an_older_header_still_loads() {
        assert_eq!(RunHeader::default().format, FORMAT_VERSION);
        let text = String::from_utf8(write_all(&[Record::Header(header())])).unwrap();
        assert!(
            text.contains(&format!("\"format\":{FORMAT_VERSION}")),
            "{text}"
        );
        // The header of a file from before the field existed.
        let old = r#"{"type":"header","label":"a","layer":"b","route":"c","started_utc":"d","command":["x"],"switches":null}"#;
        let Record::Header(old) = serde_json::from_str::<Record>(old).unwrap() else {
            panic!("not a header");
        };
        assert_eq!(old.format, 0);
        assert_eq!(
            (old.pre_launch, old.scene_draws, old.loading_draws),
            (None, None, None)
        );
    }

    #[test]
    fn a_tick_from_before_the_per_process_sample_and_the_optional_system_still_loads() {
        // A tick of the first measurements, copied in shape.
        let line = r#"{"type":"tick","t_s":70.8987079,"process":{"private_mb":20228,"working_set_mb":22014},"system":{"commit_used_mb":45734,"commit_limit_mb":46584,"avail_phys_mb":601},"gpu":{"vram_used_mb":5799,"vram_total_mb":6144,"util_pct":98,"power_w":37.62,"temp_c":69}}"#;
        let Record::Tick(tick) = serde_json::from_str::<Record>(line).unwrap() else {
            panic!("not a tick");
        };
        assert_eq!(tick.process_gpu, None);
        assert_eq!(tick.system.map(|s| s.commit_used_mb), Some(45734));
        let no_system = r#"{"type":"tick","t_s":1.0,"process":null,"system":null,"gpu":null}"#;
        let Record::Tick(tick) = serde_json::from_str::<Record>(no_system).unwrap() else {
            panic!("not a tick");
        };
        assert_eq!(tick.system, None);
    }

    // The age of the GPU samples (format 2).

    fn gpu_sample(vram_used_mb: u32) -> GpuSample {
        GpuSample {
            vram_used_mb,
            vram_total_mb: 6144,
            util_pct: 90,
            power_w: None,
            temp_c: None,
        }
    }

    /// A tick with the GPU samples and how old they were; the memory figures
    /// are not the point.
    fn aged_tick(t_s: f64, gpu: Option<(u32, u32)>, process_gpu: Option<(u64, u32)>) -> Record {
        Record::Tick(Tick {
            t_s,
            process: None,
            system: None,
            gpu: gpu.map(|(vram_used_mb, _)| gpu_sample(vram_used_mb)),
            process_gpu: process_gpu.map(|(dedicated_mb, _)| ProcessGpuSample {
                dedicated_mb,
                shared_mb: 0,
            }),
            gpu_age_ms: gpu.map(|(_, age)| age),
            process_gpu_age_ms: process_gpu.map(|(_, age)| age),
        })
    }

    fn tick_of(record: Record) -> Tick {
        match record {
            Record::Tick(tick) => tick,
            other => panic!("not a tick: {other:?}"),
        }
    }

    #[test]
    fn a_tick_with_the_age_of_its_gpu_samples_round_trips() {
        let records = vec![
            aged_tick(4.0, Some((700, 250)), Some((4096, 1200))),
            aged_tick(5.0, Some((710, 0)), None),
            aged_tick(6.0, None, Some((4100, 2999))),
            aged_tick(7.0, None, None),
        ];
        let text = String::from_utf8(write_all(&records)).unwrap();
        assert!(text.contains("\"gpu_age_ms\":250"), "{text}");
        assert!(text.contains("\"process_gpu_age_ms\":1200"), "{text}");
        assert_eq!(read_back(text.into_bytes()).unwrap(), records);
    }

    #[test]
    fn a_tick_without_ages_is_written_in_the_shape_of_format_1() {
        let line = String::from_utf8(write_all(&[aged_tick(7.0, None, None)])).unwrap();
        assert!(!line.contains("age"), "{line}");
    }

    #[test]
    fn a_tick_from_before_the_ages_loads_with_no_age() {
        // A tick of the first measurements, and one of format 1 with the
        // per-process sample: neither knows the age fields.
        let old = r#"{"type":"tick","t_s":70.8987079,"process":{"private_mb":20228,"working_set_mb":22014},"system":{"commit_used_mb":45734,"commit_limit_mb":46584,"avail_phys_mb":601},"gpu":{"vram_used_mb":5799,"vram_total_mb":6144,"util_pct":98,"power_w":37.62,"temp_c":69}}"#;
        let v1 = r#"{"type":"tick","t_s":71.9,"process":null,"system":null,"gpu":{"vram_used_mb":5800,"vram_total_mb":6144,"util_pct":97,"power_w":null,"temp_c":null},"process_gpu":{"dedicated_mb":4096,"shared_mb":12}}"#;
        for line in [old, v1] {
            let tick = tick_of(serde_json::from_str::<Record>(line).unwrap());
            assert!(tick.gpu.is_some(), "{line}");
            assert_eq!((tick.gpu_age_ms, tick.process_gpu_age_ms), (None, None));
        }
    }

    #[test]
    fn a_tick_with_a_field_this_version_does_not_know_still_loads() {
        // What a newer tool might add: the fields that are known are read, the
        // others ignored, and the unknown record type stays `Unknown`.
        let line = r#"{"type":"tick","t_s":2.5,"process":null,"system":null,"gpu":{"vram_used_mb":1,"vram_total_mb":2,"util_pct":3,"fan_pct":40},"gpu_age_ms":120,"gpu_source":"nvml","process_gpu_age_ms":null}"#;
        let tick = tick_of(serde_json::from_str::<Record>(line).unwrap());
        assert_eq!(tick.gpu_age_ms, Some(120));
        assert_eq!(tick.process_gpu_age_ms, None);
        assert_eq!(tick.gpu.map(|gpu| gpu.util_pct), Some(3));
    }

    #[test]
    fn a_reader_of_format_1_reads_a_file_with_ages() {
        // The tick as format 1 defined it, which has no age fields and, as
        // serde does by default, ignores what it does not know.
        #[derive(Debug, Deserialize)]
        #[allow(dead_code)]
        struct TickOfFormat1 {
            t_s: f64,
            process: Option<ProcessSample>,
            system: Option<SystemSample>,
            gpu: Option<GpuSample>,
            #[serde(default)]
            process_gpu: Option<ProcessGpuSample>,
        }
        let text = String::from_utf8(write_all(&[aged_tick(
            4.0,
            Some((700, 250)),
            Some((9, 10)),
        )]))
        .unwrap();
        let (_, json) = text.split_once("\"t_s\"").unwrap();
        let old: TickOfFormat1 = serde_json::from_str(&format!("{{\"t_s\"{json}")).unwrap();
        assert_eq!(old.gpu.map(|gpu| gpu.vram_used_mb), Some(700));
        assert_eq!(old.process_gpu.map(|own| own.dedicated_mb), Some(9));
    }

    #[test]
    fn the_format_version_is_2_because_the_gpu_samples_are_no_longer_taken_at_the_tick() {
        // The rule (see the module docs): a field that an older file lacks, or
        // an unknown record, does not need a new number, because readers
        // default and skip; a change in what a field *means* does. In format 2
        // `gpu` and `process_gpu` are the latest finished samples, up to
        // `MAX_SAMPLE_AGE` old, with their age beside them.
        assert_eq!(FORMAT_VERSION, 2);
        assert_eq!(RunHeader::default().format, 2);
        let text = String::from_utf8(write_all(&[Record::Header(header())])).unwrap();
        assert!(text.contains("\"format\":2"), "{text}");
        // Headers of format 0 (no field) and 1 still load, and say so.
        for (json, format) in [
            (
                r#"{"type":"header","label":"a","layer":"b","route":"c","started_utc":"d","command":["x"],"switches":null}"#,
                0,
            ),
            (
                r#"{"type":"header","format":1,"label":"a","layer":"b","route":"c","started_utc":"d","command":["x"],"switches":null}"#,
                1,
            ),
        ] {
            let Record::Header(old) = serde_json::from_str::<Record>(json).unwrap() else {
                panic!("not a header");
            };
            assert_eq!(old.format, format);
        }
    }

    #[test]
    fn the_summary_counts_the_ticks_that_had_a_gpu_value_and_medians_use_only_those() {
        let records = vec![
            // Before the scene: not counted.
            aged_tick(0.5, Some((6000, 10)), Some((5000, 10))),
            scene_start(1.0),
            aged_tick(2.0, None, None),
            aged_tick(3.0, Some((700, 900)), None),
            aged_tick(4.0, Some((800, 1900)), Some((4000, 50))),
            aged_tick(5.0, None, Some((4200, 2000))),
            aged_tick(6.0, Some((900, 40)), Some((4400, 60))),
        ];
        let summary = summarize(&records);
        assert_eq!(summary.ticks, 5);
        assert_eq!(summary.gpu_ticks, 3);
        assert_eq!(summary.process_gpu_ticks, 3);
        assert_eq!(summary.vram_in_use_mb_median, Some(800));
        assert_eq!(summary.gpu_util_pct_median, Some(90));
        assert_eq!(summary.process_vram_mb_median, Some(4200));
        assert_eq!(summary.process_vram_mb_peak, Some(4400));
        // The share is of the ticks that have a value, not of all ticks.
        let options = SummaryOptions {
            vram_budget_mb: Some(750),
        };
        assert_eq!(
            summarize_with(&records, options).vram_over_budget_share,
            Some(2.0 / 3.0)
        );
    }

    #[test]
    fn a_run_whose_ticks_all_lack_a_gpu_value_has_no_gpu_figures_and_no_nan() {
        let records = vec![
            scene_start(0.0),
            aged_tick(1.0, None, None),
            aged_tick(2.0, None, None),
        ];
        let options = SummaryOptions {
            vram_budget_mb: Some(1),
        };
        let summary = summarize_with(&records, options);
        assert_eq!((summary.ticks, summary.gpu_ticks), (2, 0));
        assert_eq!(summary.process_gpu_ticks, 0);
        assert_eq!(summary.vram_in_use_mb_median, None);
        assert_eq!(summary.gpu_util_pct_median, None);
        assert_eq!(summary.vram_over_budget_share, None);
        assert_eq!(summary.process_vram_mb_median, None);
        assert_eq!(summary.process_vram_mb_peak, None);
        let json = serde_json::to_string(&summary).unwrap();
        assert!(!json.contains("NaN"), "{json}");
        assert_eq!(serde_json::from_str::<RunSummary>(&json).unwrap(), summary);
    }

    #[test]
    fn an_old_file_without_ages_is_summarised_as_before() {
        // Ticks that carry a GPU value and no age (format 1) count like any
        // other tick that has a value.
        let plain = |t_s: f64, vram: Option<u32>| match tick(t_s, Some(100), vram) {
            Record::Tick(tick) => Record::Tick(Tick {
                gpu_age_ms: None,
                process_gpu_age_ms: None,
                ..tick
            }),
            other => other,
        };
        let records = vec![
            scene_start(0.0),
            plain(1.0, Some(700)),
            plain(2.0, None),
            plain(3.0, Some(900)),
        ];
        let summary = summarize(&records);
        assert_eq!((summary.ticks, summary.gpu_ticks), (3, 2));
        assert_eq!(summary.vram_in_use_mb_median, Some(800));
    }

    #[test]
    fn a_summary_saved_before_the_tick_counts_existed_still_loads() {
        let json = r#"{"label":"a","layer":"none","complete":true,
            "frame_ms_median_by_band":{},"private_mb_peak":null,
            "vram_in_use_mb_median":800,"over_budget_share":null,
            "textures_waiting_median":null}"#;
        let summary: RunSummary = serde_json::from_str(json).unwrap();
        assert_eq!(
            (summary.ticks, summary.gpu_ticks, summary.process_gpu_ticks),
            (0, 0, 0)
        );
        assert_eq!(summary.vram_in_use_mb_median, Some(800));
    }
}
