//! Upload memory for lists, cut from blocks.
//!
//! A host list needs upload memory all the time: scratch for its constants
//! and rectangles (`HostList::scratch`, chunks of 256 KiB and 4 MiB), and a
//! buffer for each copy into a texture that the CPU fills (`HostList::upload_cpu`,
//! `HostList::upload`).
//! Each was an upload buffer of its own, created with `CREATE_NOT_RESIDENT`
//! and then made resident with a synchronous `MakeResident` on the thread that
//! asked ([`crate::host::resident`], some half a millisecond each). The chunks
//! were kept for the next list only when one of exactly the same size was
//! asked for and less than 128 MB were kept, so a burst of lists (a world
//! loading) made and freed them again and again: in a run of the title some
//! 15,000 upload buffers were made in the 27 seconds of the load, each one
//! made resident (`docs/perf/log/2026-12-02-upload-blocks.md`).
//!
//! Here that memory is cut from blocks of 64 MiB, each one upload buffer made
//! resident and mapped once (and mapped for the CPU for good), and handed out
//! as ranges of it: the caller gets the block's resource, an offset in it
//! (a multiple of 512, so that a texture copy's footprint may start there) and
//! the CPU's pointer to the range. The allocator follows the one `pool/pc.rs`
//! cuts the PC's textures with (the same `Ranges`, a block made outside the
//! lock the other threads use, one made ahead), with these differences, and
//! why:
//!
//! - **A range is used again when the card is done with it, not after a
//!   time.** A range is given back when the list that held it is reset or let
//!   go, which the host does only after the list's last submission has been
//!   waited for (`HostList::reset`); the card has finished with what the list
//!   read. That is the rule the chunks kept for the next list went by. An
//!   upload buffer of its own that was released could not be handed out to
//!   anyone else while the card read it; a range of a block can, so a range
//!   given back also names the newest submission begun at that moment
//!   ([`crate::host::submissions`]) and is used again only once that one has
//!   finished ([`Blocks::give`]): at once in the common case, a few submissions
//!   later when others are in flight. No timer is involved.
//! - **Memory is not zeroed when used again.** A buffer made one by one began
//!   as zeros; a range does not. The callers write what they read
//!   (`HostList::upload_cpu` says so; `scratch` was never zero once a chunk was
//!   kept for the next list).
//! - **The blocks are upload buffers, not heaps with placed buffers.** Callers
//!   take a resource and an offset (scratch already did), and a range of one
//!   buffer costs no resource of its own. Upload memory is in one state for
//!   good (generic read), so ranges that different lists use at once never
//!   disagree about the state of the buffer. (Buffers the card writes, the
//!   shared ones, would, and are not cut from blocks.)
//! - **The empty blocks kept follow the old limit.** Two (128 MB, the old
//!   spare chunks' limit), sixteen (1 GiB, `keep_freed`) while the card and
//!   the PC have room, one under the PC's memory pressure and none while the
//!   system's commit is short ([`sweep`]).
//!
//! Pieces longer than a quarter of a block (16 MiB), a device or system that
//! refuses a block, and every request with `VICTORY_UPLOAD_BLOCKS=0` are made
//! one by one, as before.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::{BLOCK, Piece, Ranges};

/// Every range starts at a multiple of this, and its length is one: the copy
/// of a texture from a buffer begins at a multiple of 512, and constants at a
/// multiple of 256.
pub(crate) const ALIGN: u64 = 512;
/// The longest range cut from a block: a quarter of it. (Bigger buffers are
/// rare and made one by one; they would pin a block.)
const MOST_PIECE: u64 = BLOCK / 4;
/// Empty blocks kept at most, normally.
const SPARE: usize = 2;
/// The same while the card and the PC have room ([`crate::host::keep_freed`]):
/// 1 GiB, what the scratch chunks kept for the next list were allowed then.
const SPARE_KEPT: usize = 16;
/// A block is made ahead when no block is empty and less than this is free.
const LOW: u64 = BLOCK / 4;
/// Milliseconds after the system refused a block before another is asked for.
const RETRY_MS: u64 = 500;

/// Counters, in [`Blocks::stats`]: blocks made (all, and of them those made
/// ahead of need), ranges served and their bytes, requests that were too long
/// for a block, and asks that found no block and could make none.
const MADE: usize = 0;
const AHEAD: usize = 1;
const SERVED: usize = 2;
const SERVED_BYTES: usize = 3;
const TOO_BIG: usize = 4;
const NO_BLOCK: usize = 5;
const STATS: usize = 6;

/// Whether the value of `VICTORY_UPLOAD_BLOCKS` leaves the blocks on:
/// anything but "0".
fn asked(value: Option<&str>) -> bool {
    value != Some("0")
}

/// Whether upload memory for lists (scratch chunks, the buffers of
/// `HostList::upload`) is cut from blocks of 64 MiB made resident once
/// (`VICTORY_UPLOAD_BLOCKS`; on unless it is `0`). With `0` each is an upload
/// buffer of its own, made resident when it is made, as before this existed,
/// and nothing here is used. Read once.
///
/// The switch exists to measure the change (the same scene with and without).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var("VICTORY_UPLOAD_BLOCKS").ok().as_deref()))
}

/// What [`Blocks::cut`] gave.
#[derive(Debug)]
pub(super) enum Cut<B> {
    /// The piece, the block it lies in, and whether blocks are to be made
    /// ahead ([`Blocks::begin_ahead`]).
    Piece(Piece, B, bool),
    /// Not for a block (it is longer than [`MOST_PIECE`], or empty).
    TooBig,
    /// No block has a place and none could be made (the system refused one a
    /// moment ago, or now).
    NoBlock,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The bytes of `free`.
    room: u64,
}

struct State<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back whose submission has not finished, with the number
    /// of the one they wait for.
    waiting: VecDeque<(u64, Piece)>,
    /// The newest submission known to have finished.
    seen: u64,
    /// The bytes of the pieces handed out and not given back, and of those
    /// given back and waiting.
    leased: u64,
    waiting_bytes: u64,
    /// Empty blocks kept ([`Blocks::sweep`] sets it).
    spares: usize,
}

/// The blocks upload memory is cut from, and what they count.
pub(super) struct Blocks<B> {
    state: Mutex<State<B>>,
    /// Held by the thread that makes a block, while it makes it; never with
    /// the state's lock (taken after it, never before it, if both are held).
    making: Mutex<()>,
    /// No block is asked for before this time (ms): one was refused.
    retry_at: AtomicU64,
    /// A thread is making a block ahead of need.
    ahead_running: AtomicBool,
    stats: [AtomicU64; STATS],
}

/// What the blocks hold and have done, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Census {
    pub blocks: u64,
    pub free: u64,
    pub leased: u64,
    pub waiting: u64,
    pub stats: [u64; STATS],
}

/// The right to make a block ahead of need ([`Blocks::begin_ahead`]): one
/// thread has it at a time, and gives it up when this is dropped.
pub(super) struct Ahead<'a, B>(&'a Blocks<B>);

impl<B: Clone> Ahead<'_, B> {
    /// [`Blocks::make_ahead`].
    pub(super) fn make(&self, now: u64, completed: u64, make: impl FnOnce() -> Option<B>) -> bool {
        self.0.make_ahead(now, completed, make)
    }
}

impl<B> Drop for Ahead<'_, B> {
    fn drop(&mut self) {
        self.0.ahead_running.store(false, Ordering::Release);
    }
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<B: Clone> State<B> {
    fn empty(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.room == BLOCK).count()
    }

    /// Whether no block is empty and the blocks have little room between
    /// them: the next piece may well need a block of its own.
    fn low(&self) -> bool {
        self.empty() == 0 && self.blocks.iter().flatten().map(|b| b.room).sum::<u64>() < LOW
    }

    /// Makes the pieces whose submission has finished free.
    fn reclaim(&mut self, completed: u64) {
        if completed <= self.seen {
            return;
        }
        self.seen = completed;
        if self.waiting.is_empty() {
            return;
        }
        for (stamp, piece) in std::mem::take(&mut self.waiting) {
            if stamp <= completed {
                self.waiting_bytes -= piece.len;
                self.free_piece(piece);
            } else {
                self.waiting.push_back((stamp, piece));
            }
        }
    }

    fn free_piece(&mut self, piece: Piece) {
        if let Some(Some(block)) = self.blocks.get_mut(piece.block) {
            block.free.give(piece.start, piece.len);
            block.room += piece.len;
        }
    }

    /// The piece of `len` bytes at a multiple of `align` in the block with the
    /// least room that has a place for it (the blocks that are used most fill
    /// first, and the others drain and can be let go).
    fn take(&mut self, len: u64, align: u64) -> Option<(Piece, B)> {
        let mut order: Vec<(u64, usize)> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.as_ref().filter(|b| b.room >= len).map(|b| (b.room, i)))
            .collect();
        order.sort_unstable();
        for (_, at) in order {
            let Some(block) = self.blocks[at].as_mut() else { continue };
            if let Some(start) = block.free.take(len, align) {
                block.room -= len;
                self.leased += len;
                return Some((Piece { block: at, start, len }, block.memory.clone()));
            }
        }
        None
    }

    fn add(&mut self, memory: B) -> usize {
        let block = Block { memory, free: Ranges::new(BLOCK), room: BLOCK };
        match self.blocks.iter().position(Option::is_none) {
            Some(at) => {
                self.blocks[at] = Some(block);
                at
            }
            None => {
                self.blocks.push(Some(block));
                self.blocks.len() - 1
            }
        }
    }

    /// Lets go of the empty blocks past `keep` (the last made first): their
    /// memory, to be dropped with no lock held. A block that a piece given
    /// back waits in is not empty.
    fn trim(&mut self, keep: usize) -> Vec<B> {
        let mut extra = self.empty().saturating_sub(keep);
        let mut gone = Vec::new();
        for slot in self.blocks.iter_mut().rev() {
            if extra == 0 {
                break;
            }
            if slot.as_ref().is_some_and(|b| b.room == BLOCK)
                && let Some(block) = slot.take()
            {
                gone.push(block.memory);
                extra -= 1;
            }
        }
        while matches!(self.blocks.last(), Some(None)) {
            self.blocks.pop();
        }
        gone
    }

    /// Whether blocks are to be made ahead: they are low ([`State::low`]) and
    /// spares are kept at all (not while the system's commit is short).
    fn ahead_wanted(&self) -> bool {
        self.spares > 0 && self.low()
    }
}

impl<B: Clone> Blocks<B> {
    pub(super) const fn new() -> Blocks<B> {
        Blocks {
            state: Mutex::new(State {
                blocks: Vec::new(),
                waiting: VecDeque::new(),
                seen: 0,
                leased: 0,
                waiting_bytes: 0,
                spares: SPARE,
            }),
            making: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            ahead_running: AtomicBool::new(false),
            stats: [const { AtomicU64::new(0) }; STATS],
        }
    }

    fn count(&self, what: usize) -> u64 {
        self.stats[what].fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(super) fn stat(&self, what: usize) -> u64 {
        self.stats[what].load(Ordering::Relaxed)
    }

    /// A piece of a block there is (none is made), and whether blocks are low.
    fn take(&self, len: u64, align: u64, completed: u64) -> Option<(Piece, B, bool)> {
        let mut state = guard(&self.state);
        state.reclaim(completed);
        let (piece, memory) = state.take(len, align)?;
        Some((piece, memory, state.low()))
    }

    fn served(&self, piece: &Piece) {
        self.count(SERVED);
        self.stats[SERVED_BYTES].fetch_add(piece.len, Ordering::Relaxed);
    }

    /// A piece of `len` bytes (rounded up to a multiple of `align`) at a
    /// multiple of `align`, in a block there is or one `make` makes. Pieces
    /// given back whose submission is `completed` or older are free first.
    /// `make` runs with the state unlocked (and with no lock that a thread
    /// giving a piece back takes), and not while another thread makes one:
    /// that thread's block is looked at first.
    pub(super) fn cut(
        &self,
        len: u64,
        align: u64,
        completed: u64,
        now: u64,
        make: impl FnOnce() -> Option<B>,
    ) -> Cut<B> {
        let len = len.next_multiple_of(align.max(1));
        if len == 0 || len > MOST_PIECE {
            self.count(TOO_BIG);
            return Cut::TooBig;
        }
        if let Some((piece, memory, low)) = self.take(len, align, completed) {
            self.served(&piece);
            return Cut::Piece(piece, memory, low);
        }
        let _making = guard(&self.making);
        // A block made while this waited for its turn.
        if let Some((piece, memory, low)) = self.take(len, align, completed) {
            self.served(&piece);
            return Cut::Piece(piece, memory, low);
        }
        if now < self.retry_at.load(Ordering::Relaxed) {
            self.count(NO_BLOCK);
            return Cut::NoBlock;
        }
        let Some(memory) = make() else {
            self.retry_at.store(now.saturating_add(RETRY_MS), Ordering::Relaxed);
            self.count(NO_BLOCK);
            return Cut::NoBlock;
        };
        // The block and its first piece under one lock: no other thread takes
        // the room it was made for.
        let taken = {
            let mut state = guard(&self.state);
            state.reclaim(completed);
            state.add(memory);
            state.take(len, align).map(|(piece, memory)| (piece, memory, state.low()))
        };
        self.count(MADE);
        match taken {
            Some((piece, memory, low)) => {
                self.served(&piece);
                Cut::Piece(piece, memory, low)
            }
            // (A new block holds any piece that is cut at all: not reached.)
            None => Cut::NoBlock,
        }
    }

    /// A piece cut from a block is let go: free for [`Blocks::cut`] once
    /// submission `stamp` has finished (at once if `completed`, the newest
    /// that is known to have, is that or newer).
    pub(super) fn give(&self, piece: Piece, stamp: u64, completed: u64) {
        let mut state = guard(&self.state);
        state.reclaim(completed);
        state.leased -= piece.len;
        if stamp <= state.seen {
            state.free_piece(piece);
        } else {
            state.waiting_bytes += piece.len;
            state.waiting.push_back((stamp, piece));
        }
    }

    /// The right to make a block ahead of need, if the blocks are low and no
    /// other thread has that right. It ends when [`Ahead`] is dropped.
    pub(super) fn begin_ahead(&self, now: u64) -> Option<Ahead<'_, B>> {
        // (Asked after every piece cut while the blocks are low: the state's
        // lock is not taken for one that another thread is already at.)
        if self.ahead_running.load(Ordering::Acquire)
            || now < self.retry_at.load(Ordering::Relaxed)
            || !guard(&self.state).ahead_wanted()
        {
            return None;
        }
        self.ahead_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
            .then_some(Ahead(self))
    }

    /// Makes a block with `make` if blocks are still low once it has its turn
    /// ([`Blocks::cut`] may have made one meanwhile); whether it did.
    fn make_ahead(&self, now: u64, completed: u64, make: impl FnOnce() -> Option<B>) -> bool {
        let _making = guard(&self.making);
        {
            let mut state = guard(&self.state);
            state.reclaim(completed);
            if !state.ahead_wanted() {
                return false;
            }
        }
        let Some(memory) = make() else {
            self.retry_at.store(now.saturating_add(RETRY_MS), Ordering::Relaxed);
            return false;
        };
        guard(&self.state).add(memory);
        self.count(MADE);
        self.count(AHEAD);
        true
    }

    /// Frees the pieces whose submission finished, and lets go of the empty
    /// blocks past `keep` (unless a thread has the state: the next ask does
    /// the first). The blocks' memory, to be dropped with no lock held.
    pub(super) fn sweep(&self, completed: u64, keep: usize) -> Vec<B> {
        let Ok(mut state) = self.state.try_lock() else {
            return Vec::new();
        };
        state.reclaim(completed);
        state.spares = keep;
        state.trim(keep)
    }

    /// Lets go of every empty block (after the pieces that can be freed are),
    /// if the state is not in use: the bytes and the memory.
    pub(super) fn free_spares(&self, completed: u64) -> (u64, Vec<B>) {
        let Ok(mut state) = self.state.try_lock() else {
            return (0, Vec::new());
        };
        state.reclaim(completed);
        let gone = state.trim(0);
        (gone.len() as u64 * BLOCK, gone)
    }

    pub(super) fn census(&self) -> Census {
        let state = guard(&self.state);
        Census {
            blocks: state.blocks.iter().flatten().count() as u64,
            free: state.blocks.iter().flatten().map(|b| b.room).sum(),
            leased: state.leased,
            waiting: state.waiting_bytes,
            stats: std::array::from_fn(|i| self.stats[i].load(Ordering::Relaxed)),
        }
    }
}

/// How many empty blocks to keep: none while the system's commit is short or
/// an allocation just failed, one under the system's pressure, else [`SPARE`],
/// or [`SPARE_KEPT`] while memory is to be kept ([`crate::host::keep_freed`]).
fn spares_for(critical: bool, pressure: bool, kept: bool) -> usize {
    if critical {
        0
    } else if pressure {
        1
    } else if kept {
        SPARE_KEPT
    } else {
        SPARE
    }
}

/// The text of the log's line about the blocks (every five seconds).
/// `one_by_one` is how many upload buffers any caller made one by one since
/// the start ([`crate::host::MADE`]).
pub(super) fn line_for(c: &Census, one_by_one: u64) -> String {
    let mb = |bytes: u64| bytes >> 20;
    format!(
        "upload memory cut from blocks (VICTORY_UPLOAD_BLOCKS=0: one buffer each): {} blocks ({} MB), {} MB of them free, \
         {} MB in use, {} MB given back and waiting for the card; since the start {} blocks made ({} of them ahead of need), \
         {} ranges served from blocks ({} MB); made one by one instead: {} too large for a block, {} for want of a block \
         (the system refused one); {one_by_one} upload buffers made one by one since the start by any caller",
        c.blocks,
        mb(c.blocks * BLOCK),
        mb(c.free),
        mb(c.leased),
        mb(c.waiting),
        c.stats[MADE],
        c.stats[AHEAD],
        c.stats[SERVED],
        mb(c.stats[SERVED_BYTES]),
        c.stats[TOO_BIG],
        c.stats[NO_BLOCK],
    )
}

/// A block's memory: the upload buffer and where it is mapped for good.
#[derive(Clone)]
struct Mapped {
    buffer: ID3D12Resource,
    data: usize,
}

/// The blocks of the process.
static BLOCKS: Blocks<Mapped> = Blocks::new();

/// A range of a block of upload memory, a multiple of [`ALIGN`] long, that the
/// holder writes with the CPU and the card reads. Given back when this is
/// dropped, and used again once the submissions in the air at that moment
/// have finished ([`Blocks::give`]); the holder drops it when the list that
/// names it is reset or let go, which the host does after the list's last
/// submission was waited for.
///
/// The contents are what the last holder left, not zeros: the holder writes
/// what it reads.
pub(crate) struct Lease {
    buffer: ID3D12Resource,
    offset: u64,
    data: usize,
    len: u64,
    piece: Option<Piece>,
}

impl Lease {
    /// The block's buffer (a copy of the reference): the range lies at
    /// [`Lease::offset`] in it.
    pub(crate) fn buffer(&self) -> &ID3D12Resource {
        &self.buffer
    }

    /// Where the range starts in [`Lease::buffer`]: a multiple of [`ALIGN`].
    pub(crate) fn offset(&self) -> u64 {
        self.offset
    }

    /// The CPU's pointer to the range's first byte.
    pub(crate) fn data(&self) -> *mut u8 {
        self.data as *mut u8
    }

    /// The bytes of the range (the request rounded up to [`ALIGN`]).
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// Gives the range back as a drop does, but with the numbers of the
    /// submission that read it (`stamp`) and of the newest that is known to
    /// have finished (`completed`) told, instead of the host's.
    fn give_back(mut self, stamp: u64, completed: u64) {
        if let Some(piece) = self.piece.take() {
            BLOCKS.give(piece, stamp, completed);
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(piece) = self.piece.take() {
            // The newest submission begun may read it, if the holder was let
            // go in the air; it is used again once that one has finished.
            let (started, finished) = crate::host::submissions();
            BLOCKS.give(piece, started, finished);
        }
    }
}

/// A range of `len` bytes of upload memory cut from a block of `device`'s, or
/// `None` where the caller makes an upload buffer of its own as before: the
/// switch is off, `len` is longer than a quarter of a block, or the system
/// refused a block a moment ago.
pub(crate) fn lease(device: &ID3D12Device, len: u64) -> Option<Lease> {
    lease_after(device, len, crate::host::submissions().1)
}

/// [`lease`] with the newest submission known to have finished told.
fn lease_after(device: &ID3D12Device, len: u64, completed: u64) -> Option<Lease> {
    if !on() {
        return None;
    }
    match BLOCKS.cut(len, ALIGN, completed, crate::host::now_ms(), || make_block(device)) {
        Cut::Piece(piece, memory, low) => {
            if low {
                make_ahead(device);
            }
            Some(Lease {
                data: memory.data + piece.start as usize,
                offset: piece.start,
                len: piece.len,
                buffer: memory.buffer,
                piece: Some(piece),
            })
        }
        Cut::TooBig | Cut::NoBlock => None,
    }
}

/// A block: an upload buffer of [`BLOCK`] bytes, resident and mapped (the
/// card's address space) when this returns, and mapped for the CPU for good.
/// What each upload buffer was made to wait for, once for the whole block.
/// `None`: the system refused it.
fn make_block(device: &ID3D12Device) -> Option<Mapped> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: BLOCK,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let make = || -> windows::core::Result<Mapped> {
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer, with out
        // pointers of ours.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                crate::host::not_resident(),
                &desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut buffer,
            )?;
            let buffer = buffer.ok_or_else(windows::core::Error::empty)?;
            crate::host::resident(device, &buffer)?;
            crate::host::mapped(device)?;
            buffer.Map(0, None, Some(&mut data))?;
            Ok(Mapped { buffer, data: data as usize })
        }
    };
    let mut made = make();
    // Refused for want of memory, it is asked again once after the spares no
    // list holds are freed, as `Host::try_upload_buffer` does.
    if let Err(e) = &made
        && e.code() == windows::Win32::Foundation::E_OUTOFMEMORY
        && crate::host::free_spares() > 0
    {
        made = make();
    }
    match made {
        Ok(block) => {
            crate::procmem::tracked(Some(&block.buffer), crate::procmem::Held::Upload, BLOCK);
            crate::host::name(&block.buffer, || "upload block".into());
            #[cfg(feature = "diagnostics")]
            crate::book::made(&block.buffer, || "an upload block".into());
            let blocks = BLOCKS.census().blocks + 1;
            tracing::info!(
                blocks,
                "a block of {} MB of upload memory made for lists (VICTORY_UPLOAD_BLOCKS=0: one buffer each): {blocks} blocks now ({} MB)",
                BLOCK >> 20,
                (blocks * BLOCK) >> 20
            );
            Some(block)
        }
        Err(e) => {
            crate::residency::allocation_error(&e);
            tracing::warn!(error = %e, "no block of upload memory for lists: their buffers are made one by one for a moment");
            None
        }
    }
}

/// Makes the next block on a thread of its own, if the blocks are low.
fn make_ahead(device: &ID3D12Device) {
    let Some(ahead) = BLOCKS.begin_ahead(crate::host::now_ms()) else {
        return;
    };
    let device = device.clone();
    // (If the thread cannot be made, the closure and the right in it go.)
    let _ = std::thread::Builder::new().name("upload-blocks-ahead".into()).spawn(move || {
        ahead.make(crate::host::now_ms(), crate::host::submissions().1, || make_block(&device));
    });
}

/// From [`super::room`], once a second: the pieces whose submission finished
/// are free, and the empty blocks past the number kept go, by the PC's
/// pressure (the old limit of the spare chunks: 128 MB, 1 GiB while there is
/// room).
pub(super) fn sweep(pressure: bool) {
    let kept = crate::host::keep_freed() && !crate::residency::limited_host_ram();
    let keep = spares_for(crate::residency::critical_commit(), pressure, kept);
    // (Dropped here, with no lock held.)
    drop(BLOCKS.sweep(crate::host::submissions().1, keep));
}

/// Lets go of every empty block, for a retry after `E_OUTOFMEMORY`; the bytes
/// freed ([`crate::host::free_spares`]).
pub(crate) fn free_spares() -> u64 {
    let (bytes, gone) = BLOCKS.free_spares(crate::host::submissions().1);
    drop(gone);
    bytes
}

/// For tests: the bytes of ranges handed out now, and of those given back that
/// wait for the card.
#[cfg(test)]
pub(crate) fn in_use() -> [u64; 2] {
    let census = BLOCKS.census();
    [census.leased, census.waiting]
}

/// The log's line about the blocks (every five seconds).
pub(crate) fn line() -> String {
    line_for(&BLOCKS.census(), crate::host::MADE[0].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    const MIB: u64 = 1 << 20;
    const KIB: u64 = 1 << 10;

    fn blocks() -> Blocks<u32> {
        Blocks::new()
    }

    /// A maker of blocks that numbers them from 1 and counts what it made.
    struct Maker(AtomicU32);

    impl Maker {
        fn new() -> Maker {
            Maker(AtomicU32::new(0))
        }

        fn made(&self) -> u32 {
            self.0.load(Ordering::Relaxed)
        }

        fn make(&self) -> Option<u32> {
            Some(self.0.fetch_add(1, Ordering::Relaxed) + 1)
        }
    }

    fn piece<B: std::fmt::Debug>(cut: Cut<B>) -> (Piece, B, bool) {
        match cut {
            Cut::Piece(piece, block, low) => (piece, block, low),
            other => panic!("no piece: {other:?}"),
        }
    }

    /// Cuts `len` bytes at the usual alignment, the card having finished
    /// everything up to `completed`.
    fn cut(blocks: &Blocks<u32>, maker: &Maker, len: u64, completed: u64) -> (Piece, u32, bool) {
        piece(blocks.cut(len, ALIGN, completed, 0, || maker.make()))
    }

    /// Many pieces take one block, made once, with their pieces side by side
    /// from its start, each at a multiple of the alignment.
    #[test]
    fn many_pieces_are_cut_from_one_block_that_is_made_once() {
        let blocks = blocks();
        let maker = Maker::new();
        let mut at = 0;
        for _ in 0..100 {
            let (piece, block, _) = cut(&blocks, &maker, 512 * KIB, 0);
            assert_eq!((piece.block, piece.start, piece.len, block), (0, at, 512 * KIB, 1));
            at += 512 * KIB;
        }
        assert_eq!(maker.made(), 1);
        assert_eq!(blocks.census().leased, 100 * 512 * KIB);
        // Fifty MB are in the block; the 129th half-megabyte does not fit.
        for _ in 0..28 {
            cut(&blocks, &maker, 512 * KIB, 0);
        }
        assert_eq!(maker.made(), 1);
        let (next, block, _) = cut(&blocks, &maker, 512 * KIB, 0);
        assert_eq!((maker.made(), block, next.block), (2, 2, 1));
        assert_eq!((blocks.stat(MADE), blocks.stat(SERVED)), (2, 129));
        assert_eq!(blocks.stat(SERVED_BYTES), 129 * 512 * KIB);
    }

    /// A piece is a multiple of the alignment long and starts at one, however
    /// small the request.
    #[test]
    fn pieces_start_at_multiples_of_the_alignment_and_are_rounded_up() {
        let blocks = blocks();
        let maker = Maker::new();
        let (a, ..) = cut(&blocks, &maker, 1, 0);
        let (b, ..) = cut(&blocks, &maker, 513, 0);
        let (c, ..) = cut(&blocks, &maker, 256, 0);
        assert_eq!((a.start, a.len), (0, 512));
        assert_eq!((b.start, b.len), (512, 1024));
        assert_eq!((c.start, c.len), (1536, 512));
        let (aligned, ..) = piece(blocks.cut(MIB, 64 * KIB, 0, 0, || maker.make()));
        assert_eq!(aligned.start % (64 * KIB), 0);
    }

    /// No two pieces that are both held overlap, however many are given back
    /// and cut again, with the card finishing submissions as it goes and some
    /// pieces given back while their submission is still in the air.
    #[test]
    fn pieces_never_overlap_while_both_are_held_and_lie_in_their_block() {
        let blocks = blocks();
        let maker = Maker::new();
        let mut seed = 0x2545_f491_u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };
        // Held pieces; those given back and not yet free are not in the list.
        let mut live: Vec<Piece> = Vec::new();
        let mut waiting: Vec<(u64, Piece)> = Vec::new();
        let (mut started, mut completed) = (0u64, 0u64);
        for step in 0..6000 {
            if next() % 4 == 0 {
                started += 1;
            }
            // The card finishes one at a time.
            if completed < started && next() % 3 == 0 {
                completed += 1;
            }
            // What the card finished is free for the cut that follows.
            waiting.retain(|(stamp, _)| *stamp > completed);
            let len = (1 + next() % 40) * 64 * KIB + next() % 3 * 100;
            let (piece, ..) = cut(&blocks, &maker, len, completed);
            assert_eq!(piece.start % ALIGN, 0, "{piece:?}");
            assert_eq!(piece.len, len.next_multiple_of(ALIGN));
            assert!(piece.start + piece.len <= BLOCK, "{piece:?}");
            for other in live.iter().chain(waiting.iter().map(|(_, p)| p)) {
                let apart = other.block != piece.block
                    || other.start + other.len <= piece.start
                    || piece.start + piece.len <= other.start;
                assert!(apart, "{piece:?} overlaps {other:?} at step {step}");
            }
            live.push(piece);
            if next() % 3 == 0 && !live.is_empty() {
                let gone = live.swap_remove((next() % live.len() as u64) as usize);
                blocks.give(gone, started, completed);
                if started > completed {
                    waiting.push((started, gone));
                }
            }
        }
        let census = blocks.census();
        assert_eq!(census.leased, live.iter().map(|p| p.len).sum::<u64>());
        assert_eq!(census.waiting, waiting.iter().map(|(_, p)| p.len).sum::<u64>());
    }

    /// A piece given back while the submission that may read it is in the air
    /// is not cut again before that submission has finished, and is after.
    #[test]
    fn a_piece_is_used_again_only_once_its_submission_has_finished() {
        let blocks = blocks();
        let maker = Maker::new();
        let quarter = BLOCK / 4;
        let pieces: Vec<Piece> = (0..4).map(|_| cut(&blocks, &maker, quarter, 0).0).collect();
        assert_eq!(maker.made(), 1);
        // The card has finished submission 6; the one that read the first piece is the 7th.
        blocks.give(pieces[0], 7, 6);
        assert_eq!(blocks.census().waiting, quarter);
        let (second_block, block, _) = cut(&blocks, &maker, quarter, 6);
        assert_eq!((maker.made(), block, second_block.block), (2, 2, 1), "still waiting: a second block");
        // Finished.
        let (again, ..) = cut(&blocks, &maker, quarter, 7);
        assert_eq!((again.block, again.start, maker.made()), (pieces[0].block, pieces[0].start, 2));
        assert_eq!(blocks.census().waiting, 0);
    }

    /// A piece whose submission has finished when it is given back is free at
    /// once, and the card's progress is remembered, not asked for each time.
    #[test]
    fn a_piece_given_back_after_its_submission_finished_is_free_at_once() {
        let blocks = blocks();
        let maker = Maker::new();
        let half = BLOCK / 4;
        let pieces: Vec<Piece> = (0..4).map(|_| cut(&blocks, &maker, half, 0).0).collect();
        blocks.give(pieces[1], 3, 3);
        assert_eq!(blocks.census().waiting, 0);
        let (again, ..) = cut(&blocks, &maker, half, 3);
        assert_eq!((again.block, again.start, maker.made()), (pieces[1].block, pieces[1].start, 1));
        // Told once that 9 finished, a piece that waited for 8 is free without the ask saying so again.
        blocks.give(pieces[2], 8, 9);
        let (again, ..) = cut(&blocks, &maker, half, 0);
        assert_eq!((again.start, maker.made()), (pieces[2].start, 1));
    }

    /// What is longer than a quarter of a block, or nothing, is not cut and no
    /// block is made for it.
    #[test]
    fn a_request_too_large_for_a_block_is_not_cut() {
        let blocks = blocks();
        let maker = Maker::new();
        for len in [MOST_PIECE + ALIGN, BLOCK / 2, BLOCK, BLOCK + 1, 0] {
            assert!(matches!(blocks.cut(len, ALIGN, 0, 0, || maker.make()), Cut::TooBig), "{len}");
        }
        assert_eq!((maker.made(), blocks.stat(TOO_BIG), blocks.census().leased), (0, 5, 0));
        piece(blocks.cut(MOST_PIECE, ALIGN, 0, 0, || maker.make()));
        assert_eq!(maker.made(), 1);
    }

    /// The pieces are cut from the block with the least room that has a place:
    /// the others drain and can be let go.
    #[test]
    fn the_fullest_block_with_room_is_used_first() {
        let blocks = blocks();
        let maker = Maker::new();
        let quarter = BLOCK / 4;
        let first: Vec<Piece> = (0..4).map(|_| cut(&blocks, &maker, quarter, 0).0).collect();
        let second: Vec<Piece> = (0..4).map(|_| cut(&blocks, &maker, quarter, 0).0).collect();
        assert_eq!(maker.made(), 2);
        // Room in both: 16 MiB in the first, 32 MiB in the second.
        blocks.give(first[0], 0, 0);
        blocks.give(second[0], 0, 0);
        blocks.give(second[1], 0, 0);
        let (next, ..) = cut(&blocks, &maker, MIB, 0);
        assert_eq!((next.block, next.start), (first[0].block, first[0].start));
    }

    /// Empty blocks stay up to the number asked for; a block with a piece in
    /// it, or one given back that waits for the card, never goes; the memory
    /// let go is handed back to be dropped outside the lock.
    #[test]
    fn empty_blocks_are_kept_up_to_the_spares_and_the_rest_go() {
        let blocks = blocks();
        let maker = Maker::new();
        let pieces: Vec<Piece> = (0..8).map(|_| cut(&blocks, &maker, MOST_PIECE, 0).0).collect();
        assert_eq!((maker.made(), blocks.census().blocks), (2, 2));
        let more: Vec<Piece> = (0..8).map(|_| cut(&blocks, &maker, MOST_PIECE, 0).0).collect();
        assert_eq!(maker.made(), 4);
        // Seven of the first eight and every other back: three blocks are empty (one piece of
        // the fourth stays, one waits for the card).
        for piece in &pieces[..7] {
            blocks.give(*piece, 0, 0);
        }
        for piece in &more[..8] {
            blocks.give(*piece, 0, 0);
        }
        blocks.give(pieces[7], 5, 0);
        // Two kept: of the three empty blocks, one goes. The block whose piece waits for the
        // card is not empty.
        let freed = blocks.sweep(0, 2);
        assert_eq!(freed.len(), 1);
        assert_eq!(blocks.census().blocks, 3);
        drop(freed);
        // None kept: the two empty ones go, the one with a waiting piece stays.
        assert_eq!(blocks.sweep(0, 0).len(), 2);
        assert_eq!(blocks.census().blocks, 1);
        // The card finishes submission 5: the piece is free, the block is empty, and goes with none kept.
        assert_eq!(blocks.sweep(5, 0).len(), 1);
        assert_eq!(blocks.census().blocks, 0);
        // Everything let go gave its bytes.
        let (bytes, gone) = blocks.free_spares(5);
        assert_eq!((bytes, gone.len()), (0, 0));
    }

    /// Every empty block is let go for a retry after `E_OUTOFMEMORY`, with its
    /// bytes counted, and one with a piece in it stays.
    #[test]
    fn every_empty_block_can_be_let_go_at_once() {
        let blocks = blocks();
        let maker = Maker::new();
        let held = cut(&blocks, &maker, MOST_PIECE, 0).0;
        let spare: Vec<Piece> = (0..8).map(|_| cut(&blocks, &maker, MOST_PIECE, 0).0).collect();
        assert_eq!(maker.made(), 3);
        for piece in &spare {
            blocks.give(*piece, 0, 0);
        }
        let (bytes, gone) = blocks.free_spares(0);
        assert_eq!((bytes, gone.len()), (2 * BLOCK, 2));
        assert_eq!(blocks.census().blocks, 1);
        blocks.give(held, 0, 0);
        assert_eq!(blocks.free_spares(0).0, BLOCK);
    }

    /// Threads that all find no place make one block between them, and each
    /// gets its own piece of it.
    #[test]
    fn threads_that_miss_together_make_one_block() {
        let blocks = Arc::new(blocks());
        let made = Arc::new(AtomicU32::new(0));
        let start = Arc::new(std::sync::Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (blocks, made, start) = (blocks.clone(), made.clone(), start.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let cut = blocks.cut(4 * MIB, ALIGN, 0, 0, || {
                        std::thread::sleep(std::time::Duration::from_millis(40));
                        Some(made.fetch_add(1, Ordering::Relaxed) + 1)
                    });
                    piece(cut).0
                })
            })
            .collect();
        let mut pieces: Vec<Piece> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(made.load(Ordering::Relaxed), 1, "one miss, one block");
        pieces.sort_by_key(|p| p.start);
        for pair in pieces.windows(2) {
            assert!(pair[0].start + pair[0].len <= pair[1].start, "{pair:?}");
        }
        assert_eq!(blocks.stat(MADE), 1);
    }

    /// The block is made with the state unlocked and by one thread at a time:
    /// another thread that gives a piece back, or sweeps, is not held up.
    #[test]
    fn a_block_is_made_with_the_state_unlocked() {
        let blocks = blocks();
        let (first, ..) = piece(blocks.cut(MOST_PIECE, ALIGN, 0, 0, || Some(1)));
        for _ in 0..3 {
            piece(blocks.cut(MOST_PIECE, ALIGN, 0, 0, || Some(1)));
        }
        let mut checked = false;
        let cut = blocks.cut(MOST_PIECE, ALIGN, 0, 0, || {
            checked = true;
            // A thread that gives a piece back takes the state's lock: it must be free.
            assert!(blocks.state.try_lock().is_ok(), "the state is locked while a block is made");
            // Nobody else makes a block at the same time.
            assert!(blocks.making.try_lock().is_err(), "the makers' lock is not held while a block is made");
            blocks.give(first, 0, 0);
            drop(blocks.sweep(0, 2));
            Some(2)
        });
        assert!(checked);
        piece(cut);
    }

    /// A block the system refused is not asked for again at once: each request
    /// meanwhile is made one by one, and one is asked for again after the wait.
    #[test]
    fn a_refused_block_is_not_asked_for_again_for_half_a_second() {
        let blocks = blocks();
        let asked = AtomicU32::new(0);
        let refuse = || {
            asked.fetch_add(1, Ordering::Relaxed);
            None::<u32>
        };
        assert!(matches!(blocks.cut(MIB, ALIGN, 0, 1000, refuse), Cut::NoBlock));
        assert!(matches!(blocks.cut(MIB, ALIGN, 0, 1000 + RETRY_MS - 1, refuse), Cut::NoBlock));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        piece(blocks.cut(MIB, ALIGN, 0, 1000 + RETRY_MS, || Some(7)));
        assert_eq!((blocks.stat(NO_BLOCK), blocks.stat(MADE)), (2, 1));
        // Nothing is held for a piece that was not cut.
        assert_eq!(blocks.census().leased, MIB);
    }

    /// A block is made ahead only once none is empty and little is free, by
    /// one thread at a time, and not in the wait after a refusal.
    #[test]
    fn a_block_is_made_ahead_only_when_the_blocks_are_nearly_full() {
        let blocks = blocks();
        let maker = Maker::new();
        let (_, _, low) = cut(&blocks, &maker, MOST_PIECE, 0);
        assert!(!low, "most of the block is free");
        assert!(blocks.begin_ahead(0).is_none());
        // Three more pieces take all but 1 MiB: low now.
        cut(&blocks, &maker, MOST_PIECE, 0);
        cut(&blocks, &maker, MOST_PIECE, 0);
        let (_, _, low) = cut(&blocks, &maker, MOST_PIECE - MIB, 0);
        assert!(low);
        {
            let ahead = blocks.begin_ahead(0).expect("blocks are low");
            assert!(blocks.begin_ahead(0).is_none(), "one thread makes a block ahead at a time");
            assert!(ahead.make(0, 0, || maker.make()));
        }
        assert_eq!((maker.made(), blocks.stat(AHEAD)), (2, 1));
        // An empty block is the spare: not low any more, and a third is not made.
        assert!(blocks.begin_ahead(0).is_none());
        // The next piece takes the fullest block, not the spare.
        let (next, _, low) = cut(&blocks, &maker, MIB, 0);
        assert_eq!((maker.made(), next.block, low), (2, 0, false));
        // The spare is taken: nothing is empty and blocks are low again.
        for _ in 0..3 {
            cut(&blocks, &maker, MOST_PIECE, 0);
        }
        let (_, _, low) = cut(&blocks, &maker, MOST_PIECE - MIB, 0);
        assert!(low);
        // A block ahead that another thread made while this one waited its turn is not made again.
        {
            let ahead = blocks.begin_ahead(0).expect("blocks are low");
            assert!(blocks.make_ahead(0, 0, || maker.make()));
            assert!(!ahead.make(0, 0, || maker.make()), "no longer low");
        }
        assert_eq!(maker.made(), 3);
        // The right ends with the thread: a refused block ahead waits half a second too.
        for _ in 0..4 {
            cut(&blocks, &maker, MOST_PIECE, 0);
        }
        {
            let ahead = blocks.begin_ahead(0).expect("the right was given up");
            assert!(!ahead.make(100, 0, || None));
        }
        assert!(blocks.begin_ahead(100 + RETRY_MS - 1).is_none());
        assert!(blocks.begin_ahead(100 + RETRY_MS).is_some());
    }

    /// No block is made ahead where no empty block is kept (the system's
    /// commit is short): it would go at once.
    #[test]
    fn no_block_is_made_ahead_where_no_spare_is_kept() {
        let blocks = blocks();
        let maker = Maker::new();
        for _ in 0..3 {
            cut(&blocks, &maker, MOST_PIECE, 0);
        }
        let (_, _, low) = cut(&blocks, &maker, MOST_PIECE - MIB, 0);
        assert!(low);
        drop(blocks.sweep(0, 0));
        assert!(blocks.begin_ahead(0).is_none());
    }

    #[test]
    fn the_switch_is_on_unless_it_says_zero() {
        assert!(asked(None));
        for on in ["1", "", "true", " 0", "00", "off"] {
            assert!(asked(Some(on)), "{on:?}");
        }
        assert!(!asked(Some("0")));
    }

    #[test]
    fn the_empty_blocks_kept_follow_the_memory() {
        assert_eq!(spares_for(true, true, true), 0);
        assert_eq!(spares_for(false, true, true), 1);
        assert_eq!(spares_for(false, false, false), SPARE);
        assert_eq!(spares_for(false, false, true), SPARE_KEPT);
        // The old limits, in bytes.
        assert_eq!(SPARE as u64 * BLOCK, 128 * MIB);
        assert_eq!(SPARE_KEPT as u64 * BLOCK, 1024 * MIB);
    }

    #[test]
    fn the_line_says_what_the_blocks_hold_and_did() {
        let census = Census { blocks: 3, free: 70 * MIB, leased: 100 * MIB, waiting: 22 * MIB, stats: [9, 4, 7000, 3000 * MIB, 6, 2] };
        assert_eq!(
            line_for(&census, 120),
            "upload memory cut from blocks (VICTORY_UPLOAD_BLOCKS=0: one buffer each): 3 blocks (192 MB), 70 MB of them free, \
             100 MB in use, 22 MB given back and waiting for the card; since the start 9 blocks made (4 of them ahead of need), \
             7000 ranges served from blocks (3000 MB); made one by one instead: 6 too large for a block, 2 for want of a block \
             (the system refused one); 120 upload buffers made one by one since the start by any caller"
        );
    }

    /// A queue, a fence and what a list needs, of the test's own, to read ranges
    /// of upload memory the way the card does.
    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        fence: ID3D12Fence,
        value: u64,
    }

    impl Rig {
        fn new(device: &ID3D12Device) -> Rig {
            // SAFETY: plain creation.
            unsafe {
                let queue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .expect("a queue");
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
                Rig { device: device.clone(), queue, fence, value: 0 }
            }
        }

        /// Copies each range (buffer, offset, bytes) to the start of `readback`,
        /// one after the other, on the queue; the number the fence will reach
        /// when the card has done it.
        fn copy_out(&mut self, readback: &ID3D12Resource, ranges: &[(ID3D12Resource, u64, u64)]) -> u64 {
            use windows::core::Interface;
            // SAFETY: a list of our own, closed before it runs; the buffers it names are
            // kept by the caller until the fence has reached the value this returns.
            unsafe {
                let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
                let list: ID3D12GraphicsCommandList =
                    self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
                let mut at = 0;
                for (buffer, offset, bytes) in ranges {
                    list.CopyBufferRegion(readback, at, buffer, *offset, *bytes);
                    at += bytes;
                }
                list.Close().expect("a closed list");
                self.queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
                self.value += 1;
                self.queue.Signal(&self.fence, self.value).expect("a signal");
                // (The allocator and list may go: the fence is waited for before the next list.)
                std::mem::forget(allocator);
                self.value
            }
        }

        /// Waits until the card has reached `value`, and says what it reached.
        fn wait(&self, value: u64) -> u64 {
            let started = std::time::Instant::now();
            // SAFETY: a plain query of a fence of ours.
            while unsafe { self.fence.GetCompletedValue() } < value {
                assert!(started.elapsed() < std::time::Duration::from_secs(30), "the card did not finish");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // SAFETY: as above.
            assert!(unsafe { self.device.GetDeviceRemovedReason() }.is_ok(), "the device is still there");
            // SAFETY: as above.
            unsafe { self.fence.GetCompletedValue() }
        }
    }

    /// A read-back buffer of `bytes` bytes.
    fn readback_buffer(device: &ID3D12Device, bytes: u64) -> ID3D12Resource {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation with an out pointer of ours.
        unsafe {
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: bytes,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
                .expect("a read-back buffer");
        }
        made.expect("a read-back buffer")
    }

    /// The byte `j` of range number `index` holds in a round with `seed`.
    fn pattern(index: usize, j: u64, seed: u8) -> u8 {
        (index as u8).wrapping_mul(31).wrapping_add((j as u8).wrapping_mul(7)).wrapping_add(seed)
    }

    /// Writes the pattern into every byte of the lease through the CPU's pointer.
    fn fill(lease: &Lease, index: usize, seed: u8) {
        // SAFETY: the lease's range is ours alone and mapped for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts_mut(lease.data(), lease.len() as usize) };
        for (j, byte) in bytes.iter_mut().enumerate() {
            *byte = pattern(index, j as u64, seed);
        }
    }

    /// Whether `readback` holds, one range after the other, what `fill` wrote
    /// with `seed` in each of `leases`.
    fn card_read_what_was_written(readback: &ID3D12Resource, leases: &[Lease], seed: u8) -> bool {
        let total: u64 = leases.iter().map(Lease::len).sum();
        let mut mapped = std::ptr::null_mut();
        // SAFETY: a read-back buffer the card is done with; read for `total` bytes.
        let seen = unsafe {
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: total as usize }), Some(&raw mut mapped)).expect("a mapping");
            std::slice::from_raw_parts(mapped.cast::<u8>(), total as usize)
        };
        let mut at = 0usize;
        let mut same = true;
        for (index, lease) in leases.iter().enumerate() {
            for j in 0..lease.len() {
                same &= seen[at + j as usize] == pattern(index, j, seed);
            }
            at += lease.len() as usize;
        }
        // SAFETY: as above.
        unsafe { readback.Unmap(0, Some(&D3D12_RANGE::default())) };
        same
    }

    /// Whether the ranges `a` and `b` (buffer, offset, bytes) overlap.
    fn overlap(a: (usize, u64, u64), b: (usize, u64, u64)) -> bool {
        a.0 == b.0 && a.1 < b.1 + b.2 && b.1 < a.1 + a.2
    }

    /// On the adapter: hundreds of ranges of upload memory are cut from one block
    /// that is made resident and mapped once (not once for each); the card reads
    /// through a copy what the CPU wrote into every one of them; they are given
    /// back once the card has finished with them, and used again, with other
    /// bytes, without a block being made, and the card reads those too; one given
    /// back while the card has not finished the submission that reads it is not
    /// used again until it has. Needs a card; the tests of this module that use
    /// one share the blocks of the process, so run them one at a time:
    /// `cargo test -p scarturtlett-gpu --lib -- --ignored --test-threads=1 pool::upload`.
    #[test]
    #[ignore = "needs a card: makes 64 to 128 MB of the PC's memory"]
    fn a_block_of_upload_memory_is_made_resident_once_and_the_card_reads_what_the_cpu_wrote() {
        let Some(device) = super::super::pc::tests::test_device() else { return };
        let mut rig = Rig::new(&device);
        // 300 ranges of 4 KiB to 250 KiB, some 38 MB: one block.
        let lens: Vec<u64> = (0..300u64).map(|i| 4096 + (i * 7919 % 61) * 4096 + (i % 3) * 100).collect();
        let total: u64 = lens.iter().map(|l| l.next_multiple_of(ALIGN)).sum();
        let readback = readback_buffer(&device, total);
        let before = crate::host::residency_calls();
        let census = BLOCKS.census();

        // Round one: cut, written by the CPU, read by the card.
        let leases: Vec<Lease> = lens.iter().map(|&len| lease_after(&device, len, 0).expect("a range of a block")).collect();
        for (index, lease) in leases.iter().enumerate() {
            assert_eq!(lease.offset() % ALIGN, 0);
            assert_eq!(lease.len() % ALIGN, 0);
            fill(lease, index, 1);
        }
        let ranges: Vec<_> = leases.iter().map(|l| (l.buffer().clone(), l.offset(), l.len())).collect();
        let v1 = rig.copy_out(&readback, &ranges);
        rig.wait(v1);
        assert!(card_read_what_was_written(&readback, &leases, 1), "what the card read is not what the CPU wrote");

        // Resident and mapped once for each block (one made ahead of need may be between its
        // counts and its book), never for each range.
        let made_one = BLOCKS.census().stats[MADE] - census.stats[MADE];
        let after = crate::host::residency_calls();
        if crate::host::waits_for_residency() {
            let (resident, mapped) = (after[0] - before[0], after[1] - before[1]);
            assert!((made_one..=made_one + 1).contains(&resident), "{resident} made resident for {made_one} blocks");
            assert!((made_one..=made_one + 1).contains(&mapped), "{mapped} waited for until mapped for {made_one} blocks");
            assert!(made_one <= 2, "{made_one} blocks for 38 MB");
        }
        // No two ranges overlap.
        let mut spans: Vec<_> = ranges.iter().map(|(b, o, l)| (windows::core::Interface::as_raw(b) as usize, *o, *l)).collect();
        spans.sort_unstable();
        for pair in spans.windows(2) {
            assert!(!overlap(pair[0], pair[1]), "{pair:?}");
        }

        // The card has finished submission v1: the ranges are given back with that told, and
        // are free at once.
        let completed = rig.wait(v1);
        for lease in leases {
            lease.give_back(v1, completed);
        }
        assert_eq!(BLOCKS.census().waiting, 0);

        // Round two: the same sizes, used again from the same blocks with other bytes.
        let blocks_made = BLOCKS.census().stats[MADE];
        let leases: Vec<Lease> = lens.iter().map(|&len| lease_after(&device, len, completed).expect("a range")).collect();
        assert_eq!(BLOCKS.census().stats[MADE], blocks_made, "a block was made for ranges that were free");
        for (index, lease) in leases.iter().enumerate() {
            fill(lease, index, 2);
        }
        let ranges: Vec<_> = leases.iter().map(|l| (l.buffer().clone(), l.offset(), l.len())).collect();
        let v2 = rig.copy_out(&readback, &ranges);
        let completed = rig.wait(v2);
        assert!(card_read_what_was_written(&readback, &leases, 2), "what the card read of used places is not what the CPU wrote");

        // Round three: given back with a submission the card has not finished (v2 + 1, never run):
        // they wait, and no range cut meanwhile touches them.
        let stamp = v2 + 1;
        let waiting: Vec<_> = leases.iter().map(|l| (windows::core::Interface::as_raw(l.buffer()) as usize, l.offset(), l.len())).collect();
        for lease in leases {
            lease.give_back(stamp, completed);
        }
        assert_eq!(BLOCKS.census().waiting, total);
        let held: Vec<Lease> = (0..40).map(|_| lease_after(&device, 64 << 10, completed).expect("a range")).collect();
        for lease in &held {
            let span = (windows::core::Interface::as_raw(lease.buffer()) as usize, lease.offset(), lease.len());
            assert!(waiting.iter().all(|w| !overlap(*w, span)), "{span:?} lies where the card has not finished reading");
        }
        // The card gets to the submission: those ranges are free, and the lowest place is used first.
        let held_ends: Vec<_> = held.iter().map(|l| (windows::core::Interface::as_raw(l.buffer()) as usize, l.offset())).collect();
        drop(held);
        let again = lease_after(&device, 64 << 10, stamp).expect("a range");
        assert_eq!(BLOCKS.census().waiting, 0);
        let there = (windows::core::Interface::as_raw(again.buffer()) as usize, again.offset(), again.len());
        assert!(
            waiting.iter().any(|w| overlap(*w, there)) || held_ends.iter().any(|h| h.0 == there.0 && h.1 == there.1),
            "{there:?} is neither where the ranges that waited lay nor where the free ones were"
        );
        drop(again);
        // Nothing is held: the blocks beyond none kept go (the process's blocks are shared with
        // the other tests, which find the memory made again).
        drop(BLOCKS.sweep(stamp, 0));
    }

    /// On the adapter, for the cost of it (nothing asserted about time): what
    /// making 600 upload buffers of 256 KiB takes one by one as `Host::
    /// upload_buffer` makes them (created not resident, made resident, mapped
    /// for the CPU), against cutting them from blocks. Read with `--nocapture`.
    #[test]
    #[ignore = "needs a card: makes about 300 MB of the PC's memory and prints times"]
    fn what_making_upload_buffers_one_by_one_costs_against_cutting_them_from_blocks() {
        let Some(device) = super::super::pc::tests::test_device() else { return };
        const N: usize = 600;
        const SIZE: u64 = 256 << 10;
        let timed = |each: &mut dyn FnMut()| {
            let mut times = Vec::with_capacity(N);
            for _ in 0..N {
                let started = std::time::Instant::now();
                each();
                times.push(started.elapsed());
            }
            let total: std::time::Duration = times.iter().sum();
            (total, times.iter().max().copied().unwrap_or_default())
        };
        let mut one_by_one = Vec::new();
        let resident_before = crate::host::residency_calls()[0];
        let (total, worst) = timed(&mut || {
            let mut buffer: Option<ID3D12Resource> = None;
            let mut data = std::ptr::null_mut();
            // SAFETY: plain creation and mapping, as `Host::make_upload_buffer` makes them.
            unsafe {
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
                        crate::host::not_resident(),
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: SIZE,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut buffer,
                    )
                    .expect("an upload buffer");
                let buffer = buffer.expect("a buffer");
                crate::host::resident(&device, &buffer).expect("resident");
                buffer.Map(0, None, Some(&mut data)).expect("a mapping");
                one_by_one.push(buffer);
            }
        });
        let resident_one = crate::host::residency_calls()[0] - resident_before;
        eprintln!("{N} upload buffers of 256 KiB one by one: {total:?} in all, {:?} each, the longest {worst:?}; {resident_one} made resident", total / N as u32);
        let census = BLOCKS.census();
        let resident_before = crate::host::residency_calls()[0];
        let mut cut = Vec::new();
        let (total_blocks, worst_blocks) = timed(&mut || {
            cut.push(lease_after(&device, SIZE, 0).expect("a range of a block"));
        });
        let made = BLOCKS.census().stats[MADE] - census.stats[MADE];
        let resident_blocks = crate::host::residency_calls()[0] - resident_before;
        eprintln!(
            "{N} ranges of 256 KiB cut from blocks: {total_blocks:?} in all, {:?} each, the longest {worst_blocks:?} (a block made inline); \
             {made} blocks made, {resident_blocks} made resident; {}",
            total_blocks / N as u32,
            line()
        );
        drop(cut);
        drop(BLOCKS.sweep(0, 0));
    }
}
