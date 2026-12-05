//! Memory and GPU samples, and the parser for the `nvidia-smi` CSV line.
//!
//! All sizes are in mebibytes (1024 x 1024 bytes), the unit that Windows
//! tools label "MB". These types hold plain data; the code that fills them in
//! is in `crate::sampler` (behind the `samplers` feature).

use serde::{Deserialize, Serialize};

/// Memory of one process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    /// Private bytes: memory committed for this process alone. Memory that the
    /// process maps from a shared section (as aliased or mirrored memory is
    /// normally mapped) is not in it; it is in the working set and in the
    /// system commit.
    pub private_mb: u64,
    /// Working set: the part of the process currently resident in RAM,
    /// including resident shared sections.
    pub working_set_mb: u64,
}

/// Memory of the whole machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemSample {
    /// System commit charge in use.
    pub commit_used_mb: u64,
    /// System commit limit (RAM plus page files). It can grow while the
    /// machine runs, when a page file is extended.
    pub commit_limit_mb: u64,
    /// Physical memory available right now.
    pub avail_phys_mb: u64,
}

/// One reading of the first NVIDIA GPU, from `nvidia-smi`.
///
/// The video memory figure is **dedicated memory of the whole adapter, all
/// processes together** (the desktop included). It cannot exceed the adapter's
/// total, so a demand above that is invisible in it: what does not fit goes to
/// shared system memory, which `nvidia-smi` does not report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuSample {
    /// Dedicated video memory in use on the adapter, in MiB, all processes.
    pub vram_used_mb: u32,
    /// Total dedicated video memory, in MiB.
    pub vram_total_mb: u32,
    /// GPU utilisation, in percent: the share of time something was running,
    /// not shader occupancy.
    pub util_pct: u32,
    /// Board power draw, in watts; `None` where the driver does not report it
    /// (many laptop GPUs).
    #[serde(default)]
    pub power_w: Option<f32>,
    /// GPU temperature, in degrees Celsius; `None` where not reported.
    #[serde(default)]
    pub temp_c: Option<u32>,
}

/// The GPU memory of one process, from the Windows performance counters
/// (`GPU Process Memory`), on the adapter where the process holds the most
/// dedicated memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessGpuSample {
    /// Dedicated video memory held by the process, in MiB.
    pub dedicated_mb: u64,
    /// Shared (system) memory that the process has given to the GPU on the
    /// same adapter, in MiB.
    pub shared_mb: u64,
}

/// Parses one line of
/// `nvidia-smi --query-gpu=memory.total,memory.used,utilization.gpu,power.draw,temperature.gpu --format=csv,noheader,nounits`.
///
/// Returns `None` unless the line has exactly the five fields. The three
/// first (the two memory figures and the utilisation) must be plain numbers.
/// Power and temperature may be a field that the driver cannot report
/// (`[N/A]`, `[Not Supported]`): the sample is then kept, with that value
/// `None`, because a laptop GPU that reports no power must still give its video
/// memory. A field that is neither a number nor such a bracketed note makes
/// the whole line `None`.
pub fn parse_nvidia_smi_csv(line: &str) -> Option<GpuSample> {
    let mut fields = line.trim().split(',').map(str::trim);
    let vram_total_mb = whole_number(fields.next()?)?;
    let vram_used_mb = whole_number(fields.next()?)?;
    let util_pct = whole_number(fields.next()?)?;
    let power_w = optional(fields.next()?, watts)?;
    let temp_c = optional(fields.next()?, whole_number)?;
    if fields.next().is_some() {
        return None;
    }
    Some(GpuSample {
        vram_used_mb,
        vram_total_mb,
        util_pct,
        power_w,
        temp_c,
    })
}

/// `Some(None)` for a field the driver reports as unavailable (`[N/A]`),
/// `Some(Some(value))` for a number, `None` for anything else.
fn optional<T>(field: &str, parse: impl Fn(&str) -> Option<T>) -> Option<Option<T>> {
    if field.starts_with('[') && field.ends_with(']') {
        return Some(None);
    }
    parse(field).map(Some)
}

/// A non-negative integer made only of digits (no sign, no unit, no `[N/A]`).
fn whole_number(field: &str) -> Option<u32> {
    if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    field.parse().ok()
}

/// A non-negative decimal number; `NaN` and infinities are rejected.
fn watts(field: &str) -> Option<f32> {
    if field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    field.parse::<f32>().ok().filter(|w| w.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_csv_ok() {
        let gpu = parse_nvidia_smi_csv("6144, 732, 9, 5.31, 43").expect("valid line");
        assert_eq!(gpu.vram_total_mb, 6144);
        assert_eq!(gpu.vram_used_mb, 732);
        assert_eq!(gpu.util_pct, 9);
        assert_eq!(gpu.power_w, Some(5.31));
        assert_eq!(gpu.temp_c, Some(43));
    }

    #[test]
    fn nvidia_csv_na_power_keeps_the_memory_figures() {
        // Many laptop GPUs report no power draw; the video memory is still
        // wanted. (This departs from the first plan, whose test made the whole
        // sample `None`.)
        let gpu = parse_nvidia_smi_csv("6144, 732, 9, [N/A], 43").expect("kept");
        assert_eq!((gpu.vram_total_mb, gpu.vram_used_mb), (6144, 732));
        assert_eq!((gpu.power_w, gpu.temp_c), (None, Some(43)));
        let gpu = parse_nvidia_smi_csv("6144, 732, 9, 5.31, [N/A]").expect("kept");
        assert_eq!((gpu.power_w, gpu.temp_c), (Some(5.31), None));
        let gpu = parse_nvidia_smi_csv("6144, 732, 9, [Not Supported], [N/A]").expect("kept");
        assert_eq!((gpu.power_w, gpu.temp_c), (None, None));
    }

    #[test]
    fn nvidia_csv_short() {
        assert_eq!(parse_nvidia_smi_csv("6144, 732"), None);
    }

    // Beyond the brief: the driver's other ways of saying "no value".

    #[test]
    fn nvidia_csv_not_available_in_a_mandatory_field_is_none() {
        for line in [
            "[N/A], 732, 9, 5.31, 43",
            "6144, [N/A], 9, 5.31, 43",
            "6144, 732, [N/A], 5.31, 43",
            "[Not Supported], [Not Supported], [Not Supported], 5.31, 43",
        ] {
            assert_eq!(parse_nvidia_smi_csv(line), None, "line: {line}");
        }
    }

    #[test]
    fn nvidia_csv_with_extra_fields_is_none() {
        assert_eq!(parse_nvidia_smi_csv("6144, 732, 9, 5.31, 43, 7"), None);
    }

    #[test]
    fn nvidia_csv_garbage_is_none() {
        for line in [
            "",
            " ",
            ",,,,",
            "a, b, c, d, e",
            "6144, 732, 9, NaN, 43",
            "6144, 732, 9, inf, 43",
            "6144, 732, 9, -5.31, 43",
            "6144, -732, 9, 5.31, 43",
            "6144, 732, 9, 5.31, 4é",
            "6144, 732, 9, 5.31, [N/A",
            "99999999999, 732, 9, 5.31, 43",
            "\u{0}\u{1}",
        ] {
            assert_eq!(parse_nvidia_smi_csv(line), None, "line: {line:?}");
        }
    }

    #[test]
    fn nvidia_csv_tolerates_line_breaks_and_padding() {
        let gpu = parse_nvidia_smi_csv("  6144,732 , 9,5.31,  43\r\n").expect("valid line");
        assert_eq!(gpu.vram_used_mb, 732);
        assert_eq!(gpu.temp_c, Some(43));
    }

    #[test]
    fn nvidia_csv_accepts_a_whole_number_of_watts() {
        let gpu = parse_nvidia_smi_csv("6144, 732, 9, 15, 43").expect("valid line");
        assert_eq!(gpu.power_w, Some(15.0));
    }

    #[test]
    fn a_gpu_sample_saved_with_power_and_temperature_still_loads() {
        let json = r#"{"vram_used_mb":5799,"vram_total_mb":6144,"util_pct":98,"power_w":37.62,"temp_c":69}"#;
        let gpu: GpuSample = serde_json::from_str(json).expect("old record");
        assert_eq!((gpu.power_w, gpu.temp_c), (Some(37.62), Some(69)));
        let without = r#"{"vram_used_mb":1,"vram_total_mb":2,"util_pct":3}"#;
        let gpu: GpuSample = serde_json::from_str(without).expect("no power or temperature");
        assert_eq!((gpu.power_w, gpu.temp_c), (None, None));
    }
}
