//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::card_lean::Reads;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at % 4 == 0 && len % 4 == 0
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "scarturtlett: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 256 << 20 } else { 768 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = size.max(8 << 20).next_power_of_two();
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    // The ranges of the lean copies (decided once: a copy may be given its
    // CPU side while this goes on).
    let lean: Vec<Option<Reads>> = dirty
        .iter()
        .map(|(shadow, ranges)| (!ranges.is_empty() && shadow.is_lean()).then(|| Reads::new(ranges, crate::card_lean::GAP)))
        .collect();
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    // Lean copies (`crate::card_lean`) have no CPU side: their ranges are read
    // out of title memory first, safely (a page that is not there reads as
    // zeros), a stretch at a time, into one buffer that holds the stretches of
    // one copy after those of another and is kept until the moves are done.
    let held_bytes: usize = lean.iter().flatten().map(Reads::total).sum();
    let mut held: Vec<u8> = Vec::with_capacity(held_bytes);
    // SAFETY: every byte of it is written by the reads below, one job each
    // (`Reads::jobs` names the bytes of every stretch, and nothing else), before
    // anything is read from it; the kernel's copy writes zeros where it cannot
    // read.
    #[allow(clippy::uninit_vec)]
    unsafe {
        held.set_len(held_bytes)
    };
    let held_at = held.as_mut_ptr() as usize;
    let mut jobs: Vec<crate::card_lean::Job> = Vec::new();
    let mut sources: Vec<Source> = Vec::with_capacity(dirty.len());
    let mut used = 0;
    for ((shadow, _), reads) in dirty.iter().zip(&lean) {
        match reads {
            Some(reads) => {
                // (From the copy's title address, not its data pointer: the copy
                // may be given its CPU side meanwhile, and title memory is
                // what the ranges hold either way.)
                reads.jobs(&mut jobs, held_at + used, shadow.span().0 as usize, crate::card_lean::PIECE);
                sources.push(Source::Lean(held_at + used, reads));
                used += reads.total();
            }
            None => sources.push(Source::Side(shadow.card_data() as usize)),
        }
    }
    if !jobs.is_empty() {
        let reading = std::time::Instant::now();
        // In batches: one stretch a job had the threads take a shared lock
        // for every few KiB, and the submitting thread spun on it.
        let batches = crate::card_lean::batches(&jobs, crate::card_lean::BATCH_BYTES, crate::card_lean::BATCH_MOST);
        let read = |b: usize| {
            for &(to, from, n) in &jobs[batches[b].0..batches[b].1] {
                crate::host::copy_mapped(to as *mut u8, from as *const u8, n, false);
            }
        };
        if batches.len() > 1 {
            crate::land::each_under(batches.len(), &read);
        } else {
            read(0);
        }
        crate::card_lean::STATS.read(
            held_bytes as u64,
            jobs.len() as u64,
            batches.len() as u64,
            reading.elapsed().as_micros() as u64,
        );
    }
    let mut moves: Vec<(usize, usize, usize)> = Vec::new();
    let mut work: Vec<(Source, &[(usize, usize)], usize)> = Vec::new();
    for (((_, ranges), copy), source) in dirty.iter().zip(&copies).zip(&sources) {
        let mut hint = 0;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (source.base(a, &mut hint).wrapping_add(a), memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((*source, ranges, to));
                to += words * 8;
            }
        }
    }
    let one = |i: usize| {
        let (source, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        let mut hint = 0;
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            let base = source.base(a, &mut hint);
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) or inside the memory the lean copy's ranges were
                // read into, and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = (base.wrapping_add(offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    STATS[0].fetch_add(moves.iter().map(|m| m.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(copies.iter().map(|c| u64::from(c.pairs.1)).sum(), Ordering::Relaxed);
    crate::shadow::copy_all(moves);
    // (What the lean copies' reads were taken into goes now.)
    drop(held);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

/// Where the bytes of a copy's ranges are taken from when they are moved and
/// scattered: the copy's CPU side, or, for a lean copy, the memory its ranges
/// were read into out of title memory.
#[derive(Clone, Copy)]
enum Source<'a> {
    /// The CPU side's address.
    Side(usize),
    /// The address of the copy's part of the memory, and where its stretches lie in it.
    Lean(usize, &'a Reads),
}

impl Source<'_> {
    /// The address that, with the offset of a byte of the range that begins
    /// at offset `a`, is where the byte is. (`hint`: where the last range was
    /// found, for ranges asked in order.)
    fn base(&self, a: usize, hint: &mut usize) -> usize {
        match *self {
            Source::Side(from) => from,
            Source::Lean(held, reads) => {
                let place = reads.place(a, hint).expect("a range lies in a stretch of its copy");
                held.wrapping_add(place).wrapping_sub(a)
            }
        }
    }
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
    ) {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                crate::barstat::rb(list, &first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                crate::barstat::rb(list, &last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Moves and scatters take each byte of a range from `base(a) + offset`:
    /// the copy's own side where it is, and for a lean copy where the reads
    /// of its stretches put the byte, whatever the ranges.
    #[test]
    fn a_source_gives_each_byte_of_a_range_where_it_is() {
        let title: Vec<u8> = (0..5000).map(|k| (k % 251) as u8).collect();
        let ranges = [(10, 40), (45, 90), (2000, 2100), (4000, 4001)];
        let reads = Reads::new(&ranges, 8);
        let mut held = vec![0xAAu8; reads.total()];
        let mut jobs = Vec::new();
        reads.jobs(&mut jobs, held.as_mut_ptr() as usize, title.as_ptr() as usize, 16);
        for &(to, from, n) in &jobs {
            // SAFETY: jobs inside `held` and `title`, as `Reads` says.
            unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, n) };
        }
        let lean = Source::Lean(held.as_ptr() as usize, &reads);
        let side = Source::Side(title.as_ptr() as usize);
        let (mut hint, mut other) = (0, 0);
        for &(a, b) in &ranges {
            let (lean, side) = (lean.base(a, &mut hint), side.base(a, &mut other));
            for offset in a..b {
                // SAFETY: bytes of `held` and of `title`.
                let (got, held_there) = unsafe { (*(lean.wrapping_add(offset) as *const u8), *(side.wrapping_add(offset) as *const u8)) };
                assert_eq!(got, title[offset], "lean, offset {offset}");
                assert_eq!(held_there, title[offset], "side, offset {offset}");
            }
        }
    }
}
