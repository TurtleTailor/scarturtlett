//! Fewer compares of big copies in the card's memory (`VICTORY_LAZY_COMPARE_MB=<MiB>`,
//! off by default).
//!
//! Ported from the NVIDIA fork's `host/lazy.rs` (github.com/trustno1-coder/VIctory-NVIDIA at
//! f5c3d243; see PORTS.md). The rule is the fork's; the guards, the counters and the tests are
//! ours.
//!
//! # Why
//!
//! A copy whose shader writes are declared is compared on the card after every submission,
//! every declared piece (64 KiB). The skinning passes declare the title's whole 174 MB heap
//! written: 2.2 GB of the card's reads a frame in the fork's log (here: about 6,500 pieces,
//! 425 MB a frame, "copying back 0.8 MB") to find a few MB that shaders wrote.
//!
//! # The rule
//!
//! Of a copy at least that large ([`on`]), a submission compares only:
//!
//! - **hot** pieces: found written lately, for [`hot_life`] compares (64) after the last time one
//!   was found written;
//! - **forced** pieces: pieces left out of a compare since their last one, that the CPU is about
//!   to send up to the card ([`hold_back`]). A piece sent over is hashed again as a rule, which
//!   would take what shaders wrote there before into the hash and lose it; a pending piece is not
//!   hashed again, and its compare is forced into this submission's, which still sees it;
//! - the **sweep**: of the pieces left out ("pending"), the next [`sweep_len`] (128), in turn
//!   round the copy, a submission that declares the copy or sends to it. A piece written for
//!   the first time is found within a lap of the copy: `ceil(pieces / sweep)` such submissions
//!   at most (the cursor goes on at least a sweep's length a call, and a piece left out is never
//!   behind it for more than a lap).
//!
//! The other declared pieces are left out and marked pending; their hashes stay as they were, so
//! what shaders wrote there is found when the sweep or a send reaches them. These compares store
//! the hashes they make (mode 2 of the shader), so a piece the CPU sent up and nothing wrote is
//! not found again. What is found is fetched and merged as before: a merge takes only the bytes
//! that differ from the CPU's side, so a piece found that nothing wrote costs a fetch and
//! nothing else.
//!
//! # What keeps a shader's write from being missed
//!
//! The hash of a piece is of what the CPU side already holds, or of what was hashed when the
//! piece was last compared: a write is found by any compare of the piece after it. A piece left
//! out is compared (1) by the next submission that finds it hot, (2) by the submission that
//! sends over it, the **forced** path, (3) by the sweep, within its bound. The counters say how
//! long a piece did go uncompared (`longest a piece went uncompared`).
//!
//! The forced path is for the CPU's writes (bytes sent up), not for the title's reads. What the
//! title reads of a copy is title memory, which only a copy-back writes: a piece's write reaches
//! it when the piece is compared, so a piece written for the first time is read as the title has
//! it until the sweep finds it (and, with [`narrow`], flights do not wait for it meanwhile). A
//! piece found written is hot, and then every read waits for it as before. Reads that the
//! layer does on the card (`VICTORY_CARD_STEPS`) take what the card holds, which is current.
//! What the layer itself writes on the card for the title, the destination of a title buffer
//! copy that `VICTORY_CARD_STEPS` does there, is the one write the title expects in title memory
//! at once (the CPU's copy would have put it there): [`force`] makes its pieces forced and hot,
//! so they are compared by the submission that declared them and waited for by what reads them.
//!
//! Known limit (the fork's): shader bytes in a 4 KiB page that the CPU sends up before their
//! piece's compare are lost (the send is of whole changed pages, from a CPU side that lacks the
//! write). It needs the title to write, in a piece that shaders wrote and nobody compared yet,
//! the same page; `forced by a send` counts how often a send reaches a piece in that state.
//!
//! # Narrow
//!
//! `VICTORY_LAZY_NARROW=1` (with the above): what flights write of such a copy counts, for the
//! steps that wait for flights or are done on the card in their order (`Line::blocking`), as
//! only its hot pieces ([`hot_within`]). The skinning passes declare the whole heap written;
//! every constant read of it then waited or was done on the card (5.5 ms a frame of planning on
//! the submitting thread in the fork).
//!
//! # Where it hooks in (host.rs)
//!
//! `card_before`: [`hold_back`] on the pieces hashed again after a send, [`select`] on each
//! declared span of a big copy, [`sweep`] for the copies declared or sent to, [`made_whole`]
//! when a copy is hashed whole; `CardPlan::lazy_found` tells [`found`] what the compare found
//! (from `card_back` and `relay_card_back`); [`line`] is said with the frame line. `Line` keeps
//! the narrow set beside `written`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use crate::shadow::{CardSpan, Shadow};

/// The bytes of a whole piece.
const PIECE_BYTES: u64 = 64 << 10;
/// Compares a piece stays hot for.
const HOT: u8 = 64;
/// Pieces the sweep takes a submission.
const SWEEP: usize = 128;

/// `VICTORY_LAZY_COMPARE_MB`: the smallest copy taken this way, in bytes.
fn parse_mb(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok().filter(|&mb| mb > 0)?.checked_mul(1 << 20)
}

/// `VICTORY_LAZY_HOT`: compares a piece stays hot for after it was last found written.
fn parse_hot(value: Option<&str>) -> u8 {
    value.and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(HOT)
}

/// `VICTORY_LAZY_SWEEP`: pieces of a copy the sweep takes a submission. Not 0 (the fork took
/// it): a sweep of nothing leaves a piece written for the first time unseen for good.
fn parse_sweep(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(SWEEP)
}

/// `VICTORY_LAZY_NARROW`: `1` and nothing else.
fn parse_narrow(value: Option<&str>) -> bool {
    value == Some("1")
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The smallest copy (bytes) taken this way, if on.
pub(super) fn min() -> Option<u64> {
    static MIN: OnceLock<Option<u64>> = OnceLock::new();
    *MIN.get_or_init(|| {
        let min = parse_mb(env("VICTORY_LAZY_COMPARE_MB").as_deref())?;
        tracing::info!(
            mb = min >> 20,
            hot = hot_life(),
            sweep = sweep_len(),
            narrow = narrow_asked(),
            "copies in the card's memory this large are compared only where written lately, before a send, and in a sweep \
             (VICTORY_LAZY_COMPARE_MB; VICTORY_LAZY_HOT, VICTORY_LAZY_SWEEP, VICTORY_LAZY_NARROW)"
        );
        Some(min)
    })
}

fn hot_life() -> u8 {
    static N: OnceLock<u8> = OnceLock::new();
    *N.get_or_init(|| parse_hot(env("VICTORY_LAZY_HOT").as_deref()))
}

fn sweep_len() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| parse_sweep(env("VICTORY_LAZY_SWEEP").as_deref()))
}

fn narrow_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_narrow(env("VICTORY_LAZY_NARROW").as_deref()))
}

/// Whether what flights may write of such a copy counts, for the steps that wait for flights or
/// are done on the card in their order, as only its pieces written lately
/// (`VICTORY_LAZY_NARROW=1`, with `VICTORY_LAZY_COMPARE_MB`).
pub(super) fn narrow() -> bool {
    min().is_some() && narrow_asked()
}

/// Whether `shadow` is a copy in the card's memory at least `min` bytes long. (A window that is
/// a view into the mirror has no card side; a lean copy has one, and nothing is compared of it
/// until it is given a CPU side: `Host::card_before` takes only copies that have the hashes.)
fn big(shadow: &Shadow, min: u64) -> bool {
    shadow.carded() && !shadow.in_mirror() && shadow.span().1 >= min
}

/// Whether `shadow` is compared this way.
pub(super) fn on(shadow: &Shadow) -> bool {
    min().is_some_and(|min| big(shadow, min))
}

/// How a piece was last picked for a compare (`Pieces::how`).
const BY_HOT: u8 = 0;
const BY_SEND: u8 = 1;
const BY_SWEEP: u8 = 2;
const BY_COPY: u8 = 3;

/// What picking pieces of a declared span came to.
#[derive(Debug, Default)]
struct Picked {
    /// Runs of the span's pieces `[i0, i1)` (by place in the span) to compare now.
    runs: Vec<(u32, u32)>,
    hot: u64,
    /// Forced by a send, by a card copy's destination.
    sent: u64,
    copied: u64,
    left: u64,
}

/// What keeping pending pieces out of a rehash came to.
#[derive(Debug, Default)]
struct Held {
    /// The pieces hashed again as always, in order, each once.
    kept: Vec<u32>,
    /// Pending pieces left out of it, each once.
    held: u64,
}

/// What a sweep takes.
#[derive(Debug, Default)]
struct Swept {
    /// In order, each once.
    pieces: Vec<u32>,
    /// Forced pieces (whether the submission declared them or not): by a send, by a card
    /// copy's destination.
    sent: u64,
    copied: u64,
    /// Pending pieces, in turn.
    cold: u64,
}

/// What a compare found written, by how its pieces were picked.
#[derive(Debug, Default)]
struct Found {
    hot: u64,
    sent: u64,
    copied: u64,
    /// By place in the span asked about.
    swept: Vec<u32>,
}

/// The state of one copy's pieces (the selection logic: no device, no copy needed).
#[derive(Default)]
struct Pieces {
    /// Per piece: compares left while it counts as written lately.
    hot: Vec<u8>,
    /// Per piece: left out of a compare since it was last compared.
    pending: Vec<bool>,
    /// Per piece: pending and sent over without being hashed again, or the destination of a
    /// copy the card did for the title.
    forced: Vec<bool>,
    /// Per forced piece: it is the destination of such a copy (and no send forced it first).
    copy: Vec<bool>,
    /// Per piece: how it was last picked (`BY_`).
    how: Vec<u8>,
    /// Per piece: when it was left out (milliseconds of the process, sweeps so far); the
    /// piece's time uncompared, while it is pending.
    since: Vec<(u32, u32)>,
    /// Where the sweep goes on.
    cursor: usize,
    /// Sweeps done.
    calls: u32,
    /// The longest a piece went left out before a compare, since last taken: milliseconds,
    /// sweeps.
    worst: (u32, u32),
}

impl Pieces {
    fn sized(&mut self, pieces: usize) {
        if self.hot.len() < pieces {
            self.hot.resize(pieces, 0);
            self.pending.resize(pieces, false);
            self.forced.resize(pieces, false);
            self.copy.resize(pieces, false);
            self.how.resize(pieces, BY_HOT);
            self.since.resize(pieces, (0, 0));
        }
    }

    /// The copy was hashed whole: nothing is left out, and nothing is known to be hot.
    fn reset(&mut self) {
        self.hot.fill(0);
        self.pending.fill(false);
        self.forced.fill(false);
        self.copy.fill(false);
        self.how.fill(BY_HOT);
    }

    /// Pieces `[first, end)` are written by a copy the card does for the title (the layer's own
    /// work, which the title may read in title memory at once): compared by the next submission
    /// that declares them, or by the sweep. How many were not forced already.
    fn force(&mut self, first: u32, end: u32, now: u32) -> u64 {
        let mut newly = 0;
        for p in first as usize..(end as usize).min(self.hot.len()) {
            // (Hot from now: the flight that lands them is waited for by what reads them, as
            // for any piece written lately, before the compare tells.)
            self.hot[p] = self.hot[p].max(1);
            if self.forced[p] {
                continue;
            }
            self.forced[p] = true;
            self.copy[p] = true;
            if !self.pending[p] {
                self.pending[p] = true;
                self.since[p] = (now, self.calls);
            }
            newly += 1;
        }
        newly
    }

    /// Piece `p` is compared now: the time it was left out ends.
    fn compared(&mut self, p: usize, now: u32) {
        if std::mem::take(&mut self.pending[p]) {
            let (ms, calls) = self.since[p];
            self.worst.0 = self.worst.0.max(now.saturating_sub(ms));
            self.worst.1 = self.worst.1.max(self.calls.wrapping_sub(calls));
        }
    }

    /// Of a declared span of `count` pieces from piece `first`: the runs to compare now (hot
    /// and forced pieces); the others are marked pending.
    fn select(&mut self, first: u32, count: u32, now: u32) -> Picked {
        let mut out = Picked::default();
        for i in 0..count {
            let p = (first + i) as usize;
            if p >= self.hot.len() {
                continue;
            }
            if self.forced[p] || self.hot[p] > 0 {
                if std::mem::take(&mut self.forced[p]) {
                    if std::mem::take(&mut self.copy[p]) {
                        self.how[p] = BY_COPY;
                        out.copied += 1;
                    } else {
                        self.how[p] = BY_SEND;
                        out.sent += 1;
                    }
                } else {
                    self.how[p] = BY_HOT;
                    out.hot += 1;
                }
                self.compared(p, now);
                match out.runs.last_mut() {
                    Some(last) if last.1 == i => last.1 = i + 1,
                    _ => out.runs.push((i, i + 1)),
                }
            } else {
                if !self.pending[p] {
                    self.pending[p] = true;
                    self.since[p] = (now, self.calls);
                }
                out.left += 1;
            }
        }
        out
    }

    /// The pieces a send hashes again (`pieces`, in any order, with repeats): of those, the
    /// pending ones are left out of it and forced into the compare of this submission.
    fn hold_back(&mut self, pieces: impl IntoIterator<Item = u32>) -> Held {
        let mut all: Vec<u32> = pieces.into_iter().collect();
        all.sort_unstable();
        all.dedup();
        let mut out = Held::default();
        for piece in all {
            let p = piece as usize;
            if self.pending.get(p).copied().unwrap_or(false) {
                out.held += 1;
                self.forced[p] = true;
            } else {
                out.kept.push(piece);
            }
        }
        out
    }

    /// After the declared spans: the forced pieces still pending, and the next `len` pending
    /// pieces in turn round the copy.
    fn sweep(&mut self, len: usize, now: u32) -> Swept {
        self.calls = self.calls.wrapping_add(1);
        let n = self.pending.len();
        let mut out = Swept::default();
        for p in 0..n {
            if std::mem::take(&mut self.forced[p]) {
                if std::mem::take(&mut self.copy[p]) {
                    self.how[p] = BY_COPY;
                    out.copied += 1;
                } else {
                    self.how[p] = BY_SEND;
                    out.sent += 1;
                }
                self.compared(p, now);
                out.pieces.push(p as u32);
            }
        }
        let mut looked = 0;
        while out.cold < len as u64 && looked < n {
            let p = self.cursor % n;
            self.cursor = (p + 1) % n;
            looked += 1;
            if self.pending[p] {
                self.how[p] = BY_SWEEP;
                self.compared(p, now);
                out.pieces.push(p as u32);
                out.cold += 1;
            }
        }
        out.pieces.sort_unstable();
        out
    }

    /// `count` pieces from `first` were compared: those `flagged` (by place) were found
    /// written and are hot again; the others cool by a compare.
    fn found(&mut self, first: u32, count: u32, mut flagged: impl FnMut(u32) -> bool, life: u8) -> Found {
        let mut out = Found::default();
        for i in 0..count {
            let p = (first + i) as usize;
            let Some(hot) = self.hot.get_mut(p) else {
                continue;
            };
            if flagged(i) {
                *hot = life;
                match self.how[p] {
                    BY_SEND => out.sent += 1,
                    BY_COPY => out.copied += 1,
                    BY_SWEEP => out.swept.push(i),
                    _ => out.hot += 1,
                }
            } else {
                *hot = hot.saturating_sub(1);
            }
        }
        out
    }

    fn take_worst(&mut self) -> (u32, u32) {
        std::mem::take(&mut self.worst)
    }

    /// The longest any piece pending now has been left out: milliseconds, sweeps.
    fn oldest_left_out(&self, now: u32) -> (u32, u32) {
        let mut oldest = (0, 0);
        for p in (0..self.pending.len()).filter(|&p| self.pending[p]) {
            let (ms, calls) = self.since[p];
            oldest.0 = oldest.0.max(now.saturating_sub(ms));
            oldest.1 = oldest.1.max(self.calls.wrapping_sub(calls));
        }
        oldest
    }
}

/// The copies' pieces, by the copy's own number.
static STATES: Mutex<Option<HashMap<u64, Pieces>>> = Mutex::new(None);

fn with<R>(shadow: &Shadow, f: impl FnOnce(&mut Pieces) -> R) -> R {
    let pieces = pieces_of(shadow);
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let state = states.get_or_insert_with(HashMap::new).entry(shadow.id()).or_default();
    state.sized(pieces);
    f(state)
}

/// Milliseconds since the first call.
fn now_ms() -> u32 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u32
}

/// How many pieces the copy has (piece 0 holds offset 0).
fn pieces_of(shadow: &Shadow) -> usize {
    let len = shadow.span().1 as usize;
    if len == 0 { 0 } else { shadow.card_piece_of(len - 1) as usize + 1 }
}

/// The offsets of the copy's piece `piece`.
fn piece_offsets(shadow: &Shadow, piece: u32) -> (usize, usize) {
    let full = shadow.card_run(0, usize::MAX);
    shadow.card_piece(&full, piece - full.first)
}

/// Contiguous runs of the sorted, unique `pieces`, as spans of the copy.
fn runs_of(shadow: &Shadow, pieces: &[u32]) -> Vec<CardSpan> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let mut j = i + 1;
        while j < pieces.len() && pieces[j] == pieces[j - 1] + 1 {
            j += 1;
        }
        let lo = piece_offsets(shadow, pieces[i]).0;
        let hi = piece_offsets(shadow, pieces[j - 1]).1;
        if lo < hi {
            out.push(shadow.card_run(lo, hi));
        }
        i = j;
    }
    out
}

/// Of the title range `[from, to)` of `shadow`: the parts in pieces written lately, as title
/// ranges, added to `out` (which may hold other ranges already, above this one: the callers
/// sort and join after).
pub(super) fn hot_within(shadow: &Shadow, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
    let start = shadow.span().0 as usize;
    let len = shadow.span().1 as usize;
    let (lo, hi) = (from.max(start) - start, to.min(start + len).saturating_sub(start));
    if lo >= hi {
        return;
    }
    let (first, last) = (shadow.card_piece_of(lo), shadow.card_piece_of(hi - 1));
    let states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = states.as_ref().and_then(|s| s.get(&shadow.id())) else {
        return;
    };
    for piece in first..=last {
        if state.hot.get(piece as usize).is_some_and(|&h| h > 0) {
            let (a, b) = piece_offsets(shadow, piece);
            let (a, b) = (a.max(lo) + start, b.min(hi) + start);
            match out.last_mut() {
                Some(last) if last.0 <= a && last.1 >= a => last.1 = last.1.max(b),
                _ => out.push((a, b)),
            }
        }
    }
}

/// What flights that declared `back` (copies and the title ranges shaders may write in them)
/// and read `textures` back may write, as what steps that wait for flights count: a big copy's
/// parts only where written lately, the rest as declared. Not in order or joined.
pub(super) fn narrowed<'a>(
    back: impl IntoIterator<Item = (&'a Shadow, &'a [(usize, usize)])>,
    textures: impl IntoIterator<Item = (usize, usize)>,
) -> Vec<(usize, usize)> {
    narrowed_at(min(), back, textures)
}

fn narrowed_at<'a>(
    min: Option<u64>,
    back: impl IntoIterator<Item = (&'a Shadow, &'a [(usize, usize)])>,
    textures: impl IntoIterator<Item = (usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = textures.into_iter().collect();
    for (shadow, ranges) in back {
        if min.is_some_and(|min| big(shadow, min)) {
            for &(from, to) in ranges {
                hot_within(shadow, from, to, &mut out);
            }
        } else {
            out.extend(ranges.iter().copied());
        }
    }
    out
}

/// The counters, since the last line.
const DECLARED: usize = 0;
const HOT_C: usize = 1;
const SENT_IN: usize = 2;
const SENT_OUT: usize = 3;
const COPY_IN: usize = 4;
const COPY_OUT: usize = 5;
const SWEPT: usize = 6;
const LEFT: usize = 7;
const HELD: usize = 8;
const FOUND_HOT: usize = 9;
const FOUND_SENT: usize = 10;
const FOUND_COPY: usize = 11;
const FOUND_SWEPT: usize = 12;
const LATE_BYTES: usize = 13;
const COUNTERS: usize = 14;
static STATS: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];

fn note(stat: usize, n: u64) {
    if n != 0 {
        STATS[stat].fetch_add(n, Relaxed);
    }
}

/// The copy was hashed whole (its hashes were just made): nothing of it is pending or hot.
/// (Nothing is kept of a copy that is not compared this way.)
pub(super) fn made_whole(shadow: &Shadow) {
    if on(shadow) {
        reset(shadow);
    }
}

fn reset(shadow: &Shadow) {
    with(shadow, Pieces::reset);
}

/// The hash passes after a send: of `runs`, the pending pieces are left out (and forced into
/// this submission's compare). Without a pending piece among them, `runs` as they were.
pub(super) fn hold_back(shadow: &Shadow, runs: Vec<CardSpan>) -> Vec<CardSpan> {
    let held = with(shadow, |s| s.hold_back(runs.iter().flat_map(|r| r.first..r.first + r.pieces)));
    note(HELD, held.held);
    if held.held == 0 {
        return runs;
    }
    runs_of(shadow, &held.kept)
}

/// The layer's own list wrote title memory `[from, to)` of the copy on the card, as a copy
/// does that is done there for the title (`VICTORY_CARD_STEPS`): the title may read those bytes
/// in title memory as soon as the flight has landed, so their pieces are compared by the next
/// submission that declares them (the list declared them) or by the sweep, hot or not. (The
/// ring of constants moves on every frame: its pieces are new ones each time, never hot.)
pub(super) fn force(shadow: &Shadow, from: usize, to: usize) {
    let start = shadow.span().0 as usize;
    let len = shadow.span().1 as usize;
    let (lo, hi) = (from.max(start) - start, to.min(start + len).saturating_sub(start));
    if lo >= hi {
        return;
    }
    let (first, last) = (shadow.card_piece_of(lo), shadow.card_piece_of(hi - 1));
    let now = now_ms();
    with(shadow, |s| s.force(first, last + 1, now));
}

/// Of a declared `span` of the copy: the runs `[i0, i1)` of its pieces (by place in the span)
/// to compare now; the others are marked pending.
pub(super) fn select(shadow: &Shadow, span: &CardSpan) -> Vec<(u32, u32)> {
    let now = now_ms();
    let picked = with(shadow, |s| s.select(span.first, span.pieces, now));
    note(DECLARED, u64::from(span.pieces));
    note(HOT_C, picked.hot);
    note(SENT_IN, picked.sent);
    note(COPY_IN, picked.copied);
    note(LEFT, picked.left);
    picked.runs
}

/// After the declared spans: the copy's forced pieces still pending, and the next pending
/// pieces of the sweep, as spans to compare now.
pub(super) fn sweep(shadow: &Shadow) -> Vec<CardSpan> {
    let now = now_ms();
    let len = sweep_len();
    let swept = with(shadow, |s| s.sweep(len, now));
    note(SENT_OUT, swept.sent);
    note(COPY_OUT, swept.copied);
    note(SWEPT, swept.cold);
    runs_of(shadow, &swept.pieces)
}

/// A compared span of the copy: the pieces `flagged` (by place in the span) were found written.
pub(super) fn found(shadow: &Shadow, span: &CardSpan, flagged: impl FnMut(u32) -> bool) {
    let life = hot_life();
    let found = with(shadow, |s| s.found(span.first, span.pieces, flagged, life));
    note(FOUND_HOT, found.hot);
    note(FOUND_SENT, found.sent);
    note(FOUND_COPY, found.copied);
    note(FOUND_SWEPT, found.swept.len() as u64);
    let late: u64 = found
        .swept
        .iter()
        .map(|&i| {
            let (lo, hi) = shadow.card_piece(span, i);
            (hi - lo) as u64
        })
        .sum();
    note(LATE_BYTES, late);
}

/// What a line of the counters says: totals of a stretch of `frames`.
struct Totals {
    frames: f64,
    declared: u64,
    hot: u64,
    /// Compared as forced by a send, by a card copy's destination: in a declared span, and
    /// by the sweep outside them.
    sent_in: u64,
    sent_out: u64,
    copy_in: u64,
    copy_out: u64,
    swept: u64,
    left: u64,
    held: u64,
    /// Found written: by a hot compare, after a send, as a card copy's destination, by the
    /// sweep.
    found: [u64; 4],
    late_bytes: u64,
    /// The longest a piece went uncompared in the stretch (ms, sweeps) and the oldest left out
    /// now.
    worst: (u32, u32),
    oldest: (u32, u32),
    /// Pieces of the copies taken this way.
    alive: u64,
    /// Sweeps in a lap of the biggest of them.
    lap: usize,
}

fn describe(t: &Totals, narrow: bool, mb: u64, hot: u8, sweep: usize) -> Option<String> {
    let f = t.frames.max(1.0);
    let forced = t.sent_in + t.sent_out + t.copy_in + t.copy_out;
    let compared = (t.hot + forced + t.swept) as f64 / f;
    if t.declared + t.left + t.held == 0 && compared == 0.0 {
        return None;
    }
    let mb_of = |pieces: f64| pieces * PIECE_BYTES as f64 / (1 << 20) as f64;
    let each = |n: u64| n as f64 / f;
    Some(format!(
        "lazy compare of big copies in the card's memory per frame (VICTORY_LAZY_COMPARE_MB={mb}, narrow {}, hot {hot} compares, \
         sweep {sweep} pieces): compared {compared:.0} of {} pieces alive ({:.0} declared: {:.0} hot, {:.0} forced, {:.0} swept), \
         the compare read {:.1} MB where {:.1} MB would have been read without; {:.0} skipped as cold; forced by a send {:.0} \
         ({:.0} of them outside the declared ranges), by a card copy's destination {:.0} ({:.0} of them outside), {:.0} left out of \
         the rehash after sends; found written: {:.1} hot, {:.1} after a send, {:.1} as a card copy's destination, {:.1} by the \
         sweep; found late {:.0} pieces, {:.2} MB; longest a piece went uncompared {} ms, {} sweeps (bound: lap {} sweeps; oldest \
         left out now {} ms, {} sweeps)",
        if narrow { "on" } else { "off" },
        t.alive,
        each(t.declared),
        each(t.hot),
        each(forced),
        each(t.swept),
        mb_of(compared),
        mb_of(each(t.declared)),
        each(t.left),
        each(t.sent_in + t.sent_out),
        each(t.sent_out),
        each(t.copy_in + t.copy_out),
        each(t.copy_out),
        each(t.held),
        each(t.found[0]),
        each(t.found[1]),
        each(t.found[2]),
        each(t.found[3]),
        each(t.found[3]),
        t.late_bytes as f64 / f / (1 << 20) as f64,
        t.worst.0,
        t.worst.1,
        t.lap,
        t.oldest.0,
        t.oldest.1,
    ))
}

/// With the frame line, `frames` frames since the last: what lazy compares did (nothing if it
/// is off). It also lets go of the states of copies that are gone.
pub(super) fn line(frames: f64) {
    let Some(min) = min() else {
        return;
    };
    let stats: [u64; COUNTERS] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let alive_ids: HashSet<u64> = crate::shadow::carded_copies().iter().map(|s| s.id()).collect();
    let now = now_ms();
    let (mut alive, mut worst, mut oldest, mut lap) = (0u64, (0u32, 0u32), (0u32, 0u32), 0usize);
    {
        let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(states) = states.as_mut() {
            states.retain(|id, _| alive_ids.contains(id));
            for state in states.values_mut() {
                alive += state.hot.len() as u64;
                lap = lap.max(state.hot.len().div_ceil(sweep_len()));
                let w = state.take_worst();
                worst = (worst.0.max(w.0), worst.1.max(w.1));
                let o = state.oldest_left_out(now);
                oldest = (oldest.0.max(o.0), oldest.1.max(o.1));
            }
        }
    }
    let totals = Totals {
        frames,
        declared: stats[DECLARED],
        hot: stats[HOT_C],
        sent_in: stats[SENT_IN],
        sent_out: stats[SENT_OUT],
        copy_in: stats[COPY_IN],
        copy_out: stats[COPY_OUT],
        swept: stats[SWEPT],
        left: stats[LEFT],
        held: stats[HELD],
        found: [stats[FOUND_HOT], stats[FOUND_SENT], stats[FOUND_COPY], stats[FOUND_SWEPT]],
        late_bytes: stats[LATE_BYTES],
        worst,
        oldest,
        alive,
        lap,
    };
    if let Some(text) = describe(&totals, narrow(), min >> 20, hot_life(), sweep_len()) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn pieces(n: usize) -> Pieces {
        let mut p = Pieces::default();
        p.sized(n);
        p
    }

    #[test]
    fn the_switches_read_as_the_fork_reads_them() {
        assert_eq!(parse_mb(None), None);
        assert_eq!(parse_mb(Some("64")), Some(64 << 20));
        assert_eq!(parse_mb(Some(" 8 ")), Some(8 << 20));
        assert_eq!(parse_mb(Some("0")), None);
        assert_eq!(parse_mb(Some("lots")), None);
        assert_eq!(parse_mb(Some("18446744073709551615")), None, "does not fit in bytes");
        assert_eq!(parse_hot(None), 64);
        assert_eq!(parse_hot(Some("5")), 5);
        assert_eq!(parse_hot(Some("0")), 64);
        assert_eq!(parse_hot(Some("999")), 64, "does not fit");
        assert_eq!(parse_sweep(None), 128);
        assert_eq!(parse_sweep(Some("16")), 16);
        assert_eq!(parse_sweep(Some("0")), 128, "a sweep of nothing would leave cold pieces uncompared for good");
        assert!(parse_narrow(Some("1")));
        assert!(!parse_narrow(Some("0")) && !parse_narrow(Some("yes")) && !parse_narrow(None));
    }

    #[test]
    fn a_span_takes_its_hot_and_forced_pieces_and_leaves_the_rest_pending() {
        let mut p = pieces(12);
        p.hot[3] = 2;
        p.hot[4] = 1;
        p.forced[9] = true;
        p.pending[9] = true;
        p.hot[11] = 7;
        let got = p.select(2, 8, 10);
        assert_eq!(got.runs, [(1, 3), (7, 8)], "pieces 3 and 4, then 9, by place in the span");
        assert_eq!((got.hot, got.sent, got.left), (2, 1, 5));
        for q in 2..10 {
            assert_eq!(p.pending[q], ![3, 4, 9].contains(&q), "piece {q}");
        }
        assert!(!p.forced[9], "a forced piece is compared once");
        assert!(!p.pending[0] && !p.pending[1] && !p.pending[10] && !p.pending[11], "outside the span: untouched");
        assert_eq!((p.hot[3], p.hot[4]), (2, 1), "selecting does not cool a piece: what the compare finds does");
    }

    #[test]
    fn a_send_over_a_pending_piece_keeps_it_out_of_the_rehash_and_forces_its_compare() {
        let mut p = pieces(8);
        p.pending[3] = true;
        p.pending[5] = true;
        p.forced[5] = true;
        let held = p.hold_back([1, 3, 2, 3, 5, 4]);
        assert_eq!(held.kept, [1, 2, 4], "the pieces that are rehashed, in order, each once");
        assert_eq!(held.held, 2, "pieces 3 and 5, each once (5 was forced already)");
        assert!(p.forced[3] && p.forced[5] && p.pending[3] && p.pending[5]);
        assert!(!p.forced[1] && !p.forced[2] && !p.forced[4], "a piece compared lately is rehashed as before");
        let again = p.hold_back([3]);
        assert_eq!((again.held, again.kept.len()), (1, 0), "a second send over it changes nothing");
    }

    #[test]
    fn a_forced_piece_is_compared_by_the_next_submission_that_declares_it() {
        let mut p = pieces(6);
        for q in 0..6 {
            p.pending[q] = true;
        }
        p.hold_back([4]);
        let got = p.select(0, 6, 0);
        assert_eq!(got.runs, [(4, 5)]);
        assert_eq!((got.hot, got.sent, got.left), (0, 1, 5));
        assert!(!p.forced[4] && !p.pending[4]);
        let swept = p.sweep(100, 0);
        assert!(!swept.pieces.contains(&4), "compared already: not again by the sweep");
    }

    #[test]
    fn the_sweep_brings_forced_pieces_beyond_its_length() {
        let mut p = pieces(20);
        for q in 0..20 {
            p.pending[q] = true;
        }
        p.forced[17] = true;
        p.forced[2] = true;
        let got = p.sweep(3, 0);
        assert_eq!(got.pieces, [0, 1, 2, 3, 17], "two forced, and the next three that are pending: 0, 1 and 3");
        assert_eq!((got.sent, got.cold), (2, 3));
        assert!(p.pending.iter().enumerate().all(|(q, &pending)| pending == ![0, 1, 2, 3, 17].contains(&q)));
        assert!(p.forced.iter().all(|&f| !f));
    }

    #[test]
    fn the_sweep_goes_round_in_turn_and_takes_a_pending_piece_once() {
        let mut p = pieces(10);
        for q in 0..10 {
            p.pending[q] = true;
        }
        assert_eq!(p.sweep(3, 0).pieces, [0, 1, 2]);
        assert_eq!(p.sweep(3, 0).pieces, [3, 4, 5]);
        assert_eq!(p.sweep(3, 0).pieces, [6, 7, 8]);
        assert_eq!(p.sweep(3, 0).pieces, [9], "the rest is not pending: a lap ends");
        assert!(p.sweep(3, 0).pieces.is_empty());
        p.pending[1] = true;
        p.pending[8] = true;
        assert_eq!(p.sweep(3, 0).pieces, [1, 8], "the cursor went on from where it was, and wraps");
    }

    /// Whatever the pieces do (found written, sent over, quiet), none goes
    /// uncompared for more than a lap of the sweep.
    #[test]
    fn no_piece_goes_uncompared_for_more_than_a_lap_of_the_sweep() {
        let mut seed = 0x2545_F491u32;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for n in [1usize, 2, 7, 128, 129, 300, 2784] {
            for len in [1usize, 3, 100, 128, 5000] {
                let mut p = pieces(n);
                let lap = n.div_ceil(len);
                let mut uncompared = vec![0usize; n];
                let mut worst = 0;
                for call in 0..4 * lap + 20 {
                    for _ in 0..1 + rand() % 6 {
                        let q = rand() as usize % n;
                        p.hot[q] = 4;
                    }
                    let sent: Vec<u32> = (0..rand() % 5).map(|_| rand() % n as u32).collect();
                    p.hold_back(sent);
                    let picked = p.select(0, n as u32, call as u32);
                    let swept = p.sweep(len, call as u32);
                    let mut compared = vec![false; n];
                    for &(a, b) in &picked.runs {
                        for q in a..b {
                            compared[q as usize] = true;
                        }
                    }
                    for &q in &swept.pieces {
                        compared[q as usize] = true;
                    }
                    for q in 0..n {
                        if compared[q] {
                            uncompared[q] = 0;
                        } else {
                            uncompared[q] += 1;
                            worst = worst.max(uncompared[q]);
                        }
                    }
                    for &(a, b) in &picked.runs {
                        p.found(a, b - a, |_| rand() % 7 == 0, 4);
                    }
                    for &q in &swept.pieces {
                        p.found(q, 1, |_| rand() % 9 == 0, 4);
                    }
                }
                assert!(worst < lap, "{n} pieces, a sweep of {len}: a piece went {worst} submissions uncompared, a lap is {lap}");
                let (_, calls) = p.take_worst();
                assert!(calls as usize <= lap, "{n} pieces, a sweep of {len}: the kept worst is {calls} sweeps, a lap is {lap}");
            }
        }
    }

    /// `Host::card_before`'s protocol, step for step, on a model of the card (its bytes, its
    /// hashes and the compare's three modes) in place of the card: the title's writes are sent up
    /// and hashed again but for pending pieces, shaders write anywhere, the compare is of what
    /// `select` and `sweep` pick (and stores the hashes it makes), what it flags is merged into
    /// the title's bytes. No shader write is lost, and none stays unmerged for more than a lap.
    #[test]
    fn no_shader_write_is_lost_or_later_than_a_lap_in_a_model_of_the_card() {
        const BYTES: usize = 64;
        fn hash(bytes: &[u8]) -> u64 {
            bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
        }
        let mut seed = 0x9E37_79B9u32;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for (n, len, life) in [(40usize, 7usize, 4u8), (40, 1, 4), (128, 128, 64), (129, 16, 2), (300, 5, 8), (1, 1, 1)] {
            let lap = n.div_ceil(len) as u32;
            let mut card = vec![0u8; n * BYTES];
            let mut title = card.clone();
            let mut hashes: Vec<u64> = card.chunks(BYTES).map(hash).collect();
            let mut wrote = vec![0u32; n * BYTES];
            let mut p = pieces(n);
            let rounds = 400u32;
            for round in 0..rounds {
                let loud = round < 300;
                // The title writes where no shader write is unmerged, and the bytes go up.
                let mut sent: Vec<(usize, usize)> = Vec::new();
                for _ in 0..if loud { rand() % 4 } else { 0 } {
                    let at = rand() as usize % (n * BYTES - 8).max(1);
                    if at + 8 > n * BYTES || (at..at + 8).any(|i| card[i] != title[i]) {
                        continue;
                    }
                    let v = rand() as u8 | 1;
                    title[at..at + 8].fill(v);
                    sent.push((at, at + 8));
                }
                let mut touched: Vec<u32> = Vec::new();
                for &(a, b) in &sent {
                    card[a..b].copy_from_slice(&title[a..b]);
                    touched.extend((a / BYTES) as u32..=((b - 1) / BYTES) as u32);
                }
                // The hashes of the pieces sent over, but those left out of a compare.
                let held = p.hold_back(touched);
                for &q in &held.kept {
                    hashes[q as usize] = hash(&card[q as usize * BYTES..][..BYTES]);
                }
                // Shaders write: a few places each round, and some anywhere, once.
                if loud {
                    let places = [3 % n, n / 2, n.saturating_sub(2)];
                    for k in 0..rand() % 3 + if round < 100 { 3 } else { 0 } {
                        let q = if k < 3 && round < 100 { places[k as usize] } else { rand() as usize % n };
                        let at = q * BYTES + rand() as usize % BYTES;
                        let v = (rand() as u8) ^ title[at] ^ 0x55;
                        if card[at] != v {
                            card[at] = v;
                            wrote[at] = round;
                        }
                    }
                }
                // The compare of what is picked, which stores its hashes, and the merge.
                let picked = p.select(0, n as u32, round);
                let swept = p.sweep(len, round);
                let mut compared: Vec<u32> = picked.runs.iter().flat_map(|&(a, b)| a..b).collect();
                compared.extend(&swept.pieces);
                let mut flagged = vec![false; n];
                for &q in &compared {
                    let h = hash(&card[q as usize * BYTES..][..BYTES]);
                    flagged[q as usize] = h != hashes[q as usize];
                    hashes[q as usize] = h;
                }
                for &(a, b) in &picked.runs {
                    p.found(a, b - a, |i| flagged[(a + i) as usize], life);
                }
                for &q in &swept.pieces {
                    p.found(q, 1, |_| flagged[q as usize], life);
                }
                for q in (0..n).filter(|&q| flagged[q]) {
                    for i in q * BYTES..(q + 1) * BYTES {
                        if card[i] != title[i] {
                            title[i] = card[i];
                        }
                    }
                }
                // What the shaders wrote is in the title's bytes within a lap, or is still being waited for.
                for i in 0..n * BYTES {
                    if card[i] != title[i] {
                        assert!(
                            round - wrote[i] < lap,
                            "{n} pieces, a sweep of {len}: a shader's write to byte {i} was {} rounds unmerged, a lap is {lap}",
                            round - wrote[i]
                        );
                    }
                }
            }
            assert!(card == title, "{n} pieces, a sweep of {len}: the card and the title's bytes differ at the end");
        }
    }

    #[test]
    fn a_piece_found_written_stays_hot_for_its_life_and_cools_one_compare_at_a_time() {
        let mut p = pieces(4);
        p.found(0, 4, |i| i == 1, 3);
        assert_eq!(p.hot, [0, 3, 0, 0]);
        for _ in 0..2 {
            p.found(1, 1, |_| false, 3);
        }
        assert_eq!(p.hot[1], 1);
        p.found(1, 1, |_| false, 3);
        assert_eq!(p.hot[1], 0);
        p.found(1, 1, |_| false, 3);
        assert_eq!(p.hot[1], 0, "it does not wrap");
        p.found(1, 1, |_| true, 3);
        assert_eq!(p.hot[1], 3);
    }

    #[test]
    fn what_the_sweep_finds_is_told_apart_from_what_a_hot_compare_finds() {
        let mut p = pieces(6);
        p.hot[1] = 5;
        p.select(0, 6, 0);
        let swept = p.sweep(2, 0);
        assert_eq!(swept.pieces, [0, 2]);
        let hot = p.found(1, 1, |_| true, 5);
        assert_eq!((hot.hot, hot.sent, hot.swept.len()), (1, 0, 0));
        let late = p.found(0, 1, |_| true, 5);
        assert_eq!((late.hot, late.sent, late.swept.as_slice()), (0, 0, &[0][..]), "by its place in the span found");
        let nothing = p.found(2, 1, |_| false, 5);
        assert_eq!((nothing.hot, nothing.sent, nothing.swept.len()), (0, 0, 0));
        let again = p.found(0, 1, |_| true, 5);
        assert_eq!(again.swept.len(), 1, "it is told apart for as long as the piece was picked that way");
    }

    #[test]
    fn a_forced_piece_that_is_found_is_told_apart() {
        let mut p = pieces(6);
        p.pending[3] = true;
        p.hold_back([3]);
        p.select(0, 6, 0);
        let got = p.found(3, 1, |_| true, 5);
        assert_eq!((got.hot, got.sent, got.swept.len()), (0, 1, 0));
    }

    #[test]
    fn the_longest_a_piece_went_uncompared_is_kept_in_time_and_in_sweeps() {
        let mut p = pieces(8);
        p.select(0, 8, 100);
        p.sweep(3, 130);
        p.select(0, 8, 160);
        p.sweep(3, 170);
        assert_eq!(p.take_worst(), (70, 2), "pieces 3 to 5: left out at 100 ms, swept at 170 ms by the second sweep");
        assert_eq!(p.take_worst(), (0, 0), "taken");
        assert_eq!(p.oldest_left_out(200), (100, 2), "pieces 6 and 7, left out since 100 ms and before any sweep");
    }

    #[test]
    fn a_compare_that_forced_or_heated_a_piece_ends_its_time_left_out() {
        let mut p = pieces(4);
        p.select(0, 4, 10);
        p.hold_back([2]);
        p.hot[1] = 3;
        p.select(0, 4, 50);
        assert_eq!(p.take_worst(), (40, 0), "pieces 1 and 2 were left out for 40 ms and no sweep went by");
    }

    #[test]
    fn the_destination_of_a_copy_done_on_the_card_is_forced_into_the_next_compare() {
        let mut p = pieces(10);
        p.select(0, 10, 30);
        p.hold_back([6]);
        assert_eq!(p.force(2, 4, 40), 2, "pieces 2 and 3");
        assert!(p.pending[2] && p.pending[3] && p.forced[2] && p.forced[3] && p.copy[2] && p.copy[3]);
        assert_eq!(p.force(3, 5, 50), 1, "piece 3 is forced already: only 4 is new");
        assert_eq!(p.force(6, 7, 60), 0);
        assert!(!p.copy[6], "a send forced it first: it is the send's");
        let got = p.select(0, 10, 100);
        assert_eq!(got.runs, [(2, 5), (6, 7)], "2, 3 and 4 by their copies, 6 by a send");
        assert_eq!((got.hot, got.sent, got.copied, got.left), (0, 1, 3, 6));
        assert!(p.forced.iter().all(|&f| !f) && p.copy.iter().all(|&c| !c));
        assert_eq!(p.take_worst().0, 70, "left out from 30 ms to 100 ms");
        p.found(2, 3, |i| i == 1, 4);
        let told = p.found(2, 3, |_| true, 4);
        assert_eq!((told.hot, told.sent, told.copied), (0, 0, 3), "told apart from what a hot compare or a send finds");
    }

    #[test]
    fn a_copys_destination_outside_the_declared_ranges_comes_with_the_sweep() {
        let mut p = pieces(20);
        p.force(15, 16, 0);
        let got = p.sweep(2, 0);
        assert_eq!(got.pieces, [15], "nothing else is pending: the sweep has no cold pieces to add");
        assert_eq!((got.sent, got.copied, got.cold), (0, 1, 0));
        let got = p.sweep(2, 0);
        assert!(got.pieces.is_empty());
    }

    #[test]
    fn the_destination_of_a_copy_is_forced_by_title_addresses_and_cut_to_the_copy() {
        let shadow = copy(START, LEN);
        let span = shadow.card_span(START as usize, (START + LEN) as usize).unwrap();
        let at = |o: usize| START as usize + o;
        // 100 bytes from the last 40 bytes of piece 1 to the first 60 of piece 2
        force(&shadow, at(piece_at(2).0 - 40), at(piece_at(2).0 + 60));
        // beyond the copy: nothing
        force(&shadow, at(LEN as usize + 10), at(LEN as usize + 500));
        force(&shadow, at(0) - 500, at(0) - 10);
        let mut hot = Vec::new();
        hot_within(&shadow, START as usize, (START + LEN) as usize, &mut hot);
        assert_eq!(
            hot,
            [(at(piece_at(1).0), at(piece_at(2).1))],
            "what the flight lands is waited for by what reads it, as for what was written lately"
        );
        let got = select(&shadow, &span);
        assert_eq!(got, [(1, 3)], "pieces 1 and 2");
        assert!(sweep(&shadow).iter().all(|r| r.first != 1 && r.first != 2), "compared already");
    }

    #[test]
    fn a_copy_hashed_whole_forgets_what_was_pending_forced_and_hot() {
        let shadow = copy(START, LEN);
        let span = shadow.card_span(START as usize, (START + LEN) as usize).unwrap();
        with(&shadow, |s| s.hot[2] = 9);
        select(&shadow, &span);
        hold_back(&shadow, vec![shadow.card_run(piece_at(3).0, piece_at(3).1)]);
        assert!(!on(&shadow), "no switch: no copy is taken this way, and `made_whole` keeps nothing of it");
        reset(&shadow);
        with(&shadow, |s| {
            assert!(s.hot.iter().all(|&h| h == 0));
            assert!(s.pending.iter().all(|&p| !p) && s.forced.iter().all(|&f| !f));
        });
        assert!(sweep(&shadow).is_empty(), "every hash is new: nothing is left out of a compare");
    }

    fn copy(start: u64, len: u64) -> Arc<Shadow> {
        Shadow::unbacked(start, std::ptr::null_mut(), len, true)
    }

    /// Title memory 0x4300 into a piece, 6 pieces long: 7 pieces hold it.
    const SKEW: u64 = 0x4300;
    const START: u64 = 0x7_0000_0000 + SKEW;
    const LEN: u64 = 6 * PIECE_BYTES;

    fn piece_at(k: u64) -> (usize, usize) {
        (((k * PIECE_BYTES).saturating_sub(SKEW)) as usize, (((k + 1) * PIECE_BYTES - SKEW).min(LEN)) as usize)
    }

    #[test]
    fn the_hot_pieces_are_ranges_of_title_memory_cut_to_what_was_asked() {
        let shadow = copy(START, LEN);
        assert_eq!(shadow.card_piece_of(0), 0);
        let mut out = Vec::new();
        hot_within(&shadow, START as usize, (START + LEN) as usize, &mut out);
        assert!(out.is_empty(), "nothing is hot");
        with(&shadow, |s| {
            s.hot[2] = 1;
            s.hot[3] = 1;
            s.hot[6] = 9;
        });
        let at = |o: usize| START as usize + o;
        hot_within(&shadow, START as usize, (START + LEN) as usize, &mut out);
        assert_eq!(out, [(at(piece_at(2).0), at(piece_at(3).1)), (at(piece_at(6).0), at(LEN as usize))]);
        out.clear();
        let from = at(piece_at(2).0 + 100);
        hot_within(&shadow, from, at(piece_at(3).0 + 40), &mut out);
        assert_eq!(out, [(from, at(piece_at(3).0 + 40))], "cut at both ends");
        out.clear();
        hot_within(&shadow, at(0), at(piece_at(1).1), &mut out);
        assert!(out.is_empty());
        let mut kept = vec![(1usize, 2usize)];
        hot_within(&shadow, START as usize, (START + LEN) as usize, &mut kept);
        assert_eq!(kept[0], (1, 2), "what the caller has is kept");
        assert_eq!(kept.len(), 3);
    }

    #[test]
    fn the_narrow_set_keeps_whole_what_is_not_taken_this_way_and_cuts_a_big_copy_to_what_is_hot() {
        const BIG: u64 = 70 << 20;
        let big_copy = copy(0xC_0000_0000, BIG);
        let small = copy(0xD_0000_0000, 1 << 20);
        let at = |copy: &Shadow, o: usize| copy.span().0 as usize + o;
        with(&big_copy, |s| {
            s.hot[5] = 3;
            s.hot[6] = 1;
            s.hot[40] = 9;
        });
        let whole_big = (at(&big_copy, 0), at(&big_copy, BIG as usize));
        let whole_small = (at(&small, 0), at(&small, 1 << 20));
        let (b, s): (&Shadow, &Shadow) = (&big_copy, &small);
        let (big_ranges, small_ranges, no_ranges) = ([whole_big], [whole_small], [(0usize, 0usize); 0]);
        let back = [(b, &big_ranges[..]), (s, &small_ranges[..])];
        let textures = [(1usize, 9usize)];
        let mut got = narrowed_at(Some(64 << 20), back, textures);
        got.sort_unstable();
        got.dedup();
        let (a5, b6) = (at(&big_copy, 5 * PIECE_BYTES as usize), at(&big_copy, 7 * PIECE_BYTES as usize));
        let (a40, b40) = (at(&big_copy, 40 * PIECE_BYTES as usize), at(&big_copy, 41 * PIECE_BYTES as usize));
        assert_eq!(got, [(1, 9), (a5, b6), (a40, b40), whole_small], "textures and the small copy whole, the big one by its hot pieces");
        let off = narrowed_at(None, back, textures);
        assert!(off.contains(&whole_big) && off.contains(&whole_small), "not taken this way: whole");
        assert!(narrowed_at(Some(64 << 20), [(b, &no_ranges[..])], []).is_empty());
    }

    /// What the compare left for a plan's ranges (a dword each piece, odd where it differs, from
    /// the range's place) is what `lazy` is told: only of its own ranges, and only compared.
    #[test]
    fn a_plan_tells_lazy_which_of_its_pieces_the_compare_found_written() {
        use super::super::{CardPlan, CardRange};
        let shadow = copy(START, LEN);
        let range = |first: u64, last: u64, at: u32, lazy: bool, compared: bool| CardRange {
            shadow: shadow.clone(),
            declared: (0, 0),
            span: shadow.card_run(piece_at(first).0, piece_at(last).1),
            at,
            compared,
            picked: false,
            lazy,
        };
        let plan = CardPlan {
            // pieces 1 to 4 at dword 2, not lazy: untouched; pieces 5 to 6 at 8; pieces 0 and 1
            // at 6, lazy but not compared (every piece was fetched: nothing is found)
            ranges: vec![range(1, 4, 2, false, true), range(5, 6, 8, true, true), range(0, 1, 6, true, false)],
            check: None,
            _synced: Vec::new(),
            lists: Vec::new(),
            sent_as: 0,
            looks: None,
            sends: None,
        };
        let mut differs = vec![0u32; 12];
        differs[2] = 1;
        differs[3] = 1;
        differs[9] = (0x1234 << 1) | 1;
        differs[8] = 0x2468 << 1;
        differs[6] = 1;
        plan.lazy_found(&differs);
        let mut hot = Vec::new();
        hot_within(&shadow, START as usize, (START + LEN) as usize, &mut hot);
        let at = |o: usize| START as usize + o;
        assert_eq!(hot, [(at(piece_at(6).0), at(LEN as usize))], "dword 9 is the second piece of the lazy range at 8");
    }

    #[test]
    fn pieces_are_given_back_as_runs_with_the_copys_skew() {
        let shadow = copy(START, LEN);
        let runs = runs_of(&shadow, &[0, 1, 3, 5, 6]);
        assert_eq!(runs.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(0, 2), (3, 1), (5, 2)]);
        assert!(runs.iter().all(|r| r.skew == SKEW as u32));
        assert_eq!((runs[0].from as usize, runs[0].to as usize), (0, piece_at(1).1));
        assert_eq!((runs[2].from as usize, runs[2].to as usize), (piece_at(5).0, LEN as usize));
        assert!(runs_of(&shadow, &[]).is_empty());
    }

    #[test]
    fn a_copy_is_compared_lazily_only_if_it_is_a_big_card_copy() {
        const BIG: u64 = 70 << 20;
        let big_copy = copy(0x9_0000_0000, BIG);
        assert!(big(&big_copy, 64 << 20));
        assert!(!big(&big_copy, 128 << 20));
        assert!(!big(&copy(0x9_8000_0000, 1 << 20), 64 << 20));
        let cpu_only = Shadow::unbacked(0xA_0000_0000, std::ptr::null_mut(), BIG, false);
        assert!(!big(&cpu_only, 64 << 20), "no card side, no compare to make lazy");
        let lean = Shadow::unbacked_lean(0xB_0000_0000, BIG);
        assert!(big(&lean, 64 << 20), "a lean copy is big all the same: the compare leaves it alone until it has a CPU side");
    }

    #[test]
    fn the_wrappers_pick_hold_and_sweep_by_the_copys_pieces() {
        let shadow = copy(START, LEN);
        let span = shadow.card_span(START as usize, (START + LEN) as usize).unwrap();
        assert_eq!(span.pieces, 7);
        with(&shadow, |s| {
            s.hot[1] = 2;
            s.hot[4] = 1;
        });
        let picked = select(&shadow, &span);
        assert_eq!(picked, [(1, 2), (4, 5)]);
        let kept = hold_back(&shadow, vec![shadow.card_run(piece_at(3).0, piece_at(5).1)]);
        assert_eq!(kept.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(4, 1)], "3 and 5 are pending: left out");
        let swept = sweep(&shadow);
        assert_eq!(
            swept.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(),
            [(0, 1), (2, 2), (5, 2)],
            "the forced 3 and 5, and the pending 0, 2 and 6 (a sweep of 128 is more than there are); 1 and 4 were compared"
        );
    }

    #[test]
    fn the_line_says_what_was_compared_of_what_there_is() {
        let totals = Totals {
            frames: 2.0,
            declared: 6000,
            hot: 400,
            sent_in: 100,
            sent_out: 20,
            copy_in: 0,
            copy_out: 0,
            swept: 1000,
            left: 5000,
            held: 120,
            found: [30, 10, 0, 4],
            late_bytes: 4 * PIECE_BYTES,
            worst: (350, 21),
            oldest: (200, 9),
            alive: 2784,
            lap: 22,
        };
        let text = describe(&totals, true, 64, 64, 128).unwrap();
        for wanted in [
            "VICTORY_LAZY_COMPARE_MB=64",
            "narrow on",
            "760 of 2784 pieces alive",
            "187.5 MB",
            "47.5 MB",
            "2500 skipped as cold",
            "forced by a send 60",
            "found late 2 pieces",
            "350 ms",
            "21 sweeps",
            "lap 22",
        ] {
            assert!(text.contains(wanted), "{wanted:?} not in {text:?}");
        }
        assert!(text.contains("by a card copy's destination 0"), "{text}");
        let copying = Totals { copy_in: 30, copy_out: 6, found: [30, 10, 8, 4], ..totals };
        let text = describe(&copying, false, 64, 64, 128).unwrap();
        for wanted in ["narrow off", "by a card copy's destination 18 (3 of them outside", "778 of 2784 pieces alive", "48.6 MB"] {
            assert!(text.contains(wanted), "{wanted:?} not in {text:?}");
        }
        let quiet = Totals { declared: 0, hot: 0, sent_in: 0, sent_out: 0, copy_in: 0, copy_out: 0, swept: 0, left: 0, held: 0, ..totals };
        assert!(describe(&quiet, false, 64, 64, 128).is_none(), "nothing to say while nothing is compared");
    }
}
