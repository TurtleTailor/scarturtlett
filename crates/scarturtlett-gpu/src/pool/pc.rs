//! Textures in the PC's memory, cut from blocks.
//!
//! While the card has no room, `VICTORY_TEXTURES_IN_PC=1` makes the host
//! copy of a texture the title fills in the PC's memory (`resource.rs`,
//! `textures_in_pc`). Each such texture was a committed resource in a custom
//! heap of its own, and each paid for its creation, for `MakeResident` and
//! for [`crate::host::mapped`] (a copy on a queue of its own, waited for)
//! synchronously on the thread that made it. In the one scene of 90 seconds
//! that was measured that was 43,428 textures and some 23 seconds of
//! creation, with sixteen frames of a quarter of a second or more; what the
//! change did to them is not measured yet (`docs/perf/log/`
//! `2026-12-02-pc-texture-blocks.md`).
//!
//! Here they are cut from blocks of 64 MiB of that same memory (a custom heap,
//! the PC's pool L0, no CPU access), made resident and mapped once for each
//! block, the way the card's textures are ([`super::texture`]), and with the
//! same allocator: [`Pool`]. What differs, and why:
//!
//! - **A block is made outside every lock the other threads use.** The card's
//!   pool makes a block with its lock held; here the pool is locked for a
//!   moment to take a piece, and a thread that finds no place makes the block
//!   with only [`Blocks::making`] held, which serialises the makers and nothing
//!   else: another thread that missed waits for that block and finds its place
//!   in it, so one miss makes one block. The threads that give pieces back
//!   (a texture is let go) and the one that sweeps never wait for a creation.
//!   The block is added and its first piece taken under one lock, so that no
//!   other thread takes the room it was made for.
//! - **One block is made ahead.** Once the blocks have no empty one and under a
//!   quarter of a block between them is free, a thread of its own makes the
//!   next block ([`Blocks::make_ahead`]), so that the thread that renders
//!   seldom makes one inline.
//! - **Nothing is cut at the end of a block and nothing is placed at 4 KiB.**
//!   Every texture lies at a multiple of 64 KiB, as `VICTORY_POOL_SMALL=0`
//!   does for the card (the reads past a small texture's piece that the card's
//!   pool keeps a guard for were seen only on textures at 4 KiB multiples).
//! - **No aliasing barrier.** A piece given back is used again only after
//!   [`super::REST`], and every texture is uploaded whole before anything
//!   reads it (`resource::fills`), so what a piece held before shows in no
//!   texel; and a texture in a block here lies in the PC's memory, which
//!   `host::in_pcs_memory` says (the heap's properties) and
//!   `host::may_alias` leaves without the barrier, as the runtime refuses it
//!   there ([`crate::host::may_alias_with`]).
//! - **The blocks are not the card's.** They are not in [`super::TEXTURES`],
//!   in the card's free room ([`super::texture_room`]), in the gate's terms or
//!   in the card's memory lines; a texture here counts the PC's bytes as a
//!   committed texture in the PC's memory does (`resource::HostTexture`), and
//!   the blocks keep spares of their own ([`SPARE`], [`sweep`]).
//!
//! **What stays held.** A block goes back to the system only when every texture
//! cut from it is gone. Where the textures that go are not the ones that lie
//! together (the replay of the churn below lets them go at random), each block
//! still holds some 300 pieces when the live bytes have fallen to half, and none
//! is empty. New pieces are cut from the first block (lowest in
//! the pool) with a place, so the blocks above take nothing new and drain as
//! their textures go, which takes several times the time a texture lives (and
//! never, while one texture in twenty outlives the scene). The fullest block
//! first held more in every replay of that churn (`the_churn_strands_blocks...`,
//! `docs/perf/log/2026-12-02-pc-block-waste.md`), so it is not used. Blocks of
//! less than 64 MiB (`VICTORY_PC_BLOCK_MB`, [`block`]) hold fewer pieces and
//! empty sooner. No texture is ever moved.
//!
//! Textures that do not fit a block's half, ones the host cannot place, and
//! all textures with `VICTORY_PC_TEXTURE_BLOCKS=0` or on a device without
//! resource heaps are committed one by one as before (`resource.rs`).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;

use super::{BLOCK, Grow, Memory, Piece, Pool, Ripe};

/// Empty blocks kept, at most: the block made ahead is one of them.
const SPARE: usize = 2;
/// A block is made ahead when no block is empty and less than this is free
/// (bytes, whatever the size of a block).
const LOW: u64 = BLOCK / 4;
/// The least a block may be made ([`block_for`]).
const MIN_BLOCK: u64 = 8 << 20;
/// Milliseconds after the system refused a block before another is asked for.
const RETRY_MS: u64 = 500;
/// What the pool does not do here: make a block itself ([`Blocks::cut`] makes
/// it, outside the pool's lock). Nor the fullest block first (`fullest`, off):
/// the first block with a place, lowest in the pool, takes a piece (see the
/// module's note on what stays held).
const NO_GROWTH: Ripe = Ripe { grow: Grow::No, ..Ripe::ALL };

/// Counters, in [`Blocks::stats`]: blocks made (all, and of them those made
/// ahead of need), textures cut and their bytes, textures that were too large,
/// asks that found no block and could make none, and placements the system
/// refused.
const MADE: usize = 0;
const AHEAD: usize = 1;
const PLACED: usize = 2;
const PLACED_BYTES: usize = 3;
const TOO_BIG: usize = 4;
const NO_BLOCK: usize = 5;
const REFUSED: usize = 6;
const STATS: usize = 7;

/// Whether the value of `VICTORY_PC_TEXTURE_BLOCKS` leaves the blocks on:
/// anything but "0".
fn asked(value: Option<&str>) -> bool {
    value != Some("0")
}

/// Whether textures made in the PC's memory ([`crate::resource::textures_in_pc`])
/// are cut from blocks of it (`VICTORY_PC_TEXTURE_BLOCKS`; on unless it is
/// `0`). With `0` each is a committed resource of its own in a custom heap, as
/// before this existed, and nothing here is used. Read once.
///
/// The switch exists to measure the change (the same scene with and without),
/// and does nothing while `VICTORY_TEXTURES_IN_PC` is not `1`.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| asked(std::env::var("VICTORY_PC_TEXTURE_BLOCKS").ok().as_deref()))
}

/// The bytes of a block that the value of `VICTORY_PC_BLOCK_MB` asks for: whole
/// mebibytes from 8 to 64 (more or less is cut to those); no number, or 0, is
/// the 64 of [`BLOCK`].
fn block_for(value: Option<&str>) -> u64 {
    match value.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(mb) if mb > 0 => (mb << 20).clamp(MIN_BLOCK, BLOCK),
        _ => BLOCK,
    }
}

/// The bytes of each block of the PC's memory (`VICTORY_PC_BLOCK_MB`, in MiB,
/// 8 to 64; 64 unless set; read once).
///
/// Textures are let go at random, and a block goes back to the system only
/// when every texture cut from it has: the fewer pieces a block holds, the
/// sooner it empties. In the replay of the measured churn
/// (`docs/perf/log/2026-12-02-pc-block-waste.md`) blocks of 16 MiB held 21%
/// less than blocks of 64 MiB 113 seconds after the textures alive had fallen
/// to half, 9% less after 75 seconds and the same in the first 37, and 3% less
/// where one texture in twenty outlives the scene. A block is made, made
/// resident and mapped once however small, so a smaller block is more of them,
/// and a texture of more than half a block is made one by one as before (the
/// largest texture cut is 32 MiB, down to 4 MiB): the title decides what that
/// costs. The switch exists to measure it, and `play` does not set it.
pub(super) fn block() -> u64 {
    static BLOCK_BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *BLOCK_BYTES.get_or_init(|| block_for(std::env::var("VICTORY_PC_BLOCK_MB").ok().as_deref()))
}

/// Whether a device whose resource heaps are of `tier` (the value of
/// `D3D12_RESOURCE_HEAP_TIER`) has what a block needs. A block holds textures
/// of one kind only (`ALLOW_ONLY_NON_RT_DS_TEXTURES`), which tier 1 allows as
/// well as tier 2; 0 is no support.
fn tier_allows(tier: i32) -> bool {
    tier >= D3D12_RESOURCE_HEAP_TIER_1.0
}

/// A block of the PC's memory: its heap, and its bytes ([`block`]: not the
/// card's [`BLOCK`] when `VICTORY_PC_BLOCK_MB` says less).
#[derive(Clone)]
pub(super) struct Heap(ID3D12Heap, u64);

impl Memory for Heap {
    fn bytes(&self) -> u64 {
        self.1
    }
}

/// What [`Blocks::cut`] gave.
#[derive(Debug)]
pub(super) enum Cut<B> {
    /// The piece, the block it lies in, and whether blocks are to be made
    /// ahead ([`Blocks::make_ahead`]).
    Piece(Piece, B, bool),
    /// Not for a block (it is longer than half of one, or empty).
    TooBig,
    /// No block has a place and none could be made (the system refused one a
    /// moment ago, or now).
    NoBlock,
}

/// The blocks of the PC's memory that textures are cut from, and what they
/// count.
pub(super) struct Blocks<B> {
    pool: Mutex<Pool<B>>,
    /// The bytes of a block made for this pool ([`block`]); a piece of more
    /// than half of it is not cut.
    block: u64,
    /// Where a piece is cut from ([`NO_GROWTH`]).
    placement: Ripe,
    /// Held by the thread that makes a block, while it makes it; never with
    /// the pool's lock (taken after it, never before it, if both are held).
    making: Mutex<()>,
    /// No block is asked for before this time (ms): one was refused.
    retry_at: AtomicU64,
    /// A thread is making a block ahead of need.
    ahead_running: AtomicBool,
    /// The bytes of the pieces textures hold now.
    held: AtomicU64,
    stats: [AtomicU64; STATS],
}

/// What the blocks hold and have done, for the log.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Census {
    pub blocks: u64,
    /// The bytes of each block.
    pub block: u64,
    pub free: u64,
    pub held: u64,
    pub resting: u64,
    pub given: u64,
    /// By how full the blocks are, a quarter of a block each (under a quarter,
    /// to a half, to three quarters, more): how many blocks, and the bytes
    /// they hold (pieces given back count until they have rested).
    pub fill: [[u64; 2]; 4],
    pub stats: [u64; STATS],
}

/// The right to make a block ahead of need ([`Blocks::begin_ahead`]): one
/// thread has it at a time, and gives it up when this is dropped.
pub(super) struct Ahead<'a, B>(&'a Blocks<B>);

impl<B: Clone + Memory> Ahead<'_, B> {
    /// [`Blocks::make_ahead`].
    pub(super) fn make(&self, now: u64, make: impl FnOnce() -> Option<B>) -> bool {
        self.0.make_ahead(now, make)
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

/// Whether no block is empty and the blocks have little room between them: the
/// next piece may well need a block of its own.
fn low<B>(pool: &Pool<B>) -> bool {
    let mut room = 0;
    for block in pool.blocks.iter().flatten() {
        if block.free.whole(block.usable) {
            return false;
        }
        room += block.room;
    }
    room < LOW
}

impl<B: Clone + Memory> Blocks<B> {
    /// Blocks of [`BLOCK`] bytes that keep as many empty ones as `spares`
    /// says (at most [`SPARE`]).
    #[cfg(test)]
    pub(super) const fn new(spares: &'static AtomicUsize) -> Blocks<B> {
        Blocks::sized(spares, BLOCK)
    }

    /// The same for blocks of `block` bytes.
    pub(super) const fn sized(spares: &'static AtomicUsize, block: u64) -> Blocks<B> {
        Blocks {
            pool: Mutex::new(Pool::with_spares(SPARE, spares)),
            block,
            placement: NO_GROWTH,
            making: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            ahead_running: AtomicBool::new(false),
            held: AtomicU64::new(0),
            stats: [const { AtomicU64::new(0) }; STATS],
        }
    }

    /// The same, cutting pieces the way `placement` says (the tests' other
    /// ways to place them).
    #[cfg(test)]
    fn with_placement(mut self, placement: Ripe) -> Blocks<B> {
        self.placement = placement;
        self
    }

    fn count(&self, what: usize) -> u64 {
        self.stats[what].fetch_add(1, Ordering::Relaxed) + 1
    }

    /// A piece of a block there is (none is made), and whether blocks are low.
    fn take(&self, len: u64, align: u64, now: u64) -> Option<(Piece, B, bool)> {
        let mut pool = guard(&self.pool);
        let (piece, memory, _) = pool.take_ripe(len, align, now, self.placement, || None)?;
        self.held.fetch_add(piece.len, Ordering::Relaxed);
        Some((piece, memory, low(&pool)))
    }

    /// Adds a block that was made, and counts it; the number of blocks now.
    fn add(&self, pool: &mut Pool<B>, memory: B, ahead: bool) -> usize {
        pool.add(memory, 0);
        self.count(MADE);
        if ahead {
            self.count(AHEAD);
        }
        pool.blocks()
    }

    /// Logs a block that was made (once the pool is not locked).
    fn said(&self, blocks: usize, ahead: bool) {
        let made = self.stats[MADE].load(Ordering::Relaxed);
        tracing::info!(
            blocks,
            mb = (blocks as u64 * self.block) >> 20,
            made,
            "a block of {} MB of the PC's memory made for textures{} (VICTORY_PC_TEXTURE_BLOCKS=0: one allocation each): {blocks} blocks now ({} MB), {made} made since the start",
            self.block >> 20,
            if ahead { ", ahead of need" } else { ", for a texture that found no place" },
            (blocks as u64 * self.block) >> 20
        );
    }

    /// A piece of `len` bytes at a multiple of `align`, in a block there is or
    /// one `make` makes. `make` runs with the pool unlocked (and with no lock
    /// that a thread giving a piece back or sweeping takes), and not while
    /// another thread makes one: that thread's block is looked at first.
    pub(super) fn cut(&self, len: u64, align: u64, now: u64, make: impl FnOnce() -> Option<B>) -> Cut<B> {
        if len == 0 || len > self.block / 2 {
            self.count(TOO_BIG);
            return Cut::TooBig;
        }
        if let Some((piece, memory, low)) = self.take(len, align, now) {
            return Cut::Piece(piece, memory, low);
        }
        let _making = guard(&self.making);
        // A block made while this waited for its turn.
        if let Some((piece, memory, low)) = self.take(len, align, now) {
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
        let (taken, blocks) = {
            let mut pool = guard(&self.pool);
            pool.add(memory.clone(), 0);
            let mut taken = pool.take_ripe(len, align, now, self.placement, || None);
            if taken.is_none() {
                // The spares were lowered while the block was made (the sweep
                // ran, with the pool free), and the first look the pool takes
                // at them let the empty block go. It is added again.
                pool.add(memory, 0);
                taken = pool.take_ripe(len, align, now, self.placement, || None);
            }
            self.count(MADE);
            let taken = taken.map(|(piece, memory, _)| {
                self.held.fetch_add(piece.len, Ordering::Relaxed);
                (piece, memory, low(&pool))
            });
            (taken, pool.blocks())
        };
        self.said(blocks, false);
        match taken {
            Some((piece, memory, low)) => Cut::Piece(piece, memory, low),
            // (A block holds any piece that is cut at all: not reached.)
            None => Cut::NoBlock,
        }
    }

    /// A texture cut from `piece` is let go (or was never made).
    pub(super) fn give(&self, piece: Piece, now: u64) {
        self.held.fetch_sub(piece.len, Ordering::Relaxed);
        guard(&self.pool).give(piece, now);
    }

    /// Whether blocks are to be made ahead: they are low ([`low`]), spares are
    /// kept at all (not while the system's commit is short), and no block was
    /// refused a moment ago.
    fn ahead_wanted(&self, pool: &Pool<B>, now: u64) -> bool {
        now >= self.retry_at.load(Ordering::Relaxed)
            && pool.spares.is_none_or(|spares| spares.load(Ordering::Relaxed) > 0)
            && low(pool)
    }

    /// The right to make a block ahead of need, if the blocks are low and no
    /// other thread has that right. It ends when [`Ahead`] is dropped.
    pub(super) fn begin_ahead(&self, now: u64) -> Option<Ahead<'_, B>> {
        // (Asked after every texture cut while the blocks are low: the pool's
        // lock is not taken for one that another thread is already at.)
        if self.ahead_running.load(Ordering::Acquire) || !self.ahead_wanted(&guard(&self.pool), now) {
            return None;
        }
        self.ahead_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
            .then_some(Ahead(self))
    }

    /// Makes a block with `make` if blocks are still low once it has its turn
    /// ([`Blocks::cut`] may have made one meanwhile); whether it did.
    fn make_ahead(&self, now: u64, make: impl FnOnce() -> Option<B>) -> bool {
        let _making = guard(&self.making);
        if !self.ahead_wanted(&guard(&self.pool), now) {
            return false;
        }
        let Some(memory) = make() else {
            self.retry_at.store(now.saturating_add(RETRY_MS), Ordering::Relaxed);
            return false;
        };
        let blocks = self.add(&mut guard(&self.pool), memory, true);
        self.said(blocks, true);
        true
    }

    /// Makes the pieces that rested enough free, and lets go of the empty
    /// blocks past `limit` (unless a thread has the pool: the next ask does it).
    pub(super) fn sweep(&self, now: u64, limit: usize) {
        if let Ok(mut pool) = self.pool.try_lock() {
            pool.reclaim(now, limit, true);
        }
    }

    /// Lets go of every empty block (and of the pieces that rested), if the
    /// pool is not in use: the bytes freed.
    pub(super) fn free_spares(&self, now: u64) -> u64 {
        match self.pool.try_lock() {
            Ok(mut pool) => pool.drop_empty(now),
            Err(_) => 0,
        }
    }

    /// A texture was cut from `piece` of `len` bytes (counted).
    pub(super) fn placed(&self, len: u64) {
        self.count(PLACED);
        self.stats[PLACED_BYTES].fetch_add(len, Ordering::Relaxed);
    }

    /// The system refused to place a texture; how many it has refused.
    pub(super) fn refused(&self) -> u64 {
        self.count(REFUSED)
    }

    /// The bytes of the blocks there are.
    pub(super) fn bytes(&self) -> u64 {
        guard(&self.pool).usable()
    }

    pub(super) fn held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    pub(super) fn stat(&self, what: usize) -> u64 {
        self.stats[what].load(Ordering::Relaxed)
    }

    pub(super) fn census(&self) -> Census {
        let pool = guard(&self.pool);
        let mut fill = [[0; 2]; 4];
        for block in pool.blocks.iter().flatten() {
            let holds = block.usable.saturating_sub(block.room);
            let quarter = (holds * 4 / block.usable.max(1)).min(3) as usize;
            fill[quarter][0] += 1;
            fill[quarter][1] += holds;
        }
        Census {
            blocks: pool.blocks() as u64,
            block: self.block,
            free: pool.blocks.iter().flatten().map(|b| b.room).sum(),
            held: self.held.load(Ordering::Relaxed),
            resting: pool.resting.iter().map(|(_, piece)| piece.len).sum(),
            given: pool.given,
            fill,
            stats: std::array::from_fn(|i| self.stats[i].load(Ordering::Relaxed)),
        }
    }
}

/// The text of the log's line about the blocks (every five seconds, beside the
/// line about the textures in the PC's memory).
pub(super) fn line_for(c: &Census) -> String {
    let mb = |bytes: u64| bytes >> 20;
    format!(
        "textures in the PC's memory cut from blocks (VICTORY_PC_TEXTURE_BLOCKS=0: one allocation each; \
         VICTORY_PC_BLOCK_MB: {} MB each): {} blocks ({} MB), \
         {} MB of them free, {} MB held by textures, {} MB given back and resting; by how full: {} under a quarter (they hold {} MB), \
         {} up to a half ({} MB), {} up to three quarters ({} MB), {} fuller ({} MB); since the start {} blocks made ({} of them ahead \
         of need), {} given back; {} textures cut ({} MB); made one by one instead: {} too large for a block, {} for want of a block \
         (the system refused one), {} refused a place in one",
        mb(c.block),
        c.blocks,
        mb(c.blocks * c.block),
        mb(c.free),
        mb(c.held),
        mb(c.resting),
        c.fill[0][0],
        mb(c.fill[0][1]),
        c.fill[1][0],
        mb(c.fill[1][1]),
        c.fill[2][0],
        mb(c.fill[2][1]),
        c.fill[3][0],
        mb(c.fill[3][1]),
        c.stats[MADE],
        c.stats[AHEAD],
        c.given,
        c.stats[PLACED],
        mb(c.stats[PLACED_BYTES]),
        c.stats[TOO_BIG],
        c.stats[NO_BLOCK],
        c.stats[REFUSED]
    )
}

/// How many empty blocks the PC's blocks keep now ([`sweep`] sets it).
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

static BLOCKS: std::sync::LazyLock<Blocks<Heap>> = std::sync::LazyLock::new(|| Blocks::sized(&SPARES, block()));

/// Set once the host refused every one of the first few textures it was asked
/// to place: nothing more is placed, and every texture is committed as before.
static BROKEN: AtomicBool = AtomicBool::new(false);

/// How many empty blocks to keep: none while the system's commit is short or
/// an allocation just failed, one under the system's pressure, else [`SPARE`].
fn spares_for(critical: bool, pressure: bool) -> usize {
    if critical {
        0
    } else if pressure {
        1
    } else {
        SPARE
    }
}

/// From [`super::room`], once a second: the spares by the PC's pressure, and
/// the pieces that rested are free.
pub(super) fn sweep(now: u64, pressure: bool) {
    let limit = spares_for(crate::residency::critical_commit(), pressure);
    SPARES.store(limit, Ordering::Relaxed);
    BLOCKS.sweep(now, limit);
}

/// Lets go of every empty block, for a retry after `E_OUTOFMEMORY`; the bytes
/// freed ([`super::free_staging_spares`]).
pub(super) fn free_spares() -> u64 {
    BLOCKS.free_spares(super::now())
}

/// A texture cut from `piece` was let go (`super::Reclaim`).
pub(super) fn given_back(piece: Piece) {
    BLOCKS.give(piece, super::now());
}

/// The bytes of the blocks there are, and of the pieces textures hold in them:
/// the first is what the system counts of the PC's memory, the second is
/// among the bytes of the textures in the PC's memory.
pub(crate) fn bytes() -> [u64; 2] {
    [BLOCKS.bytes(), BLOCKS.held()]
}

/// The log's line about the blocks.
pub(crate) fn line() -> String {
    line_for(&BLOCKS.census())
}

/// Whether the device's heaps are of a tier that holds a block, as the system
/// says (once).
fn heap_tier_ok(device: &ID3D12Device) -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a plain query that fills our structure.
        let known = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
        };
        let ok = known.is_ok() && tier_allows(options.ResourceHeapTier.0);
        if !ok {
            tracing::info!(
                tier = options.ResourceHeapTier.0,
                "textures in the PC's memory are made one by one: the device's resource heaps cannot hold a block of them"
            );
        }
        ok
    })
}

/// A block of the PC's memory of `bytes` ([`block`]): a custom heap of the PC's
/// pool with no CPU access, for textures that no target, depth or unordered
/// access touches, resident and mapped when this returns (what each committed
/// texture was made to wait for, once for the whole block). `None`: the system
/// refused it.
fn make_block(device: &ID3D12Device, bytes: u64) -> Option<Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation, with an out pointer of ours.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, "no block of the PC's memory for textures: they are made one by one for a moment");
        return None;
    }
    let heap = heap?;
    if let Err(e) = crate::host::resident(device, &heap).and_then(|()| crate::host::mapped(device)) {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, "a block of the PC's memory for textures is not resident");
        return None;
    }
    Some(Heap(heap, bytes))
}

/// A texture of `desc` (no target, depth or unordered access, one sample) cut
/// from a block of the PC's memory; `None`: not from a block (the caller makes
/// it committed, as before).
///
/// # Safety
/// `desc` is a valid description, and `state` a state a texture may be made in.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    // SAFETY: the caller's.
    unsafe { texture_cut(device, desc, state) }.map(|(texture, _)| texture)
}

/// [`texture`], and the piece it lies in.
///
/// # Safety
/// As [`texture`].
unsafe fn texture_cut(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<(ID3D12Resource, Piece)> {
    if !on() || BROKEN.load(Ordering::Relaxed) {
        return None;
    }
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    // A sample count above one wants a placement at 4 MiB, and none is made
    // here (no texture the title fills has one).
    if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER || d.SampleDesc.Count > 1 || !heap_tier_ok(device) {
        return None;
    }
    // Multiples of 64 KiB, whatever the texture's size (no placement at 4 KiB).
    d.Alignment = 0;
    // SAFETY: plain query.
    let info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    let now = crate::host::now_ms();
    let (piece, heap, low) = match BLOCKS.cut(info.SizeInBytes, info.Alignment.max(1), now, || make_block(device, BLOCKS.block)) {
        Cut::Piece(piece, heap, low) => (piece, heap, low),
        Cut::TooBig | Cut::NoBlock => return None,
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's (the allocator never gives a range
    // twice while it is held or resting) and lies inside the heap, which the
    // block keeps while a piece of it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap.0, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            BLOCKS.placed(piece.len);
            super::give_back_with(&made, piece, true);
            if low {
                make_ahead(device);
            }
            Some((made, piece))
        }
        (result, _) => {
            BLOCKS.give(piece, now);
            let e = result.err().unwrap_or_else(windows::core::Error::empty);
            crate::residency::allocation_error(&e);
            let n = BLOCKS.refused();
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(error = %e, desc = ?d, times = n, "no texture could be placed in a block of the PC's memory: it is made on its own");
            }
            // Every one of the first few refused, none ever placed: the host
            // cannot do this here.
            if e.code() != windows::Win32::Foundation::E_OUTOFMEMORY && n >= 4 && BLOCKS.stat(PLACED) == 0 {
                BROKEN.store(true, Ordering::Relaxed);
                tracing::warn!("textures are no longer placed in blocks of the PC's memory: every one of the first {n} was refused");
            }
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
    let _ = std::thread::Builder::new().name("pc-blocks-ahead".into()).spawn(move || {
        ahead.make(crate::host::now_ms(), || make_block(&device, block()));
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    use crate::pool::REST;

    const MIB: u64 = 1 << 20;
    const KIB64: u64 = 64 << 10;

    /// The spares the tests' blocks keep.
    static TWO: AtomicUsize = AtomicUsize::new(2);

    fn blocks() -> Blocks<u32> {
        Blocks::new(&TWO)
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

    /// Many textures take one block, made once, with their pieces side by
    /// side from its start.
    #[test]
    fn many_textures_are_cut_from_one_block_that_is_made_once() {
        let blocks = blocks();
        let maker = Maker::new();
        let mut at = 0;
        for _ in 0..60 {
            let (piece, block, _) = piece(blocks.cut(MIB, KIB64, 0, || maker.make()));
            assert_eq!((piece.block, piece.start, block), (0, at, 1));
            at += MIB;
        }
        assert_eq!(maker.made(), 1);
        assert_eq!(blocks.held(), 60 * MIB);
        // The 65th mebibyte does not fit: a second block, made for it.
        for _ in 0..4 {
            piece(blocks.cut(MIB, KIB64, 0, || maker.make()));
        }
        let (fifth, block, _) = piece(blocks.cut(MIB, KIB64, 0, || maker.make()));
        assert_eq!((maker.made(), block, fifth.block), (2, 2, 1));
        assert_eq!(blocks.stat(MADE), 2);
    }

    /// Pieces are at multiples of the alignment asked for, inside their block,
    /// and none overlaps another that is alive, however many are given back and
    /// taken again.
    #[test]
    fn pieces_never_overlap_while_both_live_and_lie_in_their_block() {
        let blocks = blocks();
        let maker = Maker::new();
        let mut seed = 0x2545_f491_u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed >> 33
        };
        let mut live: Vec<Piece> = Vec::new();
        let mut now = 0;
        for step in 0..4000 {
            now += 3;
            // A texture of 64 KiB to 3 MiB.
            let len = (1 + next() % 48) * KIB64;
            let (piece, _, _) = piece(blocks.cut(len, KIB64, now, || maker.make()));
            assert_eq!(piece.start % KIB64, 0, "{piece:?}");
            assert_eq!(piece.len, len);
            assert!(piece.start + piece.len <= BLOCK, "{piece:?}");
            for other in &live {
                let apart = other.block != piece.block
                    || other.start + other.len <= piece.start
                    || piece.start + piece.len <= other.start;
                assert!(apart, "{piece:?} overlaps {other:?} at step {step}");
            }
            live.push(piece);
            // About a third of the time, let one go.
            if next() % 3 == 0 && !live.is_empty() {
                let gone = live.swap_remove((next() % live.len() as u64) as usize);
                blocks.give(gone, now);
            }
        }
        assert_eq!(blocks.held(), live.iter().map(|p| p.len).sum::<u64>());
    }

    /// A piece given back is not used before it has rested (what the card may
    /// still read of the texture that lay there), and is after.
    #[test]
    fn a_piece_given_back_is_used_again_only_after_it_rested() {
        let blocks = blocks();
        let maker = Maker::new();
        let half = BLOCK / 2;
        let (first, _, _) = piece(blocks.cut(half, KIB64, 0, || maker.make()));
        let (second, _, _) = piece(blocks.cut(half, KIB64, 0, || maker.make()));
        assert_eq!((first.start, second.start, maker.made()), (0, half, 1));
        blocks.give(first, 10);
        // Still resting: the block is full, a second one is made.
        let (third, _, _) = piece(blocks.cut(half, KIB64, 10 + REST - 1, || maker.make()));
        assert_eq!((third.block, maker.made()), (1, 2));
        // Rested: the place of the first is used again, and nothing is made.
        let (fourth, _, _) = piece(blocks.cut(half, KIB64, 10 + REST, || maker.make()));
        assert_eq!((fourth.block, fourth.start, maker.made()), (first.block, first.start, 2));
        assert_eq!(blocks.held(), 3 * half);
    }

    /// The block is made with the pool unlocked and by one thread at a time:
    /// another thread that gives a piece back, or sweeps, is not held up.
    #[test]
    fn a_block_is_made_with_the_pool_unlocked() {
        let blocks = blocks();
        let (first, _, _) = piece(blocks.cut(MIB, KIB64, 0, || Some(1)));
        let mut checked = false;
        // A second block: the first has no room for it.
        let cut = blocks.cut(BLOCK / 2, KIB64, 0, || Some(1));
        piece(cut);
        let cut = blocks.cut(BLOCK / 2, KIB64, 0, || {
            checked = true;
            // A thread that gives a piece back takes the pool's lock: it must be free.
            assert!(blocks.pool.try_lock().is_ok(), "the pool is locked while a block is made");
            // Nobody else makes a block at the same time.
            assert!(blocks.making.try_lock().is_err(), "the makers' lock is not held while a block is made");
            blocks.give(first, 0);
            blocks.sweep(0, 2);
            Some(2)
        });
        assert!(checked);
        piece(cut);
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
                    let cut = blocks.cut(4 * MIB, KIB64, 0, || {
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

    /// What is longer than half a block, or nothing, is not cut and no block is
    /// made for it.
    #[test]
    fn a_texture_too_large_for_a_block_is_not_cut() {
        let blocks = blocks();
        let maker = Maker::new();
        for len in [BLOCK / 2 + KIB64, BLOCK, BLOCK + KIB64, 0] {
            assert!(matches!(blocks.cut(len, KIB64, 0, || maker.make()), Cut::TooBig), "{len}");
        }
        assert_eq!((maker.made(), blocks.stat(TOO_BIG), blocks.held()), (0, 4, 0));
        // Half a block is the largest.
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        assert_eq!(maker.made(), 1);
    }

    /// A block the system refused is not asked for again at once: each texture
    /// meanwhile is made on its own, and one is asked for again after the wait.
    #[test]
    fn a_refused_block_is_not_asked_for_again_for_half_a_second() {
        let blocks = blocks();
        let asked = AtomicU32::new(0);
        let refuse = || {
            asked.fetch_add(1, Ordering::Relaxed);
            None::<u32>
        };
        assert!(matches!(blocks.cut(MIB, KIB64, 1000, refuse), Cut::NoBlock));
        assert!(matches!(blocks.cut(MIB, KIB64, 1000 + RETRY_MS - 1, refuse), Cut::NoBlock));
        assert_eq!(asked.load(Ordering::Relaxed), 1);
        piece(blocks.cut(MIB, KIB64, 1000 + RETRY_MS, || Some(7)));
        assert_eq!((blocks.stat(NO_BLOCK), blocks.stat(MADE)), (2, 1));
        // Nothing is held for a texture that was not cut.
        assert_eq!(blocks.held(), MIB);
    }

    /// A block is made ahead only once none is empty and little is free, by one
    /// thread at a time, and not in the wait after a refusal.
    #[test]
    fn a_block_is_made_ahead_only_when_the_blocks_are_nearly_full() {
        let blocks = blocks();
        let maker = Maker::new();
        // Nothing to run low of yet: no block, no room.
        let (_, _, low) = piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        assert!(!low, "half of the block is free");
        assert!(blocks.begin_ahead(0).is_none());
        // A second piece takes all but 1 MiB: low now.
        let (_, _, low) = piece(blocks.cut(BLOCK / 2 - MIB, KIB64, 0, || maker.make()));
        assert!(low);
        {
            let ahead = blocks.begin_ahead(0).expect("blocks are low");
            assert!(blocks.begin_ahead(0).is_none(), "one thread makes a block ahead at a time");
            assert!(ahead.make(0, || maker.make()));
        }
        assert_eq!((maker.made(), blocks.stat(AHEAD)), (2, 1));
        // An empty block is the spare: not low any more, and a third is not made.
        assert!(blocks.begin_ahead(0).is_none());
        assert_eq!(maker.made(), 2);
        // The next piece that fills the first block finds the spare, not a new block.
        let (next, _, low) = piece(blocks.cut(MIB, KIB64, 0, || maker.make()));
        assert_eq!((maker.made(), next.block, low), (2, 0, false));
        // The spare takes the next ones; then nothing is empty and blocks are low again.
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        let (_, _, low) = piece(blocks.cut(BLOCK / 2 - MIB, KIB64, 0, || maker.make()));
        assert!(low);
        // A block ahead that another thread made while this one waited its turn is not made again.
        {
            let ahead = blocks.begin_ahead(0).expect("blocks are low");
            assert!(blocks.make_ahead(0, || maker.make()));
            assert!(!ahead.make(0, || maker.make()), "no longer low");
        }
        assert_eq!(maker.made(), 3);
        // The right ends with the thread: a refused block ahead waits half a second too.
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        piece(blocks.cut(BLOCK / 2 - MIB, KIB64, 0, || maker.make()));
        {
            let ahead = blocks.begin_ahead(0).expect("the right was given up");
            assert!(!ahead.make(100, || None));
        }
        assert!(blocks.begin_ahead(100 + RETRY_MS - 1).is_none());
        assert!(blocks.begin_ahead(100 + RETRY_MS).is_some());
    }

    /// No block is made ahead where no empty block is kept (the system's
    /// commit is short): it would go at once.
    #[test]
    fn no_block_is_made_ahead_where_no_spare_is_kept() {
        static NONE: AtomicUsize = AtomicUsize::new(0);
        let blocks: Blocks<u32> = Blocks::new(&NONE);
        let maker = Maker::new();
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        let (_, _, low) = piece(blocks.cut(BLOCK / 2 - MIB, KIB64, 0, || maker.make()));
        assert!(low);
        assert!(blocks.begin_ahead(0).is_none());
    }

    /// The sweep lowers the spares while a block is made, and the pool's first
    /// look at them would let the new, empty block go: the texture still gets
    /// its piece.
    #[test]
    fn a_block_made_while_the_spares_were_lowered_is_not_lost() {
        static LIMIT: AtomicUsize = AtomicUsize::new(2);
        let blocks: Blocks<u32> = Blocks::new(&LIMIT);
        let maker = Maker::new();
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
        let cut = blocks.cut(MIB, KIB64, 0, || {
            // (The sweep: the number goes down, and the pool, free as it is
            // while a block is made, is told.)
            LIMIT.store(0, Ordering::Relaxed);
            blocks.sweep(0, 0);
            LIMIT.store(2, Ordering::Relaxed);
            blocks.sweep(0, 2);
            LIMIT.store(0, Ordering::Relaxed);
            maker.make()
        });
        let (piece, memory, _) = piece(cut);
        assert_eq!((piece.start, memory, maker.made()), (0, 2, 2));
        assert_eq!((blocks.census().blocks, blocks.stat(MADE)), (2, 2), "one block made, counted once");
    }

    /// Empty blocks stay up to the number asked for; a block with a piece in it
    /// never goes; the bytes of the blocks are told.
    #[test]
    fn empty_blocks_are_kept_up_to_the_spares_and_the_rest_go() {
        let blocks = blocks();
        let maker = Maker::new();
        let pieces: Vec<Piece> = (0..8).map(|_| piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make())).0).collect();
        assert_eq!((maker.made(), blocks.bytes()), (4, 4 * BLOCK));
        // Every piece back, and rested: all four blocks are empty, two stay.
        for piece in &pieces[..7] {
            blocks.give(*piece, 0);
        }
        blocks.sweep(REST, 2);
        let census = blocks.census();
        // (The last piece keeps its block.)
        assert_eq!((census.blocks, census.held, census.given), (3, BLOCK / 2, 1));
        blocks.give(pieces[7], REST);
        blocks.sweep(2 * REST, 2);
        assert_eq!((blocks.census().blocks, blocks.census().given, blocks.held()), (2, 2, 0));
        // Fewer spares asked for (the PC is under pressure): one stays; none under a commit shortage.
        blocks.sweep(2 * REST, 1);
        assert_eq!(blocks.census().blocks, 1);
        assert_eq!(blocks.free_spares(2 * REST), BLOCK);
        assert_eq!((blocks.census().blocks, blocks.bytes()), (0, 0));
        // Pieces that rested give their room back before they are looked for.
        assert_eq!(spares_for(true, true), 0);
        assert_eq!(spares_for(false, true), 1);
        assert_eq!(spares_for(false, false), SPARE);
    }

    /// The blocks keep as many empty blocks as they were told to, in the ask
    /// that finds a piece rested too, and not as many as the card's blocks do
    /// (the card's number goes to nothing while the card is over its budget,
    /// which is no reason to let go of the PC's).
    #[test]
    fn the_blocks_keep_the_spares_they_were_told() {
        static NONE: AtomicUsize = AtomicUsize::new(0);
        let kept = blocks();
        let none: Blocks<u32> = Blocks::new(&NONE);
        let made = [&kept, &none].map(|blocks| {
            let maker = Maker::new();
            let (first, _, _) = piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make()));
            blocks.give(first, 0);
            // The ask that finds the piece rested makes its block empty.
            piece(blocks.cut(MIB, KIB64, REST, || maker.make()));
            maker.made()
        });
        assert_eq!(made, [1, 2], "an empty block kept is used again; one let go is made again");
    }

    /// A block that its last piece has left (and that rested) goes at the next
    /// cut, not at the next sweep, and is counted as given back: the counter in
    /// the log says when blocks empty.
    #[test]
    fn an_emptied_block_beyond_the_spares_goes_at_the_next_cut() {
        static NONE: AtomicUsize = AtomicUsize::new(0);
        let blocks: Blocks<u32> = Blocks::new(&NONE);
        let maker = Maker::new();
        let first = piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make())).0;
        let second = piece(blocks.cut(BLOCK / 2, KIB64, 0, || maker.make())).0;
        let third = piece(blocks.cut(MIB, KIB64, 0, || maker.make())).0;
        assert_eq!((first.block, second.block, third.block, blocks.census().blocks), (0, 0, 1, 2));
        blocks.give(first, 0);
        blocks.give(second, 0);
        // Resting: both blocks stay, and nothing is given back yet.
        piece(blocks.cut(MIB, KIB64, REST - 1, || maker.make()));
        assert_eq!((blocks.census().blocks, blocks.census().given), (2, 0));
        // Rested: the cut that finds it lets the block go and puts the piece in the other.
        let (next, _, _) = piece(blocks.cut(MIB, KIB64, REST, || maker.make()));
        let census = blocks.census();
        assert_eq!((census.blocks, census.given, next.block, maker.made()), (1, 1, 1, 2));
        assert_eq!(blocks.bytes(), BLOCK);
    }

    #[test]
    fn the_switch_is_on_unless_it_says_zero() {
        assert!(asked(None));
        for on in ["1", "", "true", " 0", "00", "off"] {
            assert!(asked(Some(on)), "{on:?}");
        }
        assert!(!asked(Some("0")));
    }

    /// A tier of 1 holds a block (it holds textures of one kind, as the heap's
    /// flag says); no tier does not.
    #[test]
    fn a_block_needs_a_resource_heap_tier() {
        assert!(!tier_allows(0));
        assert!(tier_allows(1));
        assert!(tier_allows(2));
    }

    #[test]
    fn the_line_says_what_the_blocks_hold_and_did() {
        let census = Census {
            blocks: 3,
            block: BLOCK,
            free: 70 * MIB,
            held: 100 * MIB,
            resting: 22 * MIB,
            given: 5,
            fill: [[1, 2 * MIB], [1, 30 * MIB], [0, 0], [1, 90 * MIB]],
            stats: [9, 4, 700, 3000 * MIB, 6, 2, 1],
        };
        assert_eq!(
            line_for(&census),
            "textures in the PC's memory cut from blocks (VICTORY_PC_TEXTURE_BLOCKS=0: one allocation each; \
             VICTORY_PC_BLOCK_MB: 64 MB each): 3 blocks (192 MB), \
             70 MB of them free, 100 MB held by textures, 22 MB given back and resting; by how full: 1 under a quarter (they hold 2 MB), \
             1 up to a half (30 MB), 0 up to three quarters (0 MB), 1 fuller (90 MB); since the start 9 blocks made (4 of them ahead \
             of need), 5 given back; 700 textures cut (3000 MB); made one by one instead: 6 too large for a block, 2 for want of a block \
             (the system refused one), 1 refused a place in one"
        );
    }

    /// The blocks count the bytes in each, by how full: the stranded memory of
    /// a block that holds little shows in the first row of the line.
    #[test]
    fn the_census_says_how_full_the_blocks_are() {
        let blocks = blocks();
        let maker = Maker::new();
        // Four blocks of 64 pieces of a mebibyte each, full.
        let pieces: Vec<Piece> = (0..256).map(|_| piece(blocks.cut(MIB, KIB64, 0, || maker.make())).0).collect();
        assert_eq!(maker.made(), 4);
        // What stays in each: 8 (an eighth), 24 (under a half), 40 (under three quarters), 60 (fuller).
        for (block, keep) in [8usize, 24, 40, 60].into_iter().enumerate() {
            for piece in pieces.iter().filter(|p| p.block == block).skip(keep) {
                blocks.give(*piece, 0);
            }
        }
        blocks.sweep(REST, 2);
        let census = blocks.census();
        assert_eq!(census.blocks, 4);
        assert_eq!(census.block, BLOCK);
        assert_eq!(census.fill, [[1, 8 * MIB], [1, 24 * MIB], [1, 40 * MIB], [1, 60 * MIB]]);
        assert_eq!(census.fill.iter().map(|f| f[1]).sum::<u64>(), 4 * BLOCK - census.free);
        // A piece that rests still counts as held, as the card's blocks count it.
        let last = pieces.iter().find(|p| p.block == 0).copied().expect("a piece");
        blocks.give(last, REST);
        assert_eq!(blocks.census().fill[0], [1, 8 * MIB]);
        blocks.sweep(2 * REST, 2);
        assert_eq!(blocks.census().fill[0], [1, 7 * MIB]);
    }

    /// `VICTORY_PC_BLOCK_MB` asks for whole mebibytes between the least a block
    /// may be and 64; no number, or 0, leaves the 64.
    #[test]
    fn the_size_of_a_block_is_a_whole_number_of_mebibytes_between_8_and_64() {
        assert_eq!(block_for(None), BLOCK);
        assert_eq!(block_for(Some("0")), BLOCK);
        assert_eq!(block_for(Some("not a number")), BLOCK);
        assert_eq!(block_for(Some("")), BLOCK);
        assert_eq!(block_for(Some("64")), 64 * MIB);
        assert_eq!(block_for(Some(" 32 ")), 32 * MIB);
        assert_eq!(block_for(Some("16")), 16 * MIB);
        assert_eq!(block_for(Some("1")), MIN_BLOCK);
        assert_eq!(block_for(Some("128")), BLOCK);
        assert_eq!(MIN_BLOCK, 8 * MIB);
    }

    /// Blocks of a smaller size cut pieces up to half of one, count their own
    /// bytes, and say how large they are; a piece of the larger half is made
    /// one by one as before.
    #[test]
    fn blocks_of_a_smaller_size_cut_pieces_up_to_half_of_them() {
        let blocks: Blocks<Sized> = Blocks::sized(&TWO, 16 * MIB);
        let made = || Some(Sized(16 * MIB));
        for len in [8 * MIB + KIB64, 16 * MIB, 0] {
            assert!(matches!(blocks.cut(len, KIB64, 0, made), Cut::TooBig), "{len}");
        }
        assert_eq!((blocks.bytes(), blocks.stat(TOO_BIG)), (0, 3));
        // Half of one is the most; two of them fill it, a third makes the next.
        let (a, _, _) = piece(blocks.cut(8 * MIB, KIB64, 0, made));
        let (b, _, _) = piece(blocks.cut(8 * MIB, KIB64, 0, made));
        assert_eq!((a.block, b.block, b.start), (0, 0, 8 * MIB));
        let (c, _, _) = piece(blocks.cut(MIB, KIB64, 0, made));
        assert_eq!(c.block, 1);
        let census = blocks.census();
        assert_eq!((census.blocks, census.block, blocks.bytes()), (2, 16 * MIB, 32 * MIB));
        assert_eq!(census.free, 15 * MIB);
        // Given back and rested, the whole of the first goes (two empty blocks stay: one is the second).
        blocks.give(a, 0);
        blocks.give(b, 0);
        blocks.sweep(REST, 0);
        assert_eq!((blocks.bytes(), blocks.census().given), (16 * MIB, 1));
    }

    /// A pool that keeps no guard has no piece that relies on one, whatever the
    /// size of its blocks (a block made smaller than 64 MiB is not a guarded one).
    #[test]
    fn a_smaller_block_without_a_guard_has_no_piece_that_relies_on_one() {
        assert!(!crate::pool::guard_hit(0, 16 * MIB, 16 * MIB));
        assert!(!crate::pool::guard_hit(0, BLOCK, BLOCK));
        assert!(crate::pool::guard_hit(crate::pool::GUARD, BLOCK - crate::pool::GUARD, BLOCK - crate::pool::GUARD));
        assert!(!crate::pool::guard_hit(crate::pool::GUARD, MIB, BLOCK - crate::pool::GUARD));
    }

    /// A block of a size the test chooses (the real ones are heaps).
    #[derive(Clone, Debug)]
    struct Sized(u64);

    impl Memory for Sized {
        fn bytes(&self) -> u64 {
            self.0
        }
    }

    /// What the blocks hold after a stretch of the churn.
    #[derive(Clone, Copy, Debug)]
    struct Reading {
        /// Seconds of the scene since the live bytes were cut to half.
        seconds: u64,
        blocks: u64,
        /// The blocks' bytes, and those of the textures alive (MiB).
        mib: u64,
        alive: u64,
        given: u64,
        made: u64,
    }

    /// The churn the title made in the measured scene (`docs/perf/log/
    /// 2026-12-02-pc-block-waste.md`), on the real blocks: textures of 64 KiB
    /// to 8 MiB (105 KB on average) are cut one every 2 ms (the 480 a second
    /// the scene made) until 1.8 GB are alive, then random ones are let go down
    /// to 0.9 GB, and from then on one is cut as another goes, at that same
    /// rate and at random (so that a texture lives 19 seconds on average).
    /// Blocks are looked at once a second as the sweep does.
    struct Churn {
        blocks: Blocks<Sized>,
        block: u64,
        seed: u64,
        /// The pieces that are let go, at random, and those that stay for the
        /// whole of the scene (`permanent` of every thousand of those alive when
        /// the shrink ends).
        live: Vec<Piece>,
        kept: Vec<Piece>,
        permanent: u64,
        held: u64,
        now: u64,
    }

    impl Churn {
        fn new(block: u64, placement: Ripe, permanent: u64) -> Churn {
            Churn {
                blocks: Blocks::sized(&TWO, block).with_placement(placement),
                block,
                seed: 0x2545_f491,
                live: Vec::new(),
                kept: Vec::new(),
                permanent,
                held: 0,
                now: 0,
            }
        }

        fn next(&mut self) -> u64 {
            self.seed = self.seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.seed >> 33
        }

        /// A texture's piece, in units of 64 KiB: most are one, the rest are
        /// two, four... up to 128 (8 MiB), 1.6 units on average.
        fn size(&mut self) -> u64 {
            let x = self.next() % 10_000;
            let units = match x {
                0..8705 => 1,
                8705..9505 => 2,
                9505..9755 => 4,
                9755..9875 => 8,
                9875..9945 => 16,
                9945..9980 => 32,
                9980..9995 => 64,
                _ => 128,
            };
            units * KIB64
        }

        fn cut(&mut self) {
            self.now += 2;
            let len = self.size();
            let block = self.block;
            match self.blocks.cut(len, KIB64, self.now, || Some(Sized(block))) {
                Cut::Piece(piece, ..) => {
                    self.live.push(piece);
                    self.held += len;
                }
                // (Made one by one: not in the blocks.)
                Cut::TooBig => {}
                Cut::NoBlock => panic!("the test's blocks are always made"),
            }
            if self.now.is_multiple_of(1000) {
                self.blocks.sweep(self.now, 2);
            }
        }

        fn let_one_go(&mut self) {
            let at = (self.next() % self.live.len() as u64) as usize;
            let piece = self.live.swap_remove(at);
            self.held -= piece.len;
            self.blocks.give(piece, self.now);
        }

        fn reading(&self, since: u64) -> Reading {
            let census = self.blocks.census();
            Reading {
                seconds: (self.now - since) / 1000,
                blocks: census.blocks,
                mib: self.blocks.bytes() >> 20,
                alive: self.held >> 20,
                given: census.given,
                made: census.stats[MADE],
            }
        }

        /// Grows, shrinks and lets the churn run; a reading after each of
        /// `turns` (a turn is as many textures cut as are alive at the end of
        /// the shrink), the first one right after the shrink.
        fn run(&mut self, turns: &[u64]) -> (Reading, Vec<Reading>) {
            while self.held < 1800 * MIB {
                self.cut();
                // A quarter of the time one goes meanwhile.
                if self.next() % 4 == 0 && !self.live.is_empty() {
                    self.let_one_go();
                }
            }
            self.blocks.sweep(self.now, 2);
            let peak = self.reading(self.now);
            while self.held > 900 * MIB {
                self.let_one_go();
                self.now += 1;
            }
            let mut at = 0;
            while at < self.live.len() {
                if self.next() % 1000 < self.permanent {
                    self.kept.push(self.live.swap_remove(at));
                } else {
                    at += 1;
                }
            }
            self.now += REST;
            self.blocks.sweep(self.now, 2);
            let since = self.now;
            let step = (self.live.len() + self.kept.len()) as u64;
            let mut readings = vec![self.reading(since)];
            let mut done = 0;
            for &turn in turns {
                for _ in 0..(turn - done) * step {
                    self.cut();
                    while self.held > 900 * MIB {
                        self.let_one_go();
                    }
                }
                done = turn;
                self.blocks.sweep(self.now, 2);
                readings.push(self.reading(since));
            }
            (peak, readings)
        }
    }

    /// The turns of the churn that are read ([`Churn::run`]).
    const TURNS: [u64; 4] = [2, 4, 6, 10];

    /// What each way to hold the blocks held in the churn (`permanent` of every
    /// thousand textures alive after the shrink never go), printed.
    fn replay(permanent: u64) -> Vec<(&'static str, Reading, Vec<Reading>)> {
        let fullest = Ripe { fullest: true, ..NO_GROWTH };
        let mut table = Vec::new();
        for (name, block, placement) in [
            ("first fit by block (shipped), 64 MiB", BLOCK, NO_GROWTH),
            ("fullest block first, 64 MiB", BLOCK, fullest),
            ("first fit by block, 32 MiB", 32 * MIB, NO_GROWTH),
            ("first fit by block, 16 MiB", 16 * MIB, NO_GROWTH),
            ("first fit by block, 8 MiB", 8 * MIB, NO_GROWTH),
        ] {
            let (peak, readings) = Churn::new(block, placement, permanent).run(&TURNS);
            eprintln!("{name}, {permanent} in 1000 textures stay: at the peak {} blocks ({} MiB) for {} MiB alive", peak.blocks, peak.mib, peak.alive);
            for r in &readings {
                eprintln!(
                    "    {:>3} s after the shrink: {:>3} blocks, {:>4} MiB held for {} MiB alive, {} made and {} given back since the start",
                    r.seconds, r.blocks, r.mib, r.alive, r.made, r.given
                );
            }
            table.push((name, peak, readings));
        }
        table
    }

    /// The blocks of the title's churn, stranded by textures that are let go
    /// at random: no place to put the new ones returns them (the shipped first
    /// fit by block already is the best of what was tried), blocks of less than
    /// 64 MiB hold fewer of them once the scene has gone on for a while, and
    /// everything drains in the end. Prints what each way held. Run with
    /// `--nocapture` to read it.
    #[test]
    fn the_churn_strands_blocks_and_only_smaller_blocks_return_some_of_them() {
        let table = replay(0);
        let at = |row: usize, turn: usize| table[row].2[turn].mib;
        // Nothing is given back right after the shrink: a block holds some 300 textures of which half are gone.
        for row in &table {
            assert_eq!(row.2[0].blocks, row.1.blocks, "{}: no block emptied at the shrink", row.0);
            assert!((898..=900).contains(&row.2[0].alive), "{}: {} MiB alive", row.0, row.2[0].alive);
        }
        // Another place for the new textures does not help (and the fullest first is the worse of the two).
        for turn in 1..TURNS.len() + 1 {
            assert!(at(0, turn) <= at(1, turn), "turn {turn}: first fit by block {} MiB, fullest first {} MiB", at(0, turn), at(1, turn));
        }
        assert!(at(1, 3) >= at(0, 3) + 128, "{} against {} MiB at six turns", at(1, 3), at(0, 3));
        // Smaller blocks hold less once the textures of the peak have mostly gone (six turns, about two minutes).
        assert!(at(3, 3) * 100 <= at(0, 3) * 85, "16 MiB blocks: {} MiB against {} MiB of 64 MiB blocks", at(3, 3), at(0, 3));
        assert!(at(2, 3) < at(0, 3), "32 MiB blocks: {} MiB against {} MiB", at(2, 3), at(0, 3));
        // And blocks are given back as they empty, whichever the size.
        for row in &table {
            let last = row.2.last().expect("readings");
            assert!(last.given > 0, "{}: nothing given back", row.0);
            assert!(last.mib < row.2[0].mib, "{}: still {} MiB after ten turns", row.0, last.mib);
        }
    }

    /// The same churn where one texture in twenty outlives the scene: such a
    /// texture holds its block whatever the size, so smaller blocks return
    /// little or nothing, which is the limit of what they can do.
    #[test]
    fn textures_that_stay_hold_their_blocks_whatever_their_size() {
        let table = replay(50);
        for row in &table {
            let last = row.2.last().expect("readings");
            // (Never less than what is alive.)
            assert!(row.2.iter().all(|r| r.mib >= r.alive), "{}", row.0);
            // 45 textures of a block's 900 stay in each of its 1000, and most blocks hold some.
            assert!(last.mib * 100 >= row.2[0].mib * 90, "{}: {} MiB left of {} after ten turns", row.0, last.mib, row.2[0].mib);
        }
    }

    /// A device on the adapter with the most memory of its own, as the tests of
    /// `resource.rs` take one; `None` where there is none.
    pub(in crate::pool) fn test_device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::*;
        // SAFETY: plain creation and enumeration calls with out pointers of ours.
        unsafe {
            let factory = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let mut best: Option<(usize, IDXGIAdapter1)> = None;
            let mut at = 0;
            while let Ok(adapter) = factory.EnumAdapters1(at) {
                at += 1;
                let Ok(desc) = adapter.GetDesc1() else { continue };
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                    continue;
                }
                if best.as_ref().is_none_or(|(most, _)| desc.DedicatedVideoMemory > *most) {
                    best = Some((desc.DedicatedVideoMemory, adapter));
                }
            }
            let (memory, adapter) = best?;
            if memory == 0 {
                eprintln!("no adapter with memory of its own; not run");
                return None;
            }
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                eprintln!("no D3D12 device; not run");
                return None;
            }
            device
        }
    }

    /// A mipped BC7 texture of 2048 by 2048, which takes a little over 5 MB.
    fn big_texture() -> D3D12_RESOURCE_DESC {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC};
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2048,
            Height: 2048,
            DepthOrArraySize: 1,
            MipLevels: 12,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    /// A texture of 256 by 256 of four bytes a texel with one level, a piece
    /// of 256 KiB.
    fn small_texture() -> D3D12_RESOURCE_DESC {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    /// Whether the card writes `texture` (a `small_texture`) from an upload
    /// buffer and reads it back as it was written: a pattern that `seed`
    /// changes goes up, through the texture, and down again, on a queue of
    /// the test's own.
    fn the_card_keeps_what_it_is_given(device: &ID3D12Device, texture: &ID3D12Resource, seed: u8) -> bool {
        use windows::core::Interface;
        let buffer = |kind: D3D12_HEAP_TYPE, bytes: u64, state: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation with an out pointer of ours.
            unsafe {
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: bytes,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut made,
                    )
                    .expect("a buffer");
            }
            made.expect("a buffer")
        };
        let transition = |before, after| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { std::mem::transmute_copy(texture) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        // SAFETY: plain queries, creations and a list of our own, which has
        // run and been waited for before anything it names goes.
        unsafe {
            let desc = texture.GetDesc();
            let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut bytes = 0u64;
            device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&raw mut footprint), None, None, Some(&raw mut bytes));
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, bytes, D3D12_RESOURCE_STATE_GENERIC_READ);
            let readback = buffer(D3D12_HEAP_TYPE_READBACK, bytes, D3D12_RESOURCE_STATE_COPY_DEST);
            let pattern: Vec<u8> = (0..bytes).map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed)).collect();
            let mut mapped = std::ptr::null_mut();
            upload.Map(0, None, Some(&raw mut mapped)).expect("a mapping");
            std::ptr::copy_nonoverlapping(pattern.as_ptr(), mapped.cast::<u8>(), pattern.len());
            upload.Unmap(0, None);
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            let at = |resource: &ID3D12Resource, buffer: bool| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(resource),
                Type: if buffer { D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT } else { D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX },
                Anonymous: if buffer {
                    D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint }
                } else {
                    D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 }
                },
            };
            list.ResourceBarrier(&[transition(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyTextureRegion(&at(texture, false), 0, 0, 0, &at(&upload, true), None);
            list.ResourceBarrier(&[transition(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyTextureRegion(&at(&readback, true), 0, 0, 0, &at(texture, false), None);
            list.ResourceBarrier(&[transition(D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
            list.Close().expect("a closed list");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            let started = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                assert!(started.elapsed() < std::time::Duration::from_secs(30), "the card did not finish");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(device.GetDeviceRemovedReason().is_ok(), "the device is still there");
            let mut back = std::ptr::null_mut();
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes as usize }), Some(&raw mut back)).expect("a mapping");
            let same = std::slice::from_raw_parts(back.cast::<u8>(), pattern.len()) == pattern.as_slice();
            readback.Unmap(0, Some(&D3D12_RANGE::default()));
            same
        }
    }

    /// On the adapter: textures cut from blocks of the PC's memory are in it
    /// (the heap's properties say so) and get no aliasing barrier, every block
    /// is made resident and mapped once however many textures lie in it, no two
    /// live textures overlap, the card writes and reads back what it is given in
    /// such a texture (before and after places were used again), and the places
    /// of textures that were let go are used again after they rested, in the
    /// block they were in, with no block made for them. Needs a card; the tests
    /// of this module that use one share the blocks of the process, so run them
    /// one at a time:
    /// `cargo test -p scarturtlett-gpu --lib -- --ignored --test-threads=1 pool::pc`.
    #[test]
    #[ignore = "needs a card: makes about 130 MB of the PC's memory and waits 3 seconds"]
    fn a_block_of_the_pcs_memory_holds_many_textures_is_made_resident_once_and_its_places_are_used_again() {
        let Some(device) = test_device() else { return };
        let desc = big_texture();
        let state = D3D12_RESOURCE_STATE_COMMON;
        let cut = || {
            // SAFETY: a description of ours and a legal state.
            unsafe { texture_cut(&device, &desc, state) }.expect("a texture cut from a block")
        };
        let before = crate::host::residency_calls();
        let census = BLOCKS.census();
        // A small texture first: the card writes it and reads it back as written.
        let small = small_texture();
        // SAFETY: a description of ours and a legal state.
        let (first, first_piece) = unsafe { texture_cut(&device, &small, state) }.expect("a small texture cut from a block");
        assert!(crate::host::in_pcs_memory(&first));
        assert!(the_card_keeps_what_it_is_given(&device, &first, 1), "what the card read back is not what it was given");
        drop(first);
        // Eleven textures of a little over 5 MB each fill most of one block.
        let mut live: Vec<(ID3D12Resource, Piece)> = (0..11).map(|_| cut()).collect();
        let one = live[0].1.len;
        assert!(one > 5 * MIB && one < 6 * MIB, "{one}");
        let after = BLOCKS.census();
        assert_eq!((after.blocks - census.blocks, after.stats[MADE] - census.stats[MADE]), (1, 1));
        for (texture, piece) in &live {
            assert!(crate::host::in_pcs_memory(texture), "{piece:?}");
            assert!(!crate::host::may_alias_with(true, texture), "a texture in a block of the PC's memory takes no aliasing barrier");
        }
        // No two overlap.
        let mut sorted: Vec<Piece> = live.iter().map(|(_, piece)| *piece).collect();
        sorted.sort_by_key(|p| (p.block, p.start));
        for pair in sorted.windows(2) {
            assert!(pair[0].block != pair[1].block || pair[0].start + pair[0].len <= pair[1].start, "{pair:?}");
        }
        // The twelfth does not fit: a second block. Two blocks, each made resident and mapped once.
        live.push(cut());
        assert_eq!(BLOCKS.census().stats[MADE] - census.stats[MADE], 2);
        let (resident, mapped) = {
            let now = crate::host::residency_calls();
            (now[0] - before[0], now[1] - before[1])
        };
        // (With `VICTORY_WAIT_RESIDENT=0` nothing is waited for and nothing counted.)
        if crate::host::waits_for_residency() {
            // A block made ahead of need may have been made as well: each block once, never each texture.
            let made = BLOCKS.census().stats[MADE] - census.stats[MADE];
            // (A block made ahead on a thread of its own may be between its counts and its book.)
            assert!((made..=made + 1).contains(&resident), "{resident} made resident for {made} blocks");
            assert!((made..=made + 1).contains(&mapped), "{mapped} waited for until mapped for {made} blocks");
            assert!(made <= 3, "{made}");
        }
        // Let the first five go. They rest: the next ones are not put there at once.
        let gone: Vec<Piece> = live.drain(..5).map(|(_, piece)| piece).collect();
        let rested = live.iter().map(|(_, piece)| *piece).collect::<Vec<_>>();
        let (texture, piece) = cut();
        assert!(!gone.contains(&piece), "a place still resting was given again: {piece:?}");
        assert!(!rested.contains(&piece));
        live.push((texture, piece));
        let blocks_before = BLOCKS.census().stats[MADE];
        std::thread::sleep(std::time::Duration::from_millis(super::super::REST + 300));
        // Rested: five more take the places that were free, in the block they were in. (The
        // small texture's place before them was given back too and joined them: they lie in
        // what the places were together.)
        let freed = (first_piece.start.min(gone[0].start), gone.iter().map(|p| p.start + p.len).max().unwrap());
        let mut again = Vec::new();
        for _ in 0..5 {
            let (texture, piece) = cut();
            assert_eq!(piece.block, gone[0].block);
            assert!(
                piece.start >= freed.0 && piece.start + piece.len <= freed.1,
                "{piece:?} is not in a place that was given back: {first_piece:?} and {gone:?}"
            );
            again.push(piece);
            live.push((texture, piece));
        }
        again.sort_by_key(|p| p.start);
        for pair in again.windows(2) {
            assert!(pair[0].start + pair[0].len <= pair[1].start, "two textures in one place: {pair:?}");
        }
        assert_eq!(BLOCKS.census().stats[MADE], blocks_before, "no block was made for places that were free");
        // Textures that are let go give their bytes back.
        let (held, alive) = (BLOCKS.held(), live.len() as u64);
        drop(live);
        assert_eq!(BLOCKS.held(), held - alive * one);
        // A place the card has written and read is used again (the first free one, which is
        // the small texture's own where nothing before it was let go): no block is made for it,
        // and the card keeps what it is given there.
        // SAFETY: as above.
        let (small_again, small_piece) = unsafe { texture_cut(&device, &small, state) }.expect("a small texture cut from a block");
        assert_eq!(BLOCKS.census().stats[MADE], blocks_before, "no block was made for a place that was free");
        eprintln!("the small texture lay at {first_piece:?} and now at {small_piece:?}");
        assert!(the_card_keeps_what_it_is_given(&device, &small_again, 2));
    }

    /// On the adapter, for the cost of it (nothing asserted about time): what
    /// making 600 textures of about 100 KB takes one by one, as committed
    /// resources in a custom heap, each made resident and mapped as
    /// `host_texture_made` did, against cutting them from blocks. Read with
    /// `--nocapture`.
    #[test]
    #[ignore = "needs a card: makes about 150 MB of the PC's memory and prints times"]
    fn what_making_textures_one_by_one_costs_against_cutting_them_from_blocks() {
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC};
        let Some(device) = test_device() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 9,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_NOT_AVAILABLE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        const N: usize = 600;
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
        let (total, worst) = timed(&mut || {
            let mut texture: Option<ID3D12Resource> = None;
            // SAFETY: plain creation with an out pointer of ours, as `host_texture_made` makes it.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        crate::host::not_resident(),
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut texture,
                    )
                    .expect("a committed texture");
            }
            let texture = texture.expect("a texture");
            crate::host::resident(&device, &texture).and_then(|()| crate::host::mapped(&device)).expect("resident and mapped");
            one_by_one.push(texture);
        });
        eprintln!("{N} committed textures: {total:?} in all, {:?} each, the longest {worst:?}", total / N as u32);
        let mut in_blocks = Vec::new();
        let (total_blocks, worst_blocks) = timed(&mut || {
            // SAFETY: a description of ours and a legal state.
            in_blocks.push(unsafe { texture_cut(&device, &desc, D3D12_RESOURCE_STATE_COMMON) }.expect("a texture in a block"));
        });
        eprintln!(
            "{N} textures cut from blocks: {total_blocks:?} in all, {:?} each, the longest {worst_blocks:?}; {}",
            total_blocks / N as u32,
            line()
        );
        let (_, piece) = &in_blocks[0];
        eprintln!("each texture takes a piece of {} KiB", piece.len >> 10);
    }
}
