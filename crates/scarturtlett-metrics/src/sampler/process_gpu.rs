//! The GPU memory of one process, from the Windows performance counters.
//!
//! Task Manager shows the same figures: the counter set `GPU Process Memory`
//! has one instance per process and adapter, named
//! `pid_<pid>_luid_<luid>_phys_<n>`, with the counters `Dedicated Usage` (video
//! memory held by the process) and `Shared Usage` (system memory it has given
//! to the GPU), both in bytes.
//!
//! The instances of a process exist only while it holds a GPU context, and
//! the list of instances that a wildcard path stands for is fixed when the
//! counter is added, so every sample opens a query of its own. A process that
//! holds none yet has no instance and the sample is `None`, which is not the
//! same as zero.

use std::ptr::null_mut;

use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::PCWSTR;

use crate::sample::ProcessGpuSample;

const MIB: u64 = 1024 * 1024;

/// A PDH query that is closed when dropped.
struct Query(PDH_HQUERY);

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful PdhOpenQueryW, this guard
        // is its only owner, and it is closed exactly once, here. Closing a
        // query also releases the counters added to it.
        let _ = unsafe { PdhCloseQuery(self.0) };
    }
}

/// Reads the GPU memory of process `pid`: the dedicated and the shared usage on
/// the adapter where it holds the most dedicated memory. `None` if the process
/// holds no GPU memory (it has no counter instance), does not exist, or the
/// counters cannot be read.
pub fn sample_process_gpu(pid: u32) -> Option<ProcessGpuSample> {
    let mut handle = PDH_HQUERY(null_mut());
    // SAFETY: a null data source is the live system, and `handle` is a live,
    // writable location for the query handle.
    if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &raw mut handle) } != 0 {
        return None;
    }
    let query = Query(handle);
    let dedicated = add_counter(&query, pid, "Dedicated Usage")?;
    let shared = add_counter(&query, pid, "Shared Usage");
    // SAFETY: `query` is a valid open query.
    if unsafe { PdhCollectQueryData(query.0) } != 0 {
        return None;
    }
    let dedicated = read_instances(dedicated)?;
    let shared = shared.and_then(read_instances).unwrap_or_default();
    pick_adapter(&dedicated, &shared)
}

/// Adds `\GPU Process Memory(pid_<pid>_*)\<counter>` (the English name, whatever
/// the language of Windows) to `query`.
fn add_counter(query: &Query, pid: u32, counter: &str) -> Option<PDH_HCOUNTER> {
    let path = format!("\\GPU Process Memory(pid_{pid}_*)\\{counter}");
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut handle = PDH_HCOUNTER(null_mut());
    // SAFETY: `query` is a valid open query, `wide` is a nul-terminated UTF-16
    // string that lives through the call, and `handle` is a live, writable
    // location for the counter handle.
    let status =
        unsafe { PdhAddEnglishCounterW(query.0, PCWSTR(wide.as_ptr()), 0, &raw mut handle) };
    (status == 0).then_some(handle)
}

/// The value of every instance of a counter that was added with a wildcard, as
/// `(instance name, value)`. `None` if it cannot be read.
fn read_instances(counter: PDH_HCOUNTER) -> Option<Vec<(String, u64)>> {
    let (mut bytes, mut count) = (0_u32, 0_u32);
    // SAFETY: asks for the size of the buffer only: a null buffer with a size
    // of zero, and live locations for the two numbers that are written.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &raw mut bytes, &raw mut count, None)
    };
    if status != PDH_MORE_DATA {
        return None;
    }
    // The items hold 64-bit values and pointers, so the buffer is a Vec<u64>:
    // that gives it the alignment of the item type. The names that the items
    // point to are in the same buffer, after the items.
    let mut buffer = vec![0_u64; (bytes as usize).div_ceil(size_of::<u64>())];
    let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    // SAFETY: `items` points to a writable buffer of at least `bytes` bytes,
    // which is what the first call asked for, and `bytes` and `count` are live
    // locations.
    let status = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &raw mut bytes,
            &raw mut count,
            Some(items),
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: the call wrote `count` items at the start of the buffer, which
    // stays alive and unmoved while the slice is used.
    let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA
            && item.FmtValue.CStatus != PDH_CSTATUS_NEW_DATA
        {
            continue;
        }
        // SAFETY: the name is a nul-terminated string inside `buffer`, which
        // the call filled in and which is still alive; a null name is skipped.
        let name = unsafe { item.szName.to_string() }.ok()?;
        // SAFETY: the value was asked for as a large integer.
        let value = unsafe { item.FmtValue.Anonymous.largeValue };
        values.push((name, u64::try_from(value).unwrap_or(0)));
    }
    Some(values)
}

/// The part of an instance name that says which adapter it is for:
/// `pid_4242_luid_0x00000000_0x0000abcd_phys_0` is `0x00000000_0x0000abcd_phys_0`.
fn adapter_of(instance: &str) -> &str {
    instance
        .split_once("_luid_")
        .map_or(instance, |(_, adapter)| adapter)
}

/// The sample for the adapter where the process holds the most dedicated
/// memory: its dedicated usage and the shared usage on the same adapter, in MiB.
/// `None` without an instance.
fn pick_adapter(dedicated: &[(String, u64)], shared: &[(String, u64)]) -> Option<ProcessGpuSample> {
    let (adapter, bytes) = dedicated
        .iter()
        .map(|(name, value)| (adapter_of(name), *value))
        .max_by_key(|&(_, value)| value)?;
    let shared_bytes: u64 = shared
        .iter()
        .filter(|(name, _)| adapter_of(name) == adapter)
        .map(|&(_, value)| value)
        .sum();
    Some(ProcessGpuSample {
        dedicated_mb: bytes / MIB,
        shared_mb: shared_bytes / MIB,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instance(pid: u32, adapter: &str, bytes: u64) -> (String, u64) {
        (format!("pid_{pid}_luid_{adapter}_phys_0"), bytes)
    }

    #[test]
    fn the_adapter_is_the_part_after_the_luid_marker() {
        assert_eq!(
            adapter_of("pid_4242_luid_0x00000000_0x0000abcd_phys_0"),
            "0x00000000_0x0000abcd_phys_0"
        );
        assert_eq!(adapter_of("something else"), "something else");
    }

    #[test]
    fn the_adapter_with_the_most_dedicated_memory_wins_and_its_shared_usage_goes_with_it() {
        // The discrete card holds 4 GiB; the integrated one 100 MiB and a lot of
        // shared memory.
        let dedicated = [
            instance(7, "0x0_0xaaaa", 100 * MIB),
            instance(7, "0x0_0xbbbb", 4096 * MIB + MIB / 2),
        ];
        let shared = [
            instance(7, "0x0_0xaaaa", 9000 * MIB),
            instance(7, "0x0_0xbbbb", 300 * MIB),
        ];
        assert_eq!(
            pick_adapter(&dedicated, &shared),
            Some(ProcessGpuSample {
                dedicated_mb: 4096,
                shared_mb: 300
            })
        );
    }

    #[test]
    fn a_missing_shared_counter_is_zero_and_no_instance_is_none() {
        let dedicated = [instance(7, "0x0_0xbbbb", 64 * MIB)];
        assert_eq!(
            pick_adapter(&dedicated, &[]),
            Some(ProcessGpuSample {
                dedicated_mb: 64,
                shared_mb: 0
            })
        );
        assert_eq!(pick_adapter(&[], &[]), None);
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_gpu_memory() {
        assert_eq!(sample_process_gpu(u32::MAX), None);
    }

    #[test]
    fn a_process_with_no_gpu_context_has_no_instance() {
        // The test program uses no GPU, so it has no instance to read; this is
        // `None`, not a zero.
        assert_eq!(sample_process_gpu(std::process::id()), None);
    }
}
