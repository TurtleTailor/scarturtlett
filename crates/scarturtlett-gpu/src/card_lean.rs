//! Copies in the card's memory made without a CPU side (`VICTORY_CARD_LEAN=1`;
//! off unless set).
//!
//! A copy of a title buffer in the card's memory has two sides: the card's
//! (which shaders see) and the CPU's, in the PC's memory, as big as the copy.
//! The CPU's side takes title memory at each refresh, and what changed in it
//! goes up to the card's before the next submission. It is also the reference
//! of everything that finds what shaders wrote: the compare after a
//! submission, the copy-back, the relay's merges. For a copy no shader writes
//! it is a stop on the way (title memory, CPU side, send ring, card) that
//! nothing is compared with: on the Mandy save of the sibling fork 1.3 GB
//! were CPU sides and 0.6 GB of those of copies no shader writes.
//!
//! A lean copy has none. Its bytes are title memory's: a refresh only notes
//! the range ([`crate::shadow::Shadow::copy`]) and the send ring reads title
//! memory, safely (a page that is not there reads as zeros), when the
//! submission is taken (`host::send::take`), which is when it read the CPU's
//! side before.
//!
//! # The rule: when a CPU side is needed
//!
//! A lean copy is given its CPU side, once, for good, filled from title
//! memory, by the first of these ([`Reason`]):
//!
//! - shaders are declared to write it (`Shadow::gpu_writes`);
//! - shaders store in it what is not declared (`Shadow::keep_stores`);
//! - a submission is to compare it with what its shaders wrote, or to look
//!   at it (`Shadow::card_make_before`: the card's hashes of its pieces are
//!   made, and the CPU's side is what the card's side held when the shaders
//!   started);
//! - the send ring has no memory, and the ranges go up from a CPU side (a
//!   copy command from it, as without the ring).
//!
//! What finds or lands shader writes (the compare, the fetch and merge, the
//! relay's landings, the title's bytes put in under flights' writes) only
//! runs for copies that have the hashes (`Card::before`), made by the third,
//! or for ranges declared by the first, and a lean copy takes none of them
//! (each returns at once for a copy without a CPU side). Shaders write a
//! copy only in ranges declared before the submission, and the declaring and
//! the making of the hashes come before the submission's lists on the queue,
//! so no shader writes a lean copy while it has no CPU side, and what they
//! wrote is never missed because the title has no way to read it earlier: the
//! title reads title memory, which only the copy-back writes. Stores that are
//! not declared are not found in a copy with a CPU side either.
//!
//! This is the sibling fork's rule. Two things differ: the fill is made
//! before the CPU's side is shown (`Shadow::unlean`), under a lock that lean
//! refreshes take too, so a send never reads a half-filled side and a range a
//! refresh noted while the side was being filled is not sent from a side that
//! was read before it; and a copy whose side cannot be made stays lean and
//! its writes are not looked for (counted), where the fork went on with
//! title memory as the CPU's side.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::procmem::Ledger;

/// Whether the switch's value asks for lean copies: `1`, and nothing else.
pub(crate) fn asked(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// Whether what lean copies rest on holds: the send ring takes the bytes out
/// of title memory (`own`), no refresh compares title memory with the CPU's
/// side (`changed`: `VICTORY_SEND_CHANGED`), and no diagnostic reads CPU sides
/// (`upcheck`, `timing`: the copy timings of a diagnostics build).
pub(crate) fn allowed(own: bool, changed: bool, upcheck: bool, timing: bool) -> bool {
    own && !changed && !upcheck && !timing
}

/// Whether copies in the card's memory are made lean (`VICTORY_CARD_LEAN=1`
/// and what it rests on, [`allowed`]); decided once, said in the log.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if !asked(std::env::var_os("VICTORY_CARD_LEAN").as_deref()) {
            return false;
        }
        #[cfg(feature = "diagnostics")]
        let timing = crate::copystat::mode() != 0;
        #[cfg(not(feature = "diagnostics"))]
        let timing = false;
        let (own, changed, upcheck) = (crate::host::send_own(), crate::shadow::send_changed(), crate::host::upcheck::on());
        let on = allowed(own, changed, upcheck, timing);
        tracing::info!(
            on,
            own,
            changed,
            upcheck,
            timing,
            "copies in the card's memory without CPU sides until shaders write them (VICTORY_CARD_LEAN=1; it rests on the send ring, \
             VICTORY_SEND_OWN, and on no reader of CPU sides)"
        );
        on
    })
}

/// Ranges of a lean copy at most this far apart are read out of title memory
/// as one stretch (a kernel copy costs about as much as copying 16 KiB: the
/// fork's bench, mandy-lean, at 4 KiB: 3.8 ms more a frame).
pub(crate) const GAP: usize = 16 << 10;

/// Stretches are read in jobs of at most this, for the threads.
pub(crate) const PIECE: usize = 1 << 20;

/// A thread takes jobs until they hold this many bytes, or this many of
/// them: one job at a time had the threads take a shared lock for every few
/// KiB (the fork's profile of 2026-11-30: a fifth of the submitting thread's
/// time in that pool).
pub(crate) const BATCH_BYTES: usize = 512 << 10;
pub(crate) const BATCH_MOST: usize = 64;

/// A read of title memory: where to, where from, how many bytes.
pub(crate) type Job = (usize, usize, usize);

/// How the ranges of a lean copy are read out of title memory: each stretch
/// (ranges at most a gap apart, with what lies between them) goes to a buffer
/// of all stretches one after another, which holds nothing of what lies
/// between stretches (the fork's buffer held the copy from its first range to
/// its last, uninitialised, up to the copy's size).
pub(crate) struct Reads {
    /// From, to (offsets of the copy), and where the first byte lies in the
    /// buffer; in order.
    stretches: Vec<(usize, usize, usize)>,
    total: usize,
}

impl Reads {
    /// The stretches of `ranges` (in any order; empty ones are left out) that
    /// lie at most `gap` apart.
    pub(crate) fn new(ranges: &[(usize, usize)], gap: usize) -> Reads {
        // (Ranges that go up come in order and joined, tens of thousands of
        // them: not copied unless they are not.)
        let own;
        let sorted: &[(usize, usize)] = if ranges.is_sorted() {
            ranges
        } else {
            own = {
                let mut own = ranges.to_vec();
                own.sort_unstable();
                own
            };
            &own
        };
        let mut stretches: Vec<(usize, usize, usize)> = Vec::new();
        let mut total = 0;
        for &(a, b) in sorted.iter().filter(|r| r.0 < r.1) {
            match stretches.last_mut() {
                Some(last) if a <= last.1.saturating_add(gap) => {
                    if b > last.1 {
                        total += b - last.1;
                        last.1 = b;
                    }
                }
                _ => {
                    stretches.push((a, b, total));
                    total += b - a;
                }
            }
        }
        Reads { stretches, total }
    }

    /// The bytes the buffer holds.
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// How many stretches there are.
    #[cfg(test)]
    pub(crate) fn stretches(&self) -> usize {
        self.stretches.len()
    }

    /// Where offset `offset` of the copy lies in the buffer, if a stretch
    /// holds it. `hint` is where the last one was found: ranges asked in order
    /// find theirs at once.
    pub(crate) fn place(&self, offset: usize, hint: &mut usize) -> Option<usize> {
        let holds = |s: &(usize, usize, usize)| s.0 <= offset && offset < s.1;
        for i in [*hint, *hint + 1] {
            if let Some(s) = self.stretches.get(i).filter(|s| holds(s)) {
                *hint = i;
                return Some(s.2 + offset - s.0);
            }
        }
        let i = self.stretches.partition_point(|s| s.1 <= offset);
        let s = self.stretches.get(i).filter(|s| holds(s))?;
        *hint = i;
        Some(s.2 + offset - s.0)
    }

    /// The reads that fill the buffer, which begins at address `buffer`, from
    /// title memory, where the copy's first byte is at `title`: each stretch
    /// in jobs of at most `piece` bytes, added to `into`.
    pub(crate) fn jobs(&self, into: &mut Vec<Job>, buffer: usize, title: usize, piece: usize) {
        let piece = piece.max(1);
        for &(from, to, at) in &self.stretches {
            let mut x = from;
            while x < to {
                let n = (to - x).min(piece);
                into.push((buffer + at + (x - from), title + x, n));
                x += n;
            }
        }
    }
}

/// `jobs` cut into batches (first job, one past the last) that one thread
/// takes each: a batch closes when it holds `bytes` or more, or `most` jobs.
pub(crate) fn batches(jobs: &[Job], bytes: usize, most: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut first, mut held) = (0, 0);
    for (i, job) in jobs.iter().enumerate() {
        held += job.2;
        if held >= bytes || i + 1 - first >= most.max(1) {
            out.push((first, i + 1));
            (first, held) = (i + 1, 0);
        }
    }
    if first < jobs.len() {
        out.push((first, jobs.len()));
    }
    out
}

/// Why a lean copy was given its CPU side (the rule is in the module's
/// text); the number is its place in the counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Shaders were declared to write it.
    Declared,
    /// Shaders store in it what is not declared.
    Stores,
    /// A submission compares it with what its shaders wrote, or looks at it.
    Compare,
    /// The send ring had no memory: the ranges go up from a CPU side.
    Ring,
}

impl Reason {
    pub(crate) const ALL: [Reason; 4] = [Reason::Declared, Reason::Stores, Reason::Compare, Reason::Ring];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Reason::Declared => "shaders declared to write them",
            Reason::Stores => "stores kept",
            Reason::Compare => "compared or looked at",
            Reason::Ring => "send ring without memory",
        }
    }
}

/// What lean copies did, taken at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    /// Lean copies alive: count, and the bytes of CPU sides not made.
    pub(crate) lean: [u64; 2],
    /// CPU sides of copies in the card's memory alive: count and bytes.
    pub(crate) sides: [u64; 2],
    /// Lean copies made since the start.
    pub(crate) made: u64,
    /// Of them given a CPU side later, by [`Reason`].
    pub(crate) later: [u64; 4],
    /// CPU sides asked for and not made (no memory).
    pub(crate) refused: u64,
    /// Since the start, title reads for lean copies: bytes, jobs (kernel
    /// copies), batches (a thread's turn), microseconds (of the reading phase
    /// of each take, as the submitting thread waited for it).
    pub(crate) reads: [u64; 4],
    /// Takes that read title memory for lean copies.
    pub(crate) takes: u64,
    /// Bytes of refreshes of lean copies that were only noted: the copies a
    /// CPU side would have made.
    pub(crate) noted: u64,
}

/// The counters of lean copies; [`STATS`] is the process's.
pub(crate) struct Stats {
    /// Slot 0: lean copies alive; slot 1: CPU sides of copies in the card's
    /// memory alive.
    alive: Ledger<2>,
    made: AtomicU64,
    later: [AtomicU64; 4],
    refused: AtomicU64,
    reads: [AtomicU64; 4],
    takes: AtomicU64,
    noted: AtomicU64,
}

pub(crate) static STATS: Stats = Stats::new();

impl Stats {
    pub(crate) const fn new() -> Stats {
        Stats {
            alive: Ledger::new(),
            made: AtomicU64::new(0),
            later: [const { AtomicU64::new(0) }; 4],
            refused: AtomicU64::new(0),
            reads: [const { AtomicU64::new(0) }; 4],
            takes: AtomicU64::new(0),
            noted: AtomicU64::new(0),
        }
    }

    /// A copy was made lean (`bytes`: the CPU side not made).
    pub(crate) fn lean_made(&self, bytes: u64) {
        self.alive.made(0, bytes);
        self.made.fetch_add(1, Relaxed);
    }

    /// A lean copy was let go.
    pub(crate) fn lean_dropped(&self, bytes: u64) {
        self.alive.gone(0, bytes);
    }

    /// A copy in the card's memory was made with a CPU side of `bytes`.
    pub(crate) fn side_made(&self, bytes: u64) {
        self.alive.made(1, bytes);
    }

    /// A copy with a CPU side was let go.
    pub(crate) fn side_dropped(&self, bytes: u64) {
        self.alive.gone(1, bytes);
    }

    /// A lean copy got its CPU side.
    pub(crate) fn sided_later(&self, bytes: u64, why: Reason) {
        self.alive.gone(0, bytes);
        self.alive.made(1, bytes);
        self.later[why as usize].fetch_add(1, Relaxed);
    }

    /// A CPU side was asked for and could not be made.
    pub(crate) fn side_refused(&self) {
        self.refused.fetch_add(1, Relaxed);
    }

    /// A take read `bytes` of title memory for lean copies, in `jobs` kernel
    /// copies of `batches` turns, and took `micros`.
    pub(crate) fn read(&self, bytes: u64, jobs: u64, batches: u64, micros: u64) {
        for (stat, n) in self.reads.iter().zip([bytes, jobs, batches, micros]) {
            stat.fetch_add(n, Relaxed);
        }
        self.takes.fetch_add(1, Relaxed);
    }

    /// A refresh of a lean copy noted `bytes` and copied nothing.
    pub(crate) fn noted(&self, bytes: u64) {
        self.noted.fetch_add(bytes, Relaxed);
    }

    pub(crate) fn census(&self) -> Census {
        let [lean, sides] = self.alive.alive();
        Census {
            lean,
            sides,
            made: self.made.load(Relaxed),
            later: self.later.each_ref().map(|n| n.load(Relaxed)),
            refused: self.refused.load(Relaxed),
            reads: self.reads.each_ref().map(|n| n.load(Relaxed)),
            takes: self.takes.load(Relaxed),
            noted: self.noted.load(Relaxed),
        }
    }
}

/// What the process's lean copies did.
pub(crate) fn census() -> Census {
    STATS.census()
}

/// With the frame line, in step with the others (`crate::shadow::exact_line`):
/// every five seconds while the switch is on.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    static LAST: std::sync::Mutex<Option<(u64, f64, Census)>> = std::sync::Mutex::new(None);
    let now = crate::host::now_ms();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let (since, seen, before) = last.get_or_insert((now, 0.0, Census::default()));
    *seen += frames;
    if now < *since + 5000 {
        return;
    }
    let c = census();
    if c.made == 0 && c.sides[0] == 0 {
        return;
    }
    tracing::info!("{}", line_text(&c, before, *seen, (now - *since) as f64 / 1000.0));
    *last = Some((now, 0.0, c));
}

/// The text of [`line`]: `c` is what lean copies did by now, `before` by the
/// last line; `frames` and `secs` how many frames and seconds there were in
/// between.
pub(crate) fn line_text(c: &Census, before: &Census, frames: f64, secs: f64) -> String {
    let frames = frames.max(1.0);
    let since = |now: u64, then: u64| now.saturating_sub(then) as f64;
    let mb = |bytes: u64| bytes >> 20;
    let later: u64 = c.later.iter().sum();
    let why: Vec<String> = Reason::ALL.iter().map(|&r| format!("{} {}", r.name(), c.later[r as usize])).collect();
    format!(
        "copies in the card's memory without CPU sides (VICTORY_CARD_LEAN=1), per frame over the last {secs:.0} s: {:.2} MB of \
         title memory read for lean copies' sends in {:.0} kernel copies and {:.1} batches, {:.2} ms ({:.1} submissions); {:.2} MB \
         of refreshes noted where a CPU side would have copied them | now: {} lean copies alive without a CPU side ({} MB not \
         made), {} copies with one ({} MB) | since the start: {} lean copies made, {later} given a CPU side later ({}), {} CPU \
         sides that could not be made",
        since(c.reads[0], before.reads[0]) / (1 << 20) as f64 / frames,
        since(c.reads[1], before.reads[1]) / frames,
        since(c.reads[2], before.reads[2]) / frames,
        since(c.reads[3], before.reads[3]) / 1000.0 / frames,
        since(c.takes, before.takes) / frames,
        since(c.noted, before.noted) / (1 << 20) as f64 / frames,
        c.lean[0],
        mb(c.lean[1]),
        c.sides[0],
        mb(c.sides[1]),
        c.made,
        why.join(", "),
        c.refused,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_next(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    #[test]
    fn only_a_one_switches_lean_copies_on() {
        use std::ffi::OsStr;
        assert!(!asked(None));
        for off in ["", "0", "2", "true", "on", " 1", "1 "] {
            assert!(!asked(Some(OsStr::new(off))), "{off:?}");
        }
        assert!(asked(Some(OsStr::new("1"))));
    }

    /// They rest on the send ring (it reads title memory when the submission
    /// is taken), and on no refresh or diagnostic reading a CPU side.
    #[test]
    fn lean_copies_need_the_send_ring_and_no_reader_of_cpu_sides() {
        assert!(allowed(true, false, false, false));
        assert!(!allowed(false, false, false, false), "no send ring");
        assert!(!allowed(true, true, false, false), "VICTORY_SEND_CHANGED compares with the CPU side");
        assert!(!allowed(true, false, true, false), "the up-copy check reads CPU sides");
        assert!(!allowed(true, false, false, true), "the copy timings read CPU sides");
    }

    #[test]
    fn ranges_at_most_the_gap_apart_are_one_stretch() {
        let gap = 100;
        let ranges = [(0, 50), (150, 200), (301, 400), (900, 901)];
        let reads = Reads::new(&ranges, gap);
        // 50..150 is a gap of 100 (joined), 200..301 is 101 (not), 400..900 is not.
        assert_eq!(reads.stretches(), 3);
        assert_eq!(reads.total(), 200 + 99 + 1);
        let none = Reads::new(&[], gap);
        assert_eq!((none.stretches(), none.total()), (0, 0));
        let overlapping = Reads::new(&[(10, 60), (50, 80), (80, 90)], 0);
        assert_eq!((overlapping.stretches(), overlapping.total()), (1, 80));
    }

    #[test]
    fn ranges_given_out_of_order_are_read_as_in_order() {
        let sorted = Reads::new(&[(0, 10), (5000, 5010), (90000, 90100)], 16);
        let shuffled = Reads::new(&[(90000, 90100), (0, 10), (5000, 5010)], 16);
        assert_eq!(sorted.total(), shuffled.total());
        for offset in [0, 9, 5000, 5009, 90000, 90099] {
            assert_eq!(sorted.place(offset, &mut 0), shuffled.place(offset, &mut 0), "{offset}");
        }
    }

    #[test]
    fn stretches_lie_one_after_another_and_an_offset_between_them_has_no_place() {
        let reads = Reads::new(&[(1000, 1100), (5000, 5050), (9000, 9001)], 10);
        assert_eq!(reads.total(), 151);
        let mut hint = 0;
        assert_eq!(reads.place(1000, &mut hint), Some(0));
        assert_eq!(reads.place(1099, &mut hint), Some(99));
        assert_eq!(reads.place(5000, &mut hint), Some(100));
        assert_eq!(reads.place(5049, &mut hint), Some(149));
        assert_eq!(reads.place(9000, &mut hint), Some(150));
        // The hint is only a start: an offset behind it, or far ahead, is found too.
        assert_eq!(reads.place(1000, &mut hint), Some(0));
        assert_eq!(reads.place(9000, &mut 0), Some(150));
        for outside in [0, 999, 1100, 4999, 5050, 8999, 9001, 1 << 40] {
            assert_eq!(reads.place(outside, &mut 0), None, "{outside}");
        }
    }

    /// Whatever the ranges, every byte of every range has a place, no two
    /// bytes share one, and the jobs read exactly the bytes of the stretches,
    /// each from where it lies in title memory to where `place` says.
    #[test]
    fn every_byte_of_every_range_is_read_once_to_its_own_place() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..200 {
            let gap = [0, 1, 7, 64, 4096][round % 5];
            let mut ranges = Vec::new();
            let mut at = seed_next(&mut seed) % 50;
            for _ in 0..(1 + seed_next(&mut seed) % 40) {
                let len = 1 + seed_next(&mut seed) % 300;
                ranges.push((at, at + len));
                at += len + seed_next(&mut seed) % 400;
            }
            let reads = Reads::new(&ranges, gap);
            // Title memory: byte `k` holds `k * 7 + 3`.
            let title: Vec<u8> = (0..at + 400).map(|k| (k * 7 + 3) as u8).collect();
            let mut buffer = vec![0xAAu8; reads.total() + 16];
            let piece = [1, 5, 64, 1000][seed_next(&mut seed) % 4];
            let mut jobs = Vec::new();
            reads.jobs(&mut jobs, buffer.as_mut_ptr() as usize + 8, title.as_ptr() as usize, piece);
            assert!(jobs.iter().all(|j| j.2 > 0 && j.2 <= piece), "round {round}");
            let mut read = 0;
            for &(to, from, n) in &jobs {
                assert!(to >= buffer.as_ptr() as usize + 8 && to + n <= buffer.as_ptr() as usize + 8 + reads.total());
                assert!(from >= title.as_ptr() as usize && from + n <= title.as_ptr() as usize + title.len());
                // SAFETY: the jobs lie inside `buffer` and `title`, which the asserts above checked.
                unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, n) };
                read += n;
            }
            assert_eq!(read, reads.total(), "round {round}: the jobs read the stretches and nothing else");
            let mut hint = 0;
            let mut seen = std::collections::HashSet::new();
            for &(a, b) in &ranges {
                for offset in a..b {
                    let place = reads.place(offset, &mut hint).unwrap_or_else(|| panic!("round {round}: {offset}"));
                    assert!(seen.insert(place), "round {round}: two bytes in one place");
                    assert_eq!(buffer[8 + place], title[offset], "round {round}: offset {offset}");
                }
            }
            // Nothing outside the buffer's room was written.
            assert!(buffer[..8].iter().all(|&b| b == 0xAA) && buffer[8 + reads.total()..].iter().all(|&b| b == 0xAA));
        }
    }

    #[test]
    fn a_long_stretch_is_cut_into_pieces_for_the_threads() {
        let reads = Reads::new(&[(0, 5 << 20), (6 << 20, (6 << 20) + 10)], 0);
        let mut jobs = Vec::new();
        reads.jobs(&mut jobs, 1 << 30, 1 << 40, PIECE);
        let sizes: Vec<usize> = jobs.iter().map(|j| j.2).collect();
        assert_eq!(sizes, [PIECE, PIECE, PIECE, PIECE, PIECE, 10]);
        assert_eq!(jobs[1], ((1 << 30) + PIECE, (1 << 40) + PIECE, PIECE));
        assert_eq!(jobs[5], ((1 << 30) + (5 << 20), (1 << 40) + (6 << 20), 10));
    }

    #[test]
    fn jobs_are_batched_up_to_the_bytes_or_the_count() {
        let job = |n: usize| (0, 0, n);
        assert!(batches(&[], 100, 3).is_empty());
        // By bytes: a batch closes when it holds `bytes` or more.
        let jobs: Vec<Job> = [40, 40, 40, 40, 40, 40, 40].map(job).to_vec();
        assert_eq!(batches(&jobs, 100, 64), [(0, 3), (3, 6), (6, 7)]);
        // By count.
        let jobs: Vec<Job> = (0..10).map(|_| job(1)).collect();
        assert_eq!(batches(&jobs, 1000, 4), [(0, 4), (4, 8), (8, 10)]);
        // A job over the bytes is a batch alone.
        let jobs: Vec<Job> = [10, 1 << 20, 10].map(job).to_vec();
        assert_eq!(batches(&jobs, 100, 64), [(0, 2), (2, 3)]);
        // The defaults: 64 stretches of 1 KiB are one batch, the 65th starts the next.
        let jobs: Vec<Job> = (0..65).map(|_| job(1024)).collect();
        assert_eq!(batches(&jobs, BATCH_BYTES, BATCH_MOST), [(0, 64), (64, 65)]);
    }

    #[test]
    fn batches_hold_every_job_once_in_order() {
        let mut seed = 77u64;
        for _ in 0..100 {
            let jobs: Vec<Job> = (0..seed_next(&mut seed) % 300).map(|_| (0, 0, 1 + seed_next(&mut seed) % 5000)).collect();
            let batches = batches(&jobs, 8192, 16);
            let mut next = 0;
            for &(a, b) in &batches {
                assert_eq!(a, next);
                assert!(b > a && b - a <= 16);
                next = b;
            }
            assert_eq!(next, jobs.len());
        }
    }

    #[test]
    fn the_reasons_are_told_apart() {
        let names: Vec<&str> = Reason::ALL.iter().map(|r| r.name()).collect();
        assert_eq!(names.len(), 4);
        for (i, r) in Reason::ALL.iter().enumerate() {
            assert_eq!(*r as usize, i, "the counters are indexed by reason");
            assert!(!r.name().is_empty());
            assert_eq!(names.iter().filter(|n| **n == r.name()).count(), 1, "{}", r.name());
        }
    }

    #[test]
    fn the_counters_follow_a_lean_copy_from_its_making_to_its_side() {
        let s = Stats::new();
        s.lean_made(1 << 20);
        s.lean_made(3 << 20);
        s.side_made(2 << 20);
        let c = s.census();
        assert_eq!((c.lean, c.sides, c.made), ([2, 4 << 20], [1, 2 << 20], 2));
        // One is given its side later, because shaders were declared to write it.
        s.sided_later(3 << 20, Reason::Declared);
        let c = s.census();
        assert_eq!((c.lean, c.sides), ([1, 1 << 20], [2, 5 << 20]));
        assert_eq!(c.later, [1, 0, 0, 0]);
        s.sided_later(1 << 20, Reason::Compare);
        let c = s.census();
        assert_eq!((c.lean, c.sides, c.later), ([0, 0], [3, 6 << 20], [1, 0, 1, 0]));
        // Copies let go: each with what it held.
        s.side_dropped(2 << 20);
        s.lean_made(1 << 16);
        s.lean_dropped(1 << 16);
        let c = s.census();
        assert_eq!((c.lean, c.sides, c.made), ([0, 0], [2, 4 << 20], 3));
        // A count never goes below zero.
        s.lean_dropped(1 << 30);
        assert_eq!(s.census().lean, [0, 0]);
        s.side_refused();
        assert_eq!(s.census().refused, 1);
    }

    #[test]
    fn the_reads_add_up_and_count_the_takes() {
        let s = Stats::new();
        s.read(5 << 20, 7, 2, 1500);
        s.read(1 << 20, 1, 1, 500);
        let c = s.census();
        assert_eq!((c.reads, c.takes), ([6 << 20, 8, 3, 2000], 2));
    }

    fn census() -> Census {
        Census {
            lean: [93, 700 << 20],
            sides: [4, 90 << 20],
            made: 97,
            later: [3, 0, 1, 0],
            refused: 0,
            reads: [800 << 20, 24_000, 5_000, 4_000_000],
            takes: 700,
            noted: 1000 << 20,
        }
    }

    #[test]
    fn the_line_says_what_lean_copies_save_and_what_their_reads_cost_per_frame() {
        let before = Census { reads: [300 << 20, 9_000, 1_900, 1_500_000], takes: 300, noted: 400 << 20, ..census() };
        let line = line_text(&census(), &before, 100.0, 5.0);
        // 500 MB, 15,000 copies, 3,100 batches and 2.5 s over 100 frames, 600 MB noted.
        assert_eq!(
            line,
            "copies in the card's memory without CPU sides (VICTORY_CARD_LEAN=1), per frame over the last 5 s: 5.00 MB of \
             title memory read for lean copies' sends in 150 kernel copies and 31.0 batches, 25.00 ms (4.0 submissions); \
             6.00 MB of refreshes noted where a CPU side would have copied them | now: 93 lean copies alive without a CPU side \
             (700 MB not made), 4 copies with one (90 MB) | since the start: 97 lean copies made, 4 given a CPU side later \
             (shaders declared to write them 3, stores kept 0, compared or looked at 1, send ring without memory 0), 0 CPU \
             sides that could not be made"
        );
    }

    #[test]
    fn what_refreshes_noted_is_counted() {
        let s = Stats::new();
        s.noted(4000);
        s.noted(10);
        assert_eq!(s.census().noted, 4010);
    }

    #[test]
    fn the_line_does_not_divide_by_no_frames() {
        let line = line_text(&census(), &Census::default(), 0.0, 0.0);
        assert!(line.contains("MB of title memory read"), "{line}");
        assert!(!line.contains("NaN") && !line.contains("inf"), "{line}");
    }
}
