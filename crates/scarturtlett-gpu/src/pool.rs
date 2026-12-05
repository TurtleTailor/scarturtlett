//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

pub(crate) mod pc;
pub(crate) mod upload;

/// Bytes of a block; pieces of more than half of one are not pooled (with
/// blocks made ahead, [`ahead`]: of more than one).
const BLOCK: u64 = 64 << 20;
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them.
const STAGING_KEPT: usize = 8;
/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below 85 % ([`crate::host::keep_freed`]), else [`SPARE`].
/// Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    // (The budget is looked at here too, once a second, as the sweep looks
    // at it each submission: `crate::budget`.)
    crate::budget::note(memory);
    let pressure = crate::residency::pressured();
    let limit = spares(memory, crate::host::keep_freed() && !pressure, crate::budget::following());
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    // A full pool can become idle while another subsystem needs the VRAM.
    // A busy allocator observes the new limit on its next allocation or tick.
    if let Ok(mut pool) = TEXTURES.try_lock() {
        pool.reclaim(tick, limit, true);
    }
    if let Ok(mut pool) = STAGING.try_lock() {
        let staging_limit = if crate::residency::critical_commit() {
            0
        } else if pressure {
            1
        } else {
            limit
        };
        pool.reclaim(tick, staging_limit, true);
    }
    // The blocks of textures in the PC's memory keep spares of their own,
    // by the PC's pressure and not the card's ([`pc::sweep`]).
    pc::sweep(tick, pressure);
    // And the blocks of upload memory for lists, whose spares are the old
    // scratch chunks' limit, by the PC's pressure too ([`upload::sweep`]).
    upload::sweep(pressure);
}

fn spares(memory: Option<[u64; 4]>, keep: bool, over_budget: bool) -> usize {
    match memory {
        // Over the budget the layer follows: no empty block stays, each one
        // given back is card memory the system can have again.
        _ if over_budget => 0,
        Some([budget, used, ..]) if keep && u128::from(used) * 100 < u128::from(budget) * 85 => SPARE_KEPT,
        _ => SPARE,
    }
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
    /// Whether a block may be made ([`gate`]), and whether the fullest
    /// block with room is taken first ([`fullest`]).
    grow: Grow,
    fullest: bool,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0, grow: Grow::Yes, fullest: false };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        Ripe {
            started,
            finished,
            ahead: ahead().min(SPARES.load(Ordering::Relaxed)),
            grow: Grow::Yes,
            // (While the card is over its budget the emptiest block drains:
            // `crate::budget`.)
            fullest: fullest() || crate::budget::following(),
        }
    }

    /// Whether a piece of `len` bytes is cut from a block at all, in blocks
    /// that keep `guard` bytes at their end uncut ([`Pool::guard`]).
    fn pooled(self, len: u64, guard: u64) -> bool {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        len != 0 && len <= if self.ahead > 0 { BLOCK } else { BLOCK / 2 } && len <= BLOCK - guard
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch.
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]))
    }

    /// The lowest place for `len` bytes at a multiple of `align`.
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    fn give(&mut self, mut start: u64, mut len: u64) {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The bytes pieces are cut from: [`BLOCK`] less the guard at its end
    /// ([`guard_for`]).
    usable: u64,
    /// The bytes of `free`.
    room: u64,
    /// The smallest piece (bytes, alignment) its free ranges had no place
    /// for since one last came free in it (as [`Pool::no_fit`]): a block
    /// nearly full is asked first ([`fullest`]), and was looked through
    /// for every piece.
    no_fit: Option<(u64, u64)>,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
}

struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back, and when each may be used again.
    resting: VecDeque<(u64, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    retry_growth_at: u64,
    /// The bytes at the end of each block made from now on that are never
    /// cut ([`guard_for`]; the blocks made before keep theirs, `Block::usable`).
    guard: u64,
    /// The smallest piece (bytes, alignment) that fitted no block since a
    /// piece last came free or a block was made: one as long and as aligned
    /// fits none either and is not looked for again ([`gate`]: a texture
    /// that waits asks again and again).
    no_fit: Option<(u64, u64)>,
    /// Blocks given back since the start, and of them those given back while
    /// the card was over its budget and the layer followed it
    /// ([`crate::budget`]).
    given: u64,
    given_over: u64,
    /// The block each live texture lies in, by the texture's pointer: kept
    /// only while the layer follows the budget ([`crate::budget`]), for the
    /// sweep to take the copies of the emptiest blocks first ([`held_in`]).
    owners: BTreeMap<usize, usize>,
    /// How many empty blocks the pool keeps, if it has a number of its own;
    /// else [`SPARES`], the card's. (The blocks of the PC's memory are not the
    /// card's: [`pc`].)
    spares: Option<&'static AtomicUsize>,
}

/// What a block of a pool is made of: its size, [`BLOCK`] unless it was made
/// smaller (a block of staging the host would not give whole:
/// [`StagingGrowth`]).
trait Memory {
    fn bytes(&self) -> u64 {
        BLOCK
    }
}

impl Memory for ID3D12Heap {}

#[cfg(test)]
impl Memory for u32 {}

#[cfg(test)]
impl Memory for u64 {}

#[cfg(test)]
impl Memory for i32 {}

impl<B: Clone + Memory> Pool<B> {
    const fn new(most: usize) -> Pool<B> {
        Pool { blocks: Vec::new(), resting: VecDeque::new(), spare: 0, most, retry_growth_at: 0, guard: 0, no_fit: None, given: 0, given_over: 0, owners: BTreeMap::new(), spares: None }
    }

    /// A pool that keeps the empty blocks `spares` says (at most `most`),
    /// whatever the card's memory says ([`SPARES`]).
    const fn with_spares(most: usize, spares: &'static AtomicUsize) -> Pool<B> {
        let mut pool = Pool::new(most);
        pool.spares = Some(spares);
        pool
    }

    /// The bytes of the blocks pieces are cut from (each less its guard).
    fn usable(&self) -> u64 {
        self.blocks.iter().flatten().map(|b| b.usable).sum()
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty. Whether a block may be made at all is
    /// `ripe.grow` ([`gate`]): decided by the caller before it took the
    /// pool's lock, so that nothing here asks anything outside the pool.
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        if !ripe.pooled(len, self.guard) {
            return None;
        }
        self.rested(now);
        // Known to fit no block there is ([`Pool::no_fit`]).
        let known = self.no_fit.is_some_and(|(l, a)| len >= l && align >= a);
        let mut found = None;
        if known {
            // Not looked for.
        } else if ripe.fullest {
            // The fullest block with room first ([`fullest`]); of two as
            // full, the first.
            let fits = |b: &&Block<B>| ripe.is(b) && b.room >= len && !b.no_fit.is_some_and(|(l, a)| len >= l && align >= a);
            let mut order: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| b.as_ref().filter(fits).map(|b| (b.room, i))).collect();
            order.sort_unstable();
            for (_, i) in order {
                let Some(block) = self.blocks[i].as_mut() else { continue };
                if let Some(start) = block.free.take(len, align) {
                    found = Some((i, start));
                    break;
                }
                block.no_fit = Some(smaller(block.no_fit, len, align));
            }
        } else {
            for (i, block) in self.blocks.iter_mut().enumerate() {
                if let Some(block) = block
                    && ripe.is(block)
                    && let Some(start) = block.free.take(len, align)
                {
                    found = Some((i, start));
                    break;
                }
            }
        }
        if found.is_none() && !known && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        // A failed 64 MiB block must not trigger another driver call for each
        // small texture. Existing free ranges remain usable during backoff.
        let (i, start) = match found {
            Some(found) => found,
            None => {
                if !known {
                    // (Every block was looked at: all are ripe without
                    // blocks ahead, and with them the oldest were asked.)
                    self.no_fit = Some(smaller(self.no_fit, len, align));
                }
                // No block without room on the card for a texture that can
                // wait ([`gate`]).
                if ripe.grow == Grow::No {
                    return None;
                }
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        if let Some(block) = self.blocks[i].as_mut() {
            block.room = block.room.saturating_sub(len);
        }
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            let empty = self.blocks.iter().flatten().filter(|b| b.free.whole(b.usable)).count();
            // (None ahead without room on the card: [`gate`].)
            if empty < ripe.ahead
                && ripe.grow == Grow::Yes
                && let Some(memory) = self.grow(now, &mut make)
            {
                self.add(memory, ripe.started);
            }
        }
        let block = self.blocks[i].as_mut()?;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        if guard_hit(self.guard, start + len, block.usable) {
            GUARD_STATS[1].fetch_add(1, Ordering::Relaxed);
        }
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if now < self.retry_growth_at {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.retry_growth_at = now.saturating_add(500);
        }
        block
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        let usable = memory.bytes().saturating_sub(self.guard);
        if self.guard > 0 {
            GUARD_STATS[0].fetch_add(1, Ordering::Relaxed);
        }
        self.blocks[i] = Some(Block {
            memory,
            free: Ranges::new(usable),
            usable,
            room: usable,
            no_fit: None,
            used_to: 0,
            made,
            since: crate::host::now_ms(),
        });
        self.no_fit = None;
        i
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.resting.push_back((now + REST, piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        let limit = self.spares.unwrap_or(&SPARES).load(Ordering::Relaxed);
        self.reclaim(now, limit, false);
    }

    fn reclaim(&mut self, now: u64, limit: usize, sweep: bool) {
        let mut any = false;
        while let Some(&(ready, piece)) = self.resting.front()
            && ready <= now
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                block.room += piece.len;
                block.no_fit = None;
                any |= block.free.whole(block.usable);
            }
            self.no_fit = None;
        }
        // (Without a piece given back too, once there is less room.)
        let most = limit.min(self.most);
        let previous = std::mem::replace(&mut self.spare, most);
        if sweep || any || most < previous {
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(b.usable)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                        self.given += 1;
                        if crate::budget::following() {
                            self.given_over += 1;
                        }
                    }
                }
            }
        }
    }

    /// The texture `raw` lies in block `block`.
    fn own(&mut self, raw: usize, block: usize) {
        self.owners.insert(raw, block);
    }

    /// The texture `raw` is gone.
    fn disown(&mut self, raw: usize) {
        if !self.owners.is_empty() {
            self.owners.remove(&raw);
        }
    }

    /// The bytes held (not free: pieces given back count until they have
    /// rested) in the block of each of the textures `raws`; `None` for one
    /// that lies in no block of ours.
    fn held_in(&self, raws: &[usize]) -> Vec<Option<u64>> {
        raws.iter()
            .map(|raw| {
                let block = self.blocks.get(*self.owners.get(raw)?)?.as_ref()?;
                Some(block.usable.saturating_sub(block.room))
            })
            .collect()
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// Lets go of all the empty blocks, whatever the pool keeps; the bytes
    /// freed.
    fn drop_empty(&mut self, now: u64) -> u64 {
        let before = self.usable();
        self.reclaim(now, 0, true);
        before.saturating_sub(self.usable())
    }

    /// The blocks, and how many of them pieces take less than half of.
    fn occupancy(&self) -> [u64; 2] {
        let sparse = self.blocks.iter().flatten().filter(|b| b.free.0.values().sum::<u64>() > BLOCK / 2).count();
        [self.blocks() as u64, sparse as u64]
    }
}

/// [`Pool::occupancy`] of the blocks of textures, for the log.
pub(crate) fn texture_occupancy() -> [u64; 2] {
    lock(&TEXTURES).occupancy()
}

/// The bytes of a block of textures.
pub(crate) const TEXTURE_BLOCK: u64 = BLOCK;

/// A mapped upload buffer's memory: the buffer, its mapping and its bytes.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8, u64);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

impl Memory for Upload {
    fn bytes(&self) -> u64 {
        self.2
    }
}

/// How long a size of block of staging that was made after a refusal of
/// 64 MiB stays the one asked for first (ms).
const GROWTH_BACKOFF_MS: u64 = 500;

/// The size of the blocks of staging made now: 64 MiB, or less for a while
/// after the system refused one for want of memory. From NVIDIA's fork
/// (`da27f2ca`, texture staging retried with smaller blocks).
#[derive(Clone, Copy, PartialEq, Eq)]
struct StagingGrowth {
    preferred: u64,
    retry_full_at: u64,
}

impl StagingGrowth {
    /// Makes a block with `make(size)`: 64 MiB, or the smaller size that was
    /// made last while the backoff lasts, or just what `bytes` need
    /// (rounded to 64 KiB, then to a power of two). Refused for want of
    /// memory (`E_OUTOFMEMORY`) above that, the size is halved (down to
    /// 16 MiB; then straight to what `bytes` need) and tried again; any other
    /// error ends it. Returns what `make` gave and the size it was made at,
    /// or the error and the last size tried.
    fn make<T>(
        &mut self,
        bytes: u64,
        now: u64,
        mut make: impl FnMut(u64) -> windows::core::Result<T>,
    ) -> Result<(T, u64), (u64, windows::core::Error)> {
        let minimum = bytes.next_multiple_of(64 << 10);
        let mut size = if now >= self.retry_full_at {
            BLOCK
        } else if self.preferred >= minimum {
            self.preferred
        } else {
            minimum.next_power_of_two()
        };
        let starting_size = size;
        loop {
            match make(size) {
                Ok(memory) => {
                    if size < starting_size {
                        self.preferred = size;
                        self.retry_full_at = now.saturating_add(GROWTH_BACKOFF_MS);
                    }
                    return Ok((memory, size));
                }
                Err(error) if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY && size > minimum => {
                    size = if size > (16 << 20) { (size / 2).max(minimum) } else { minimum };
                }
                Err(error) => return Err((size, error)),
            }
        }
    }
}

static STAGING_GROWTH: Mutex<StagingGrowth> = Mutex::new(StagingGrowth { preferred: BLOCK, retry_full_at: 0 });

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT));
static STAGING: Mutex<Pool<Upload>> = Mutex::new(Pool::new(STAGING_KEPT));

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    lock(&TEXTURES).usable().saturating_sub(HELD.load(Ordering::Relaxed))
}

/// The bytes at the end of each block of textures that are never cut while
/// textures at multiples of 4 KiB are placed ([`small_placement`]).
///
/// The device losses that kept that placement off read up to 8 KiB past a
/// small texture's piece ([`small_placement`]). Between pieces such a read
/// lands in the next one's memory; at a block's end it would leave the heap.
/// With the last 64 KiB of each block left uncut it stays in the block. From
/// Victoire's `7e90e6f` (`Pool::guarded`, for its blocks of small textures),
/// with `b9673e3` and `1714920`.
const GUARD: u64 = 64 << 10;

/// How far past a small texture's piece the card was seen to read.
const OVERREAD: u64 = 8 << 10;

/// The guard of the blocks made now: [`GUARD`] with small textures at
/// multiples of 4 KiB (`small`), else none (every texture at multiples of
/// 64 KiB, as before: nothing reads past a piece then).
fn guard_for(small: bool) -> u64 {
    if small { GUARD } else { 0 }
}

/// Whether a piece that ends at `end` in a block of `usable` bytes may be
/// read past by [`OVERREAD`] bytes into the guard: it stands next to it.
fn relies_on_guard(end: u64, usable: u64) -> bool {
    usable < BLOCK && end + OVERREAD > usable
}

/// [`relies_on_guard`] in a pool whose blocks keep a `guard`: a pool that keeps
/// none (the PC's blocks, made smaller than [`BLOCK`] by `VICTORY_PC_BLOCK_MB`,
/// and the blocks of staging made smaller) has no piece that relies on one,
/// however short its block is of [`BLOCK`].
fn guard_hit(guard: u64, end: u64, usable: u64) -> bool {
    guard > 0 && relies_on_guard(end, usable)
}

/// Since the start: blocks made with a guard, pieces cut at a guarded
/// block's end (within [`OVERREAD`] of it: the reads past them that the
/// guard keeps in the heap), textures placed at multiples of 4 KiB and
/// their bytes.
static GUARD_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Lets go of every block of staging nothing holds a piece of (and of the
/// pieces given back that have rested enough to be free): memory of the PC
/// for a retry after `E_OUTOFMEMORY`. The bytes freed; 0 if the pool is in
/// use by this very thread (a block of staging is being made).
pub(crate) fn free_staging_spares() -> u64 {
    let staging = match STAGING.try_lock() {
        Ok(mut pool) => pool.drop_empty(now()),
        Err(_) => 0,
    };
    // And the empty blocks of textures in the PC's memory, which is the PC's
    // memory too ([`pc`]), and those of upload memory for lists ([`upload`]).
    staging + pc::free_spares() + upload::free_spares()
}

/// Bytes of the pieces of textures given back that still rest ([`REST`]):
/// they lie free in the blocks in a moment, and the card's use does not show
/// it until blocks are let go.
pub(crate) fn resting_bytes() -> u64 {
    lock(&TEXTURES).resting.iter().map(|(_, piece)| piece.len).sum()
}

/// The bytes held in the block of each of the textures `raws` (their
/// pointers), `None` for one that lies in no block: the sweep that follows a
/// falling budget takes the copies of the emptiest blocks first
/// ([`crate::budget`]; the blocks are noted only while it is on).
pub(crate) fn blocks_held(raws: &[usize]) -> Vec<Option<u64>> {
    lock(&TEXTURES).held_in(raws)
}

/// Whether a new block of textures is made only while the card has room for
/// it (`VICTORY_POOL_GATE`; `0`: whenever no block has room, as before it
/// existed).
///
/// A block is 64 MiB and goes back to the card only when its last texture
/// does ([`Pool::reclaim`]). The texture queue and the sweep
/// (`crate::resource::room`, `let_go_idle`) weigh the card's use *less the
/// free part of the blocks*, so whenever a texture fitted no free piece
/// (pieces rest for 2.5 s, and a large texture wants one unbroken range) a
/// new block was made beside them and the card's use went up for good: the
/// original's run stood 0.8 to 1.0 GB over its budget for seven minutes with
/// 1.5 to 2.6 GB free inside the blocks, frames of 162 ms where sessions
/// under the budget had 90; here the card sat at 5,214 to 5,418 MB of 5,180.
/// With the gate a block is made only while the card's whole use, with that
/// block and with what is still to come of render targets and buffer copies,
/// stays under the queue's line (`crate::resource::block_room`). Without that
/// room a texture goes into a free piece of a block there is, or it waits:
/// the texture pass leaves its slot due (`draw.rs` `heap_textures`; the slot
/// shows what it showed), and the queue and the sweep then go by the free part
/// of the blocks (`crate::resource::weighed`). A texture that cannot wait (a
/// draw reads it through a table now, or a bake) still gets its block
/// ([`BLOCKS`] counts those). Nothing is moved, and nothing is given back
/// that was not before.
///
/// From fxceless/victory-fork `2eade68`. Decided before the pool's lock is
/// taken ([`texture`]): the decision asks the system and the title's memory
/// books, and a notice in the log asked the pool, which `texture` held (the
/// earlier port of this switch waited for itself there).
pub(crate) fn gate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_GATE").is_none_or(|v| v != "0"))
}

/// Whether new blocks are held back at all: by the gate, or while the card is
/// over its budget and the layer follows it ([`crate::budget`]).
pub(crate) fn gating() -> bool {
    gate() || crate::budget::on()
}

/// Whether a piece is cut from the fullest block that has room for it
/// (`VICTORY_POOL_FULLEST=1`; off unless set, as the original's launcher
/// keeps it: it changes how often an empty block goes back to the card).
///
/// Once no block can be made ([`gate`]) the blocks there are must do. A
/// block that holds little gets nothing new while a fuller one has room: it
/// keeps its long free ranges for the large textures, and it empties as its
/// textures go, and an empty block goes back to the card by the rule there
/// was ([`Pool::reclaim`]). From the first block with room, every block got
/// small textures into its holes and stayed. While the card is over its
/// budget and the layer follows it, this is on whatever the switch says
/// ([`Ripe::now`]).
fn fullest() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_FULLEST").is_some_and(|v| v == "1"))
}

/// What had no place: `known` if a piece of `len` bytes at `align` would
/// have none where that had none, else this one.
fn smaller(known: Option<(u64, u64)>, len: u64, align: u64) -> (u64, u64) {
    match known {
        Some((l, a)) if l <= len && a <= align => (l, a),
        _ => (len, align),
    }
}

/// Whether a block may be made for a piece that fits none ([`gate`]).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grow {
    /// The card has room: as before, and blocks ahead too.
    Yes,
    /// It has none, and the texture cannot wait: a block for it, none ahead.
    Must,
    /// It has none, and the texture can wait ([`waiting`]): no block.
    No,
}

/// [`Grow`] for a texture, by whether the card has room for a block
/// (`room`) and whether the texture can wait (`can_wait`).
fn grow_for(room: bool, can_wait: bool) -> Grow {
    match (room, can_wait) {
        (true, _) => Grow::Yes,
        (false, false) => Grow::Must,
        (false, true) => Grow::No,
    }
}

/// Since the start: blocks of textures made; times a block was not made for
/// want of room on the card (a texture then waited); blocks made without
/// that room for a texture that could not wait.
pub(crate) static BLOCKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const MADE: usize = 0;
const NOT_MADE: usize = 1;
const PAST: usize = 2;

/// Whether the card has room for a new block of textures
/// (`crate::resource::block_room`), as it was at most a tenth of a second
/// ago; always where nothing holds blocks back ([`gating`]).
fn may_grow() -> bool {
    if !gating() {
        return true;
    }
    // The tenth of a second of the last asking, counted from 1, and its
    // answer in the lowest bit (as `crate::resource::room_lately`).
    static LAST: AtomicU64 = AtomicU64::new(0);
    let tenth = now() / 100 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last >> 1 == tenth {
        return last & 1 != 0;
    }
    let room = crate::resource::block_room(crate::host::host().and_then(|h| h.video_memory()));
    LAST.store((tenth << 1) | u64::from(room), Ordering::Relaxed);
    room
}

thread_local! {
    /// The texture being made on this thread can wait for a place
    /// ([`waiting`]), and the last one asked for did ([`waits`]).
    static CAN_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static WAITED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `make`, which may make a host texture that can wait: if no block
/// has a place for it and the card has no room for a new block ([`gate`]),
/// it is not made, and the second value returned says so. Only the pass
/// over textures picked by index asks this way: it leaves the slot due.
pub(crate) fn waiting<T>(make: impl FnOnce() -> T) -> (T, bool) {
    let was = CAN_WAIT.replace(true);
    WAITED.set(false);
    let made = make();
    CAN_WAIT.set(was);
    (made, WAITED.replace(false))
}

/// Within [`waiting`]: whether the texture this thread just asked a block
/// for ([`texture`]) was not made for want of a place. (False outside it.)
pub(crate) fn waits() -> bool {
    WAITED.get()
}

/// For the log: the blocks of textures and the bytes of them free now; by
/// how full each is, the blocks that hold under a quarter of a block, a
/// quarter to a half, a half to three quarters, and more, each with the
/// bytes those blocks hold; the blocks given back to the card since the
/// start, and of them while the card was over its budget and the layer
/// followed it. (A piece given back counts as held until it has rested.)
pub(crate) fn fill() -> [u64; 12] {
    let pool = lock(&TEXTURES);
    let mut f = [0u64; 12];
    for block in pool.blocks.iter().flatten() {
        let holds = block.usable.saturating_sub(block.room);
        f[0] += 1;
        f[1] += block.room;
        let quarter = (holds * 4 / block.usable.max(1)).min(3) as usize;
        f[2 + 2 * quarter] += 1;
        f[3 + 2 * quarter] += holds;
    }
    f[10] = pool.given;
    f[11] = pool.given_over;
    f
}

/// The log's line of the gate, every five seconds, with the card's memory as
/// `Host::video_memory` gives it: the blocks and how full they are, what a
/// new block is weighed by and the answer, and what the gate did since the
/// start (`no_place`: looks of the pass over textures picked by index at a
/// slot that found no place, since the last line and since the start).
pub(crate) fn gate_line(memory: Option<[u64; 4]>, no_place: [u64; 2]) -> String {
    let state = match (gate(), crate::budget::on()) {
        (true, _) => "",
        (false, false) => " (VICTORY_POOL_GATE=0: a block is made whenever none has room)",
        (false, true) => " (VICTORY_POOL_GATE=0: held back only while the card is over its budget)",
    };
    let [n, free, q0, h0, q1, h1, q2, h2, q3, h3, given, given_over] = fill();
    let [made, not_made, past] = BLOCKS.each_ref().map(|b| b.load(Ordering::Relaxed));
    let new = match crate::resource::room_terms(memory) {
        Some([_, used, _, buffers, _, _, _, to_come, _, line]) => {
            let why = crate::resource::block_room_why(memory);
            format!(
                "a new block: {used} MB in use + 64 MB + {buffers} MB kept for card copies of title buffers + {to_come} MB of render \
                 targets still to come = {} MB against the line of {line} MB: {}",
                used + 64 + buffers + to_come,
                why.says()
            )
        }
        None => "a new block: the card's memory is not weighed (no budget from the system, or VICTORY_TEXTURE_BUDGET_MB)".to_owned(),
    };
    format!(
        "texture blocks{state}: {n} blocks ({} MB), {} MB of them free; by how full: {q0} under a quarter (they hold {} MB), {q1} up to a \
         half ({} MB), {q2} up to three quarters ({} MB), {q3} fuller ({} MB); {new}; since the start {made} blocks made, {not_made} asks \
         for a block turned down for want of room, {past} blocks made without room for textures that could not wait, {given} given back \
         ({given_over} of them while over the budget); textures waiting for a place: {} looks since the last line, {} since the start",
        n * (BLOCK >> 20),
        free >> 20,
        h0 >> 20,
        h1 >> 20,
        h2 >> 20,
        h3 >> 20,
        no_place[1],
        no_place[0]
    )
}

/// The log's line of small textures and the guard at the end of the blocks
/// they are cut from, every five seconds.
pub(crate) fn guard_line() -> String {
    let [blocks, hits, small, bytes] = GUARD_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
    format!(
        "small textures at multiples of 4 KiB (VICTORY_POOL_SMALL): {}; {small} placed so far ({} MB of pieces); the last {} KiB of each \
         block made while it is on stay uncut: {blocks} blocks made so, {hits} pieces cut within {} KiB of such an end (the reads past \
         them the guard keeps inside the heap)",
        if small_placement() { "on" } else { "off, every texture at multiples of 64 KiB" },
        bytes >> 20,
        GUARD >> 10,
        OVERREAD >> 10
    )
}

/// For the memory line: blocks of textures and of staging buffers, in MiB.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 2] {
    [lock(&TEXTURES).blocks() as u64 * (BLOCK >> 20), lock(&STAGING).blocks() as u64 * (BLOCK >> 20)]
}

/// Part of a block of mapped upload memory, back in the pool when dropped.
pub(crate) struct StagingPiece(Piece);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        lock(&STAGING).give(self.0, now());
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return None;
    }
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let (piece, memory, again) = lock(&STAGING).take(bytes, 512, now(), || {
        // Only gate speculative bindless prefetch on staging-pool growth
        // headroom; table-bound textures and decoration bakes are sampled
        // immediately and would otherwise read uninitialized/reused VRAM.
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        // Refused for want of memory, a smaller block is tried (down to what
        // `bytes` need), and the size that was made is asked for first for a
        // while ([`StagingGrowth`]).
        let mut growth = *lock(&STAGING_GROWTH);
        let made = growth.make(bytes, now(), |size| host.try_upload_buffer(size));
        match made {
            Ok(((buffer, data), size)) => {
                if size < BLOCK {
                    crate::host::OOM[2].fetch_add(1, Ordering::Relaxed);
                    crate::host::OOM[3].fetch_add(BLOCK - size, Ordering::Relaxed);
                }
                *lock(&STAGING_GROWTH) = growth;
                crate::host::name(&buffer, || "staging of textures (a block)".into());
                Some(Upload(buffer, data, size))
            }
            Err((size, error)) => {
                crate::host::Host::report_upload_error(size, &error);
                None
            }
        }
    })?;
    let owned = StagingPiece(piece);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
    /// The texture's pointer, as [`Pool::owners`] has it.
    raw: usize,
    /// The piece lies in a block of the PC's memory ([`pc`]), not of the
    /// card's.
    pc: bool,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            if gone.pc {
                pc::given_back(gone.piece);
            } else {
                HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
                let mut pool = lock(&TEXTURES);
                pool.give(gone.piece, now());
                pool.disown(gone.raw);
            }
        }
        left
    }
}

/// Whether textures of 64 KiB and less are placed at multiples of 4 KiB in
/// their block, where the host allows it (as before; `VICTORY_POOL_SMALL=0`:
/// at multiples of 64 KiB, as every other texture).
///
/// Ported from Belobug/VIctory-Belobug-AMD c278f0d, where 64 KiB multiples
/// are the default: the two device losses of the night of 2026-11-25 with
/// the pool in that fork's report (runs steps-ab2 and start-3) faulted in
/// the same kind of texture: 256x256, block-compressed, 7 levels, placed at
/// a 4 KiB multiple that is no 64 KiB one (offsets 0x406000 and 0x3fe6000 of
/// their blocks), never used before, read by the card the moment its slot
/// was made; the descriptor's base of both lies 0xa000 into the piece, on a
/// 64 KiB multiple, and its first level of 32 KiB from there ends 0x2000
/// past the piece. Why the card faulted there is not proven; textures at
/// 64 KiB multiples have none of that, for some memory (at most 60 KiB a
/// small texture).
fn small_placement() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_POOL_SMALL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SMALL").is_none_or(|v| v != "0"))
}

/// Diagnostics: whether the card reads a pooled texture inside the piece it
/// was placed in. A block's address is taken as the lowest of its textures'
/// descriptor bases less their pieces' starts (a texture's first level may
/// lie past its piece's start, never before it); a texture whose first level
/// the card would read from past its piece's end is said loudly. (Ported
/// from Belobug/VIctory-Belobug-AMD c278f0d.)
#[cfg(feature = "diagnostics")]
fn where_the_card_reads(heap: &ID3D12Heap, texture: &ID3D12Resource, piece: Piece) {
    static BLOCKS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
    static SAID: AtomicU64 = AtomicU64::new(0);
    let Some(base) = crate::book::address(texture) else { return };
    let Some(seen) = base.checked_sub(piece.start) else { return };
    let raw = heap.as_raw() as usize;
    let block = {
        let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        match blocks.iter_mut().find(|b| b.0 == raw) {
            Some(b) => {
                b.1 = b.1.min(seen);
                b.1
            }
            None => {
                if blocks.len() >= 4096 {
                    blocks.remove(0);
                }
                blocks.push((raw, seen));
                seen
            }
        }
    };
    let into = base - block - piece.start;
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    // The first level's bytes, as a copy would have them.
    let mut level = 0u64;
    if let Some(host) = crate::host::made_host() {
        // SAFETY: plain query of a valid description.
        unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, None, None, None, Some(&raw mut level)) };
    }
    if into + level > piece.len {
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 50 || n.is_power_of_two() {
            tracing::error!(
                times = n,
                base = format_args!("{base:#x}"),
                piece_start = format_args!("{:#x}", piece.start),
                piece_len = format_args!("{:#x}", piece.len),
                into = format_args!("{into:#x}"),
                first_level_bytes = format_args!("{level:#x}"),
                width = desc.Width,
                height = desc.Height,
                levels = desc.MipLevels,
                format = desc.Format.0,
                "POOL: the card reads a pooled texture's first level past the end of the piece it was placed in"
            );
        }
    }
    // Every placement offset and where the first level lies, a few of them.
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    if into > 0 && SHOWN.fetch_add(1, Ordering::Relaxed) < 40 {
        tracing::info!(
            into = format_args!("{into:#x}"),
            piece_start = format_args!("{:#x}", piece.start),
            piece_len = format_args!("{:#x}", piece.len),
            width = desc.Width,
            height = desc.Height,
            levels = desc.MipLevels,
            format = desc.Format.0,
            alignment = desc.Alignment,
            "pool: a texture's first level lies past its piece's start"
        );
    }
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let raw = texture.as_raw() as usize;
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|r| r.1 + 1000 < now) {
            recent.pop_front();
        }
        recent.push_back((raw, now));
    }
    if !crate::descriptor::host::show_new_later() {
        return;
    }
    let begun = crate::host::submissions().0;
    NEWEST_BEGUN.fetch_max(begun, Ordering::Relaxed);
    let mut unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    let finished = crate::host::submissions().1;
    // Those every submission begun before them has left behind are no
    // one's concern any more (and a raw pointer may come again).
    unseen.retain(|_, b| *b > finished);
    unseen.insert(raw, begun);
}

/// Pooled textures made while submissions begun before them may still run:
/// the submissions begun when each was made (with
/// `crate::descriptor::host::show_new_later` only). Ported from
/// Belobug/VIctory-Belobug-AMD 4cd2d13.
static UNSEEN: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, u64>>> = std::sync::LazyLock::new(Default::default);
/// The newest of those numbers (nothing to look up once it has finished).
static NEWEST_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Whether a texture was made in a block while a submission begun before
/// it may still run ([`begun_before`]).
fn any_unseen() -> bool {
    NEWEST_BEGUN.load(Ordering::Relaxed) > crate::host::submissions().1
}

/// The submissions begun when `texture` was made in a block, if one of
/// those may still be on the card: lists already sent then must not find it
/// in a slot they read by index (`crate::descriptor::host::show_new_later`).
/// Every device loss with the pool in the report of
/// Belobug/VIctory-Belobug-AMD (runs n08, n11, n15, steps-ab2, start-3 and a
/// user's play-1125-2107) was a page fault at the first byte of a texture
/// made that very millisecond, its title slot changed "at once" while lists
/// sent before it read that slot by index.
pub(crate) fn begun_before(texture: &ID3D12Resource) -> Option<u64> {
    if !any_unseen() {
        return None;
    }
    let finished = crate::host::submissions().1;
    let raw = texture.as_raw() as usize;
    let unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    unseen.get(&raw).copied().filter(|&begun| begun > finished)
}

/// Makes `texture` give `piece` back when the last reference to it goes.
fn give_back_with(texture: &ID3D12Resource, piece: Piece, pc: bool) {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    let raw = texture.as_raw() as usize;
    let made = Box::into_raw(Box::new(Reclaim { methods: &RECLAIM.0, references: AtomicU32::new(1), piece, raw, pc }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive.
            std::mem::forget(object);
        }
    }
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    WAITED.set(false);
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most) and [`small_placement`] says so: 64 KiB
    // each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = if small_placement() { u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) } else { 0 };
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    if d.Alignment == u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) {
        GUARD_STATS[2].fetch_add(1, Ordering::Relaxed);
        GUARD_STATS[3].fetch_add(info.SizeInBytes, Ordering::Relaxed);
    }
    // Whether a block may be made for it if it fits none ([`gate`]): decided
    // here, before the pool's lock is taken, and handed to the pool as a
    // value.
    let mut ripe = Ripe::now();
    ripe.grow = grow_for(may_grow(), CAN_WAIT.get());
    // Blocks made now keep the last 64 KiB uncut while small textures are
    // placed at multiples of 4 KiB ([`guard_for`]).
    let guard = guard_for(small_placement());
    let taken = {
        let mut pool = lock(&TEXTURES);
        pool.guard = guard;
        pool.take_ripe(info.SizeInBytes, info.Alignment.max(1), now(), ripe, || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            tracing::warn!(error = %e, "no block of texture memory");
        }
        if let Some(h) = &heap
            && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
        {
            tracing::warn!(error = %e, "a block of texture memory is not resident");
            return None;
        }
        if heap.is_some() {
            BLOCKS[MADE].fetch_add(1, Ordering::Relaxed);
            if ripe.grow == Grow::Must {
                let n = BLOCKS[PAST].fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!(
                        "blocks of textures made without room on the card, for textures that could not wait (read through a table \
                         now, or baked): {n}"
                    );
                }
            }
        }
        heap
        })
    };
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let Some((piece, heap, again)) = taken else {
        // Not made for want of a place (and not for its size): it waits.
        if ripe.grow == Grow::No && ripe.pooled(info.SizeInBytes, guard) {
            BLOCKS[NOT_MADE].fetch_add(1, Ordering::Relaxed);
            if crate::budget::following() {
                crate::budget::DONE[crate::budget::NO_BLOCK].fetch_add(1, Ordering::Relaxed);
            }
            WAITED.set(true);
        }
        return None;
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            give_back_with(&made, piece, false);
            if crate::budget::on() {
                lock(&TEXTURES).own(made.as_raw() as usize, piece.block);
            }
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                where_the_card_reads(&heap, &made, piece);
                crate::book::block(&heap, &made, piece.start, BLOCK);
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            lock(&TEXTURES).give(piece, now());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        assert_eq!(spares(Some([100, 84, 0, 0]), true, false), SPARE_KEPT);
        assert_eq!(spares(Some([100, 85, 0, 0]), true, false), SPARE);
        assert_eq!(spares(Some([100, 10, 0, 0]), false, false), SPARE);
        assert_eq!(spares(None, true, false), SPARE);
    }

    #[test]
    fn staging_makes_a_smaller_block_after_out_of_memory_and_asks_for_it_first_for_a_while() {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        let mib = 1 << 20;
        let mut attempts = Vec::new();
        let mut growth = StagingGrowth { preferred: BLOCK, retry_full_at: 0 };
        let (made, at) = growth
            .make(8 * mib, 0, |size| {
                attempts.push(size);
                if size > 16 * mib { Err(E_OUTOFMEMORY.into()) } else { Ok(size) }
            })
            .unwrap();
        assert_eq!(attempts, [64 * mib, 32 * mib, 16 * mib]);
        assert_eq!((made, at), (16 * mib, 16 * mib));
        // Within the backoff the size that was made is asked for first; after it, 64 MiB again.
        assert_eq!(growth.make(8 * mib, 100, Ok).unwrap().1, 16 * mib);
        assert_eq!(growth.make(8 * mib, 500, Ok).unwrap().1, BLOCK);
    }

    #[test]
    fn staging_only_retries_out_of_memory_and_keeps_room_for_the_request() {
        use windows::Win32::Foundation::{E_INVALIDARG, E_OUTOFMEMORY};
        let mib = 1 << 20;
        let mut attempts = Vec::new();
        let mut growth = StagingGrowth { preferred: BLOCK, retry_full_at: 0 };
        // Refused every time: 64, 32, then what 17 MiB need, and no smaller.
        let (size, error) = growth
            .make::<()>(17 * mib, 0, |size| {
                attempts.push(size);
                Err(E_OUTOFMEMORY.into())
            })
            .unwrap_err();
        assert_eq!((size, error.code()), (17 * mib, E_OUTOFMEMORY));
        assert_eq!(attempts, [64 * mib, 32 * mib, 17 * mib]);
        // Another error is not retried.
        attempts.clear();
        let (size, error) = growth
            .make::<()>(mib, 0, |size| {
                attempts.push(size);
                Err(E_INVALIDARG.into())
            })
            .unwrap_err();
        assert_eq!((size, error.code()), (64 * mib, E_INVALIDARG));
        assert_eq!(attempts, [64 * mib]);
    }

    #[test]
    fn a_block_made_smaller_has_its_own_bytes() {
        #[derive(Clone)]
        struct Part(u64);
        impl Memory for Part {
            fn bytes(&self) -> u64 {
                self.0
            }
        }
        let mib = 1 << 20;
        let mut pool: Pool<Part> = Pool::new(STAGING_KEPT);
        let (a, _, _) = pool.take(8 * mib, 512, 0, || Some(Part(16 * mib))).unwrap();
        let (b, _, _) = pool.take(8 * mib, 512, 0, || panic!("it fits the block")).unwrap();
        assert_eq!((a.block, a.start, b.block, b.start), (0, 0, 0, 8 * mib));
        // The block is full at 16 MiB, not at 64: the next piece is in another.
        let (c, _, _) = pool.take(8 * mib, 512, 0, || Some(Part(BLOCK))).unwrap();
        assert_eq!(c.block, 1);
        assert_eq!(pool.usable(), 16 * mib + BLOCK);
        // Everything back: both blocks are empty by their own bytes and go, the bytes told.
        for piece in [a, b, c] {
            pool.give(piece, 0);
        }
        assert_eq!(pool.drop_empty(REST), 16 * mib + BLOCK);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn small_textures_leave_the_end_of_each_block_uncut() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        pool.guard = guard_for(true);
        assert_eq!((GUARD, guard_for(false)), (64 << 10, 0));
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        // 4 KiB pieces: a block holds all of its bytes but the guard; none ends past it.
        let per_block = (BLOCK - GUARD) / 4096;
        let mut taken = Vec::new();
        for _ in 0..per_block + 16 {
            let (piece, block, _) = pool.take(4096, 4096, 0, make).unwrap();
            assert!(piece.start + piece.len <= BLOCK - GUARD, "{piece:?}");
            taken.push((piece, block));
        }
        assert_eq!(made.get(), 2, "the 16 pieces that would have lain in the guard went to a second block");
        assert_eq!(taken.iter().filter(|(_, block)| *block == 1).count() as u64, per_block);
        assert_eq!(pool.usable(), 2 * (BLOCK - GUARD));
        // Not even a piece of a whole block, which an unguarded pool cuts, and no block is made for it.
        let ahead = Ripe { started: 0, finished: 0, ahead: 1, ..Ripe::ALL };
        let before = made.get();
        assert!(pool.take_ripe(BLOCK, 65536, 0, ahead, make).is_none());
        assert_eq!(made.get(), before);
        let mut plain: Pool<u32> = Pool::new(SPARE_KEPT);
        assert!(plain.take_ripe(BLOCK, 65536, 0, ahead, make).is_some());
        assert_eq!(plain.usable(), 2 * BLOCK, "(and one made ahead)");
        // Given back, a block is empty by its usable bytes and goes like any other.
        for (piece, _) in taken {
            pool.give(piece, 0);
        }
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn a_piece_next_to_the_guard_is_counted_as_relying_on_it() {
        let usable = BLOCK - GUARD;
        assert!(relies_on_guard(usable, usable));
        assert!(relies_on_guard(usable - 4096, usable), "a read of 8 KiB past it reaches the guard");
        assert!(!relies_on_guard(usable - OVERREAD, usable), "exactly 8 KiB short: the read ends at the guard's start");
        assert!(!relies_on_guard(usable - (1 << 20), usable));
        // No guard, nothing to rely on.
        assert!(!relies_on_guard(BLOCK, BLOCK));
    }

    /// Without room on the card no block is made for a texture that can
    /// wait: it gets a free piece of a block there is, or none; one that
    /// cannot wait gets its block, and none is made ahead.
    #[test]
    fn no_block_is_made_without_room_for_a_texture_that_can_wait() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let ripe = |grow| Ripe { ahead: 2, grow, ..Ripe::ALL };
        let quarter = BLOCK / 4;
        // With room: a block for it and one ahead each time, as before.
        let (first, _, _) = pool.take_ripe(quarter, 65536, 0, ripe(Grow::Yes), make).unwrap();
        assert_eq!((pool.blocks(), made.get()), (2, 2));
        // Without: the free pieces of the blocks there are, and no block
        // ahead (the second block is the only empty one).
        for _ in 0..7 {
            assert!(pool.take_ripe(quarter, 65536, 0, ripe(Grow::No), make).is_some());
        }
        assert_eq!((pool.blocks(), made.get()), (2, 2));
        // Nothing fits: it waits, and so does every piece as long, without
        // a look at the blocks ([`Pool::no_fit`]); a smaller one is looked
        // for.
        assert!(pool.take_ripe(quarter, 65536, 0, ripe(Grow::No), make).is_none());
        assert_eq!(pool.no_fit, Some((quarter, 65536)));
        assert!(pool.take_ripe(2 * quarter, 65536, 0, ripe(Grow::No), make).is_none());
        assert!(pool.take_ripe(65536, 65536, 0, ripe(Grow::No), make).is_none());
        assert_eq!(pool.no_fit, Some((65536, 65536)));
        assert_eq!((pool.blocks(), made.get()), (2, 2));
        // One that cannot wait gets a block, and none ahead.
        assert!(pool.take_ripe(quarter, 65536, 0, ripe(Grow::Must), make).is_some());
        assert_eq!((pool.blocks(), made.get()), (3, 3));
        assert_eq!(pool.no_fit, None);
        // A piece that came free is found again: the slot that waited gets
        // its texture when it asks after that.
        for _ in 0..3 {
            assert!(pool.take_ripe(quarter, 65536, 0, ripe(Grow::No), make).is_some());
        }
        assert!(pool.take_ripe(quarter, 65536, 0, ripe(Grow::No), make).is_none());
        pool.give(first, 0);
        assert!(pool.take_ripe(quarter, 65536, REST - 1, ripe(Grow::No), make).is_none());
        let (again, _, _) = pool.take_ripe(quarter, 65536, REST, ripe(Grow::No), make).unwrap();
        assert_eq!((again.block, again.start), (first.block, first.start));
        assert_eq!((pool.blocks(), made.get()), (3, 3));
        // Too big for a block is not a wait; nor is one that the guard at
        // the blocks' end leaves no room for.
        assert!(!ripe(Grow::No).pooled(BLOCK + 1, 0));
        assert!(ripe(Grow::No).pooled(BLOCK, 0));
        assert!(!ripe(Grow::No).pooled(BLOCK, GUARD));
        assert!(!Ripe::ALL.pooled(BLOCK, 0));
        assert!(!Ripe::ALL.pooled(0, 0));
    }

    /// A slot that waited asks again after a block is made for another
    /// texture that could not wait, and finds room in it.
    #[test]
    fn a_block_made_for_a_texture_that_could_not_wait_has_room_for_the_ones_that_wait() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let ripe = |grow| Ripe { grow, ..Ripe::ALL };
        let half = BLOCK / 2;
        assert!(pool.take_ripe(half, 65536, 0, ripe(Grow::No), || Some(1)).is_none(), "no block, no piece");
        assert!(pool.take_ripe(half, 65536, 0, ripe(Grow::Must), || Some(1)).is_some());
        assert!(pool.take_ripe(half, 65536, 0, ripe(Grow::No), || Some(2)).is_some(), "the other half of that block");
        assert_eq!(pool.blocks(), 1);
    }

    /// A piece is cut from the fullest block that has room for it, so the
    /// block that holds least empties and goes back; the bytes free in each
    /// block are kept right.
    #[test]
    fn the_fullest_block_with_room_is_taken_first() {
        let mut pool: Pool<u64> = Pool::new(0);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let ripe = Ripe { fullest: true, ..Ripe::ALL };
        let piece = BLOCK / 8;
        // Three full blocks.
        let taken: Vec<Piece> = (0..24).map(|_| pool.take_ripe(piece, 65536, 0, ripe, make).unwrap().0).collect();
        assert_eq!(pool.blocks(), 3);
        // Block 0 keeps one piece, block 1 six, block 2 three.
        let mut kept = Vec::new();
        for (i, p) in taken.into_iter().enumerate() {
            let keep = match p.block {
                0 => i % 8 == 0,
                1 => i % 8 < 6,
                _ => i % 8 < 3,
            };
            if keep {
                kept.push(p);
            } else {
                pool.give(p, 0);
            }
        }
        pool.reclaim(REST, 0, true);
        let rooms = |pool: &Pool<u64>| pool.blocks.iter().map(|b| b.as_ref().map_or(u64::MAX, |b| b.room / piece)).collect::<Vec<_>>();
        assert_eq!(rooms(&pool), [7, 2, 5]);
        // The fullest that has room: block 1 twice, then block 2; block 0,
        // the first, gets nothing while they have room.
        let blocks: Vec<usize> = (0..7).map(|_| pool.take_ripe(piece, 65536, REST, ripe, make).unwrap().0.block).collect();
        assert_eq!(blocks, [1, 1, 2, 2, 2, 2, 2]);
        assert_eq!(rooms(&pool), [7, 0, 0]);
        // A piece too long for the fuller ones goes where it fits.
        assert_eq!(pool.take_ripe(4 * piece, 65536, REST, ripe, make).unwrap().0.block, 0);
        assert_eq!(made.get(), 3);
        // A block with the bytes but no unbroken range for a piece is
        // looked through once for it, until a piece comes free in it.
        let mut holes: Pool<u64> = Pool::new(0);
        let four: Vec<Piece> = (0..4).map(|_| holes.take_ripe(BLOCK / 4, 65536, 0, ripe, || Some(9)).unwrap().0).collect();
        holes.give(four[0], 0);
        holes.give(four[2], 0);
        holes.reclaim(REST, 2, true);
        assert!(holes.take_ripe(BLOCK / 2, 65536, REST, Ripe { grow: Grow::No, ..ripe }, || None).is_none());
        assert_eq!(holes.blocks[0].as_ref().unwrap().no_fit, Some((BLOCK / 2, 65536)));
        holes.give(four[1], REST);
        holes.reclaim(2 * REST, 2, true);
        assert_eq!(holes.blocks[0].as_ref().unwrap().no_fit, None);
        assert_eq!(holes.take_ripe(BLOCK / 2, 65536, 2 * REST, Ripe { grow: Grow::No, ..ripe }, || None).unwrap().0.start, 0);
        // From the first with room (off) the next piece goes to block 0.
        for p in kept.iter().filter(|p| p.block == 1).take(1) {
            pool.give(*p, REST);
        }
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(rooms(&pool), [3, 1, 0]);
        assert_eq!(pool.take(piece, 65536, 2 * REST, make).unwrap().0.block, 0);
        assert_eq!(pool.take_ripe(piece, 65536, 2 * REST, ripe, make).unwrap().0.block, 1);
        // A block whose last texture went is given back and counted.
        let mut other: Pool<u64> = Pool::new(0);
        let only = other.take_ripe(piece, 65536, 0, ripe, make).unwrap().0;
        other.give(only, 0);
        other.reclaim(REST, 0, true);
        assert_eq!((other.blocks(), other.given), (0, 1));
    }

    #[test]
    fn a_block_is_made_for_a_texture_by_whether_the_card_has_room_and_it_can_wait() {
        assert_eq!(grow_for(true, false), Grow::Yes);
        assert_eq!(grow_for(true, true), Grow::Yes);
        assert_eq!(grow_for(false, false), Grow::Must);
        assert_eq!(grow_for(false, true), Grow::No);
    }

    /// What the texture pass asks while it can wait is seen by the pool call
    /// inside it and by no other; and what the call found is read once.
    #[test]
    fn only_what_is_made_within_waiting_can_wait() {
        assert!(!CAN_WAIT.get());
        let (inside, waited) = waiting(|| {
            assert!(CAN_WAIT.get());
            // A texture of this thread found no place.
            WAITED.set(true);
            waits()
        });
        assert!(inside);
        assert!(waited);
        assert!(!CAN_WAIT.get());
        assert!(!waits(), "read once");
        // One that found a place says nothing, and a pass inside a pass
        // leaves the outer one waiting.
        let (_, waited) = waiting(|| {
            let (_, inner) = waiting(|| WAITED.set(true));
            assert!(inner);
            assert!(CAN_WAIT.get());
        });
        assert!(!waited);
    }

    /// The sweep that follows a falling budget takes the copies that lie in
    /// the emptiest blocks first, so that a block empties and goes back to
    /// the card: the pool says how much the block of each copy holds.
    #[test]
    fn the_pool_says_how_much_the_block_of_a_texture_holds() {
        let mut pool: Pool<u64> = Pool::new(0);
        let eighth = BLOCK / 8;
        // Two full blocks of eight pieces each; the textures of block 0 are 1 to 8,
        // those of block 1 are 11 to 18.
        let mut pieces = Vec::new();
        for (block, first) in [(0usize, 1usize), (1, 11)] {
            for i in 0..8 {
                let (piece, _, _) = pool.take(eighth, 65536, 0, || Some(block as u64)).unwrap();
                assert_eq!(piece.block, block);
                pool.own(first + i, piece.block);
                pieces.push((first + i, piece));
            }
        }
        let held = |pool: &Pool<u64>, raws: &[usize]| pool.held_in(raws);
        assert_eq!(held(&pool, &[1, 11]), [Some(BLOCK), Some(BLOCK)]);
        // Textures 3 to 8 go: their pieces rest, and rest in the block as held.
        for &(raw, piece) in pieces.iter().filter(|p| (3..=8).contains(&p.0)) {
            pool.give(piece, 0);
            pool.disown(raw);
        }
        assert_eq!(held(&pool, &[1, 2, 11]), [Some(BLOCK), Some(BLOCK), Some(BLOCK)]);
        // Rested: free in the block, which now holds the two pieces left. The other
        // block holds all it did, and a texture that is gone, or was never in a block, is unknown.
        pool.reclaim(REST, 0, true);
        assert_eq!(held(&pool, &[1, 2, 11, 18]), [Some(BLOCK / 4), Some(BLOCK / 4), Some(BLOCK), Some(BLOCK)]);
        assert_eq!(held(&pool, &[3, 0xdead]), [None, None]);
        // The emptiest block first: a ranking by what the block holds puts 1 and 2 before 11.
        let mut ranked = vec![11usize, 1, 18, 2];
        ranked.sort_by_key(|&raw| held(&pool, &[raw])[0].unwrap_or(0));
        assert_eq!(&ranked[..2], &[1, 2]);
        // The last two go: the block is empty and goes back to the card, counted.
        for &(raw, piece) in pieces.iter().filter(|p| p.0 <= 2) {
            pool.give(piece, REST);
            pool.disown(raw);
        }
        pool.reclaim(2 * REST, 0, true);
        assert_eq!((pool.blocks(), pool.given), (1, 1));
        assert_eq!(held(&pool, &[1, 11]), [None, Some(BLOCK)]);
    }

    /// An empty block does not stay while the card is over the budget the
    /// layer follows, and does while the card has room.
    #[test]
    fn no_empty_block_stays_while_the_card_is_over_the_budget_it_follows() {
        assert_eq!(spares(Some([100, 10, 0, 0]), true, true), 0);
        assert_eq!(spares(None, true, true), 0);
        assert_eq!(spares(Some([100, 10, 0, 0]), true, false), SPARE_KEPT);
    }

    /// `texture` decides about a block before it takes the pool's lock, and
    /// the decision asks nothing of the pool: the first refusal of the
    /// earlier port was noticed in the log with the pool's free bytes while
    /// `texture` held the pool's lock, and the thread waited for itself (the
    /// three gate-on runs of 2026-12-01 ended thirty seconds after).
    #[test]
    fn deciding_about_a_block_does_not_wait_for_the_pool() {
        const MB: u64 = 1 << 20;
        // What `texture` holds while it takes a piece.
        let held = lock(&TEXTURES);
        let (tell, hear) = std::sync::mpsc::channel();
        let asking = std::thread::spawn(move || {
            // 2,842 MB in use of 5,233, 767 + 1,092 MB kept: no block (the card's own terms).
            let memory = Some([5233 * MB, 2842 * MB, 0, 0]);
            let _ = tell.send((
                crate::resource::block_room(memory),
                crate::resource::block_room_why(memory),
                crate::resource::by_address_room(5233 * MB, 2842 * MB, 64 * MB),
                grow_for(false, true),
            ));
        });
        let answer = hear.recv_timeout(std::time::Duration::from_secs(2));
        // (Lets a blocked asker end, so that the test ends either way.)
        drop(held);
        asking.join().unwrap();
        assert!(answer.is_ok(), "the decision waited for the pool's lock, which `texture` holds while it takes a piece");
    }

    #[test]
    fn the_blocks_less_than_half_full_are_counted() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        assert_eq!(pool.occupancy(), [0, 0]);
        let (a, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        pool.take(BLOCK / 4, 1, 0, || Some(2)).unwrap();
        assert_eq!(pool.occupancy(), [2, 1], "a full block and a quarter one");
        // A piece given back is still taken until it has rested.
        pool.give(a, 0);
        assert_eq!(pool.occupancy(), [2, 1]);
        pool.reclaim(REST, SPARE, true);
        assert_eq!(pool.occupancy(), [2, 1], "half full is not less than half");
        let (d, _, _) = pool.take(BLOCK / 4, 1, REST, || Some(3)).unwrap();
        pool.give(d, REST);
        pool.reclaim(2 * REST, SPARE, true);
        assert_eq!(pool.occupancy(), [2, 1]);
    }

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2);
        let calls = std::cell::Cell::new(0);
        let refuse = || { calls.set(calls.get() + 1); None };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, || Some(1)).is_some());
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT);
        let (held, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(2)).unwrap();
        pool.give(resting, 0);
        for i in 0..12 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2, ..Ripe::ALL };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }
}
