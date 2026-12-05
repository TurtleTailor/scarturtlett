//! One mirror of title memory for the windows (`VICTORY_WINDOW_MIRROR=1`; off
//! by default).
//!
//! Ported from github.com/Cyber-Croissant/Victoire-NVIDIA (its `mirror.rs`,
//! commits 5508e9a and 887a494; see PORTS.md), renamed here because the NVIDIA
//! lineage has a `mirror.rs` of its own (a reflection module) that this tree
//! may take later.
//!
//! Every window of title memory outside buffers had a host buffer of its own,
//! a copy of its bytes in the PC's memory that the card reads over the bus.
//! Windows overlap (the tails of a cell from different steps, the 256 KiB grid
//! beside them, the reach past a cell), so the same title bytes were copied
//! several times: on this PC's route 8,454 copies held 3,157 MB of what the
//! title's own page pool already held once.
//!
//! Here a window is a view into a mirror of the title's addresses: for each
//! 4 GiB of them ([`REGION`]) a reserved buffer, where title address `a` is at
//! offset `a - base`, and whose 64 KiB tiles are mapped, as windows ask for
//! them, to pages of heaps of ours in the PC's memory (custom, write-back,
//! pool L0, as today's copies are) that the CPU fills through a placed buffer
//! over each heap. A title page has one page here however many windows show
//! it, and a title address has one GPU address for as long as its page is
//! mapped. (The fork measured, RTX 5070: the card reads what the CPU wrote
//! through such a buffer at 46-49 GB/s; tiles past 4 GiB of one reserved buffer
//! read zeros, hence one buffer per 4 GiB.)
//!
//! Tile mappings are made into heaps this module creates, never into a heap
//! opened on title memory (`crate::inplace`: those REMOVE THE DEVICE).
//!
//! A window holds its pages ([`View`]): a page held by no window stays mapped
//! for [`KEEP_MS`] (a descriptor slot may still show its address, and the
//! mirror cannot see that: the buffer is the region's, shared by all) and then
//! goes back to the free pages ([`sweep`]); a heap all of whose pages are free
//! for [`TRIM_MS`] goes back to the system. Tile mappings are made on the
//! host's queue, which orders them before every list submitted after.
//!
//! Heaps are kept close to what is mapped (a run of the title held 2,720 MB of
//! heaps for 1,733 MB of pages: 36 % of the heaps were free pages, spread over
//! all 170 of them, each pinned by a few pages that live as long as their
//! window does):
//!
//! - A new page takes a free page of the fullest heap that has one
//!   ([`Table::take`]), not the lowest: the sparse heaps are the last to be
//!   filled again, so they only lose pages and empty.
//! - A heap that is all free goes back after [`TRIM_MS`] (a few seconds, not a
//!   minute), keeping [`Table::reserve`] free pages for what comes next.
//! - What still pins a sparse heap is moved out of it ([`Table::compact`]): in
//!   [`sweep`], where nothing runs on the card (`crate::host::at_rest`), a
//!   bounded number of pages of the sparsest heaps are copied (64 KiB each,
//!   by the CPU) into free pages of fuller ones and their tiles are mapped to
//!   the new page, one `UpdateTileMappings` per run. A page's CPU address is a
//!   cell its views share ([`Page::cell`]), set when it moves; its GPU address
//!   (the region buffer's, by title address) never changes. Pages whose shaders
//!   may be writing them are not moved.
//!
//! Different from the fork, which this tree's relay and write tracking need:
//!
//! - What shaders write into a window is found and put back into title memory
//!   as for any copy (`crate::shadow`), reading the mirror's pages one by one
//!   ([`View::at`]); the fork read title memory itself there and would have
//!   lost those writes. No refresh of another window over the same pages
//!   writes over a range some window's shaders are writing ([`View::writing`],
//!   [`View::others_writing`]).
//! - A heap that nothing uses goes back to the system.
//! - The fallbacks to a copy of the window's own are counted by reason
//!   ([`Fallback`]) and said in the mirror's line ([`line`]); a card whose
//!   tiled resources are below tier 2 never gets the mirror (a tile with no
//!   memory reads zeros only from tier 2, and windows read past their ends).
//! - The mirror's counts are in `crate::procmem`'s `shared memory:` line, and
//!   its windows are not counted as host copies of title memory (they are not).
//! - A region's buffer is 4 GiB, and the card cannot size a shader view of a
//!   4 GiB buffer that ends in its last eight elements (the layer removes the
//!   device, though the view is inside the buffer: 2026-12-01, a title buffer
//!   that ended where a region does). A copy is never
//!   that big, so no view of one ended there. A window that reaches the last tile
//!   of its region stays a copy ([`Fallback::Edge`], [`at_the_edge`]), a view over
//!   a window shows only the window's own bytes, as a copy's view shows only the
//!   copy ([`within`]), and no view is made that the card would refuse
//!   ([`srv_limit`]); the views left null are counted ([`Refusal`]).
//!
//! The pure parts (the page arithmetic, the table that says which heap page
//! holds which title page, the policy) are tested without a device; the part
//! with a device is tested on the software adapter by the ignored test at the
//! end (`cargo test -p scarturtlett-gpu window_mirror -- --ignored --nocapture`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// The title addresses one reserved buffer mirrors.
pub(crate) const REGION: u64 = 4 << 30;
/// A tile, and a page of the mirror.
pub(crate) const PAGE: u64 = 64 << 10;
/// The pages of one heap (16 MiB: small enough to be given back as windows go;
/// the fork's are 64 MiB).
const BLOCK_PAGES: u32 = 256;
/// How long a page no window holds stays mapped before it is reused.
const KEEP_MS: u64 = 30_000;
/// How long a heap all of whose pages are free stays before it goes back: to
/// the next sweep (it was 60 seconds; the reserve of free pages is what keeps
/// the windows that come next from waiting for a new heap, and a heap that
/// compaction just emptied is not needed: it is what compaction was for).
const TRIM_MS: u64 = 1_000;
/// The pages compaction may move in one sweep (a sweep is about once a second:
/// 512 pages are 32 MiB of copying), and the pages it moves with the mirror's
/// lock held at a time, so that a window being made on another thread waits a
/// few hundred microseconds at most. (A run in which the title freed most of
/// what it had loaded at once, `tests::run`, needed 512 to keep the heaps
/// within 5.5 % of what is mapped through the wave: 256 lagged to 14 %.)
const MOVE_PER_SWEEP: usize = 512;
const MOVE_BATCH: usize = 32;
/// Compaction stops for this sweep when it has taken this many microseconds
/// (checked after each batch), whatever is left to move.
const MOVE_MICROS: u64 = 5_000;
/// And the frames the title must have begun in the meantime (see
/// `crate::host::long_ago`).
const KEEP_FRAMES: u64 = 4;
/// The most reserved buffers: each is 4 GiB of the card's address space.
const MOST_REGIONS: usize = 64;

/// `VICTORY_WINDOW_MIRROR=1`: windows are views into the mirror. Anything else
/// leaves them as copies of their own.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOW_MIRROR").is_some_and(|v| v == "1"))
}

/// Why a window was not made a view into the mirror (it is a copy of its own,
/// as with the switch off).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fallback {
    /// The card's tiled resources are below tier 2.
    Tier = 0,
    /// The window crosses the end of a 4 GiB region.
    Crosses = 1,
    /// No reserved buffer for the window's region (too many, or the card
    /// refused).
    Regions = 2,
    /// No heap for the pages (the card refused).
    Heap = 3,
    /// No host device yet.
    Host = 4,
    /// The window reaches the last tile of its region ([`at_the_edge`]): a
    /// shader view over it could end where the region's 4 GiB buffer does, which
    /// the card refuses.
    Edge = 5,
}

impl Fallback {
    const ALL: [Fallback; 6] =
        [Fallback::Tier, Fallback::Crosses, Fallback::Regions, Fallback::Heap, Fallback::Host, Fallback::Edge];

    fn name(self) -> &'static str {
        match self {
            Fallback::Tier => "tiled resources below tier 2",
            Fallback::Crosses => "across a 4 GiB line",
            Fallback::Regions => "no reserved buffer",
            Fallback::Heap => "no heap",
            Fallback::Host => "no host",
            Fallback::Edge => "in a region's last tile",
        }
    }
}

/// Windows that fell back, by [`Fallback`], since the start.
static FALLBACKS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// How near the end of its region a window may reach and be a view into the
/// mirror: not into the last tile. A shader view over a window ends at or
/// before the window's end (or, for a constant buffer view, 255 bytes after the
/// view's size is rounded up), and a shader view of the region's 4 GiB buffer
/// that ends in its last eight elements is refused ([`srv_limit`]: the host
/// takes strides of 2048 bytes at the most, so 16 KiB, and a tile is 64 KiB).
pub(crate) const EDGE: u64 = PAGE;

/// Whether title memory `[start, start + len)` (in a region of `region` bytes;
/// a window across a region's end is [`Fallback::Crosses`] before this is
/// asked) reaches the region's last [`EDGE`] bytes.
pub(crate) fn at_the_edge(region: u64, start: u64, len: u64) -> bool {
    let end = start.saturating_add(len.max(1));
    let base = start & !(region - 1);
    end > base + region.saturating_sub(EDGE)
}

/// What the card's runtime cannot size: 4 GiB, where the byte count of a
/// shader view of a 4 GiB buffer wraps a 32-bit number.
const WRAP: u64 = 1 << 32;

/// The elements, after a shader view's last, that count for the size the card
/// makes of it (the view's end rounded up to a multiple of this many elements,
/// or this many more: the measures below do not tell which, and the second is
/// the stricter).
const SLACK: u64 = 8;

/// The byte of a buffer of `width` bytes at which a shader resource view of
/// elements of `element` bytes may end at the latest: `width`, or for a buffer
/// of 4 GiB or more `4 GiB` less eight elements.
///
/// Measured on the card (RTX, debug layer on) on a reserved buffer of 4 GiB, as
/// the largest `back` for which a shader view that ends `back` bytes before the
/// buffer's end is still refused (and the device removed, with the message
/// "NumElements (value = N) must be between 1 and N"): typed bytes 7, 16-bit 15,
/// 32-bit and raw 31, structured of 4 bytes 31, 16 bytes 127, 128-bit typed 127
/// (so eight elements, and a view that ends at the end is refused whatever its
/// start, length and format). Buffers of 3 GiB and 2 GiB + 1 MiB took views to
/// their ends; unordered access views, constant buffer views and vertex and
/// index buffer views are taken to the end of the 4 GiB one. A copy's buffer is
/// never that big; a mirror region's is exactly that.
pub(crate) fn srv_limit(width: u64, element: u64) -> u64 {
    if width >= WRAP { WRAP.saturating_sub(SLACK * element.max(1)) } else { width }
}

/// Why a view over a window of the mirror was left null.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// It begins before the window's first byte.
    Before = 0,
    /// It ends after the window's last byte (a copy's view that ends after its
    /// buffer is refused as well).
    Past = 1,
    /// A shader view that ends where the card cannot size it ([`srv_limit`]).
    Wraps = 2,
}

impl Refusal {
    const ALL: [Refusal; 3] = [Refusal::Before, Refusal::Past, Refusal::Wraps];

    fn name(self) -> &'static str {
        match self {
            Refusal::Before => "before the window's start",
            Refusal::Past => "past the window's end",
            Refusal::Wraps => "ending in the last 8 elements of 4 GiB",
        }
    }
}

/// Views left null, by [`Refusal`], since the start.
static REFUSALS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A view over a window was left null: counted, and said the first time for
/// each reason.
pub(crate) fn refused(why: Refusal) {
    if REFUSALS[why as usize].fetch_add(1, Ordering::Relaxed) == 0 {
        tracing::warn!(
            reason = why.name(),
            "a buffer view over a window of the mirror was left null: it would not show the window's own bytes, or the card would refuse it"
        );
    }
}

/// Whether a view of bytes `[from, end)` of a buffer lies in the window's own
/// bytes `[lo, hi)` of it: a copy's `[0, its width)`, a view into the mirror's
/// `[bias, bias + len)` in the region's buffer ([`View::bias`]). The same rule
/// for both: a view that does not lie there was refused (left null) for a copy.
pub(crate) fn within(lo: u64, hi: u64, from: u64, end: u64) -> Result<(), Refusal> {
    if from < lo {
        Err(Refusal::Before)
    } else if end > hi {
        Err(Refusal::Past)
    } else {
        Ok(())
    }
}

/// Windows that are views into a mirror, alive: the gate of the calls the
/// title's frees make (`crate::shadow::mirror_let_go`), taken with no lock.
static ALIVE: AtomicU64 = AtomicU64::new(0);

/// Whether any window is a view into a mirror now.
pub(crate) fn any_alive() -> bool {
    ALIVE.load(Ordering::Relaxed) != 0
}

/// Ranges of views' pages declared written by shaders and not yet copied back
/// ([`View::writing`]): [`View::others_writing`] takes no lock while it is 0.
static WRITING: AtomicU64 = AtomicU64::new(0);

// ---------------------------------------------------------------------------
// The arithmetic: which pages a window covers, which tiles they are.

/// The pages a window of title memory covers, and the region they are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    /// The title address of the region's first byte.
    pub(crate) base: u64,
    /// The title address of the first page.
    pub(crate) first: u64,
    /// How many pages.
    pub(crate) pages: u64,
}

impl Span {
    /// The tile, in the region's buffer, of the `k`th page.
    pub(crate) fn tile(&self, k: u64) -> u32 {
        ((self.first + k * PAGE - self.base) / PAGE) as u32
    }

    /// The title address of the `k`th page.
    pub(crate) fn page(&self, k: u64) -> u64 {
        self.first + k * PAGE
    }
}

/// The pages of title memory `[start, start + len)` (a `len` of 0 is one
/// byte). `Crosses` if they are not all in one region.
#[cfg(test)]
pub(crate) fn span(start: u64, len: u64) -> Result<Span, Fallback> {
    span_in(REGION, start, len)
}

/// [`span`] with regions of `region` bytes (a power of two): a test makes
/// small ones.
pub(crate) fn span_in(region: u64, start: u64, len: u64) -> Result<Span, Fallback> {
    let end = start.checked_add(len.max(1)).ok_or(Fallback::Crosses)?;
    let base = start & !(region - 1);
    if end > base + region {
        return Err(Fallback::Crosses);
    }
    let first = start & !(PAGE - 1);
    Ok(Span { base, first, pages: (end.next_multiple_of(PAGE) - first) / PAGE })
}

/// A run of tiles of one region that go to consecutive pages of one heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    /// The first tile, in the region's buffer.
    pub(crate) tile: u32,
    /// The heap's number, and the page in it the first tile goes to.
    pub(crate) block: u32,
    pub(crate) index: u32,
    /// How many tiles.
    pub(crate) count: u32,
}

/// Tiles (tile, heap, page in the heap) as runs: ordered by heap and tile,
/// tiles next to one another that go to pages next to one another in one heap
/// as one run (one region and one range of a call of `UpdateTileMappings`).
/// For unmapping, give the heap and the page as the tile and nothing else
/// matters: the runs are then of tiles next to one another.
pub(crate) fn runs(tiles: &[(u32, u32, u32)]) -> Vec<Run> {
    let mut sorted = tiles.to_vec();
    sorted.sort_unstable_by_key(|&(tile, block, _)| (block, tile));
    let mut out: Vec<Run> = Vec::with_capacity(sorted.len());
    for (tile, block, index) in sorted {
        match out.last_mut() {
            Some(last) if last.block == block && last.tile + last.count == tile && last.index + last.count == index => last.count += 1,
            _ => out.push(Run { tile, block, index, count: 1 }),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The table: which page of which heap holds which title page.

/// The owner of a heap page that holds no title page.
const NONE: u64 = u64::MAX;

/// The free pages kept for what comes next are a heap's, or 1 / this of the
/// pages mapped when that is more ([`Table::reserve`]).
const RESERVE_DIV: usize = 50;

#[derive(Clone, Debug)]
struct Page {
    block: u32,
    index: u32,
    /// Windows that hold it.
    refs: u32,
    /// When the last window let go of it (`crate::host::moment`).
    released: u64,
    /// Windows whose shaders may be writing it (declared, copy-back not done).
    writers: u32,
    /// Where the CPU finds it: shared with every view that holds the page, and
    /// set again when compaction moves it.
    cell: Arc<AtomicUsize>,
}

/// What [`Table::hold`] gives for a span.
#[derive(Debug)]
struct Held {
    /// For each page of the span, in order: its heap and page in it.
    slots: Vec<(u32, u32)>,
    /// For each page of the span, in order: where the CPU finds it.
    cells: Vec<Arc<AtomicUsize>>,
    /// The pages newly mapped: title address, heap, page in the heap, and
    /// whether the page held another title page's bytes before (its bytes are
    /// not zeros: a copy's buffer is made zeroed and what no refresh took is
    /// zeros; the page is zeroed to be as much).
    fresh: Vec<(u64, u32, u32, bool)>,
}

/// One heap of the table.
struct Slab {
    /// Where the CPU finds the heap's first byte (0: given back).
    cpu: usize,
    /// Its free pages.
    free: BTreeSet<u32>,
    /// The title page each of its pages holds (`NONE`: free).
    owner: Vec<u64>,
    /// Its pages that have held a title page since it was made.
    used: Vec<bool>,
    /// Since when all its pages have been free.
    empty_since: Option<u64>,
    gone: bool,
}

/// A page that compaction moved: `at` is in `to` now and its bytes are to be
/// copied from `from`; `cell` is to be set to where `to` is.
#[derive(Debug)]
struct Move {
    at: u64,
    from: (u32, u32),
    to: (u32, u32),
    cell: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Table {
    /// By title page address.
    pages: HashMap<u64, Page>,
    /// The heaps made so far, by number, those given back included.
    slabs: Vec<Slab>,
    /// The heaps alive that have a free page, as (free pages, heap): the
    /// fullest first, and the lowest of equally full ones.
    order: BTreeSet<(u32, u32)>,
    /// The free pages of all the heaps alive.
    free: usize,
    block_pages: u32,
    /// Heaps given back.
    gone: u32,
    /// Pages held by no window.
    idle: HashSet<u64>,
    /// The sum of `refs`: pages of windows alive.
    refs: u64,
    /// Pages with more than one holder.
    shared: u64,
}

impl Table {
    fn new(block_pages: u32) -> Table {
        Table { block_pages, ..Default::default() }
    }

    /// A new heap, all of whose pages are free; its number.
    fn add_heap(&mut self, cpu: usize) -> u32 {
        let block = self.slabs.len() as u32;
        let n = self.block_pages;
        self.slabs.push(Slab { cpu, free: (0..n).collect(), owner: vec![NONE; n as usize], used: vec![false; n as usize], empty_since: None, gone: false });
        self.order.insert((n, block));
        self.free += n as usize;
        block
    }

    /// Where the CPU finds page `index` of heap `block`.
    fn cpu_of(&self, block: u32, index: u32) -> usize {
        self.slabs[block as usize].cpu + (u64::from(index) * PAGE) as usize
    }

    /// Takes the lowest free page of heap `block`, which has one.
    fn take_from(&mut self, block: u32) -> u32 {
        let slab = &mut self.slabs[block as usize];
        let free = slab.free.len() as u32;
        let index = slab.free.pop_first().expect("a heap in the order has a free page");
        slab.empty_since = None;
        self.order.remove(&(free, block));
        if free > 1 {
            self.order.insert((free - 1, block));
        }
        self.free -= 1;
        index
    }

    /// The free page a title page takes: the lowest of the fullest heap that
    /// has one. (Not the lowest of all: the sparse heaps are the last to be
    /// filled again, so they only lose pages, and empty.)
    fn take(&mut self) -> Option<(u32, u32)> {
        let &(_, block) = self.order.first()?;
        Some((block, self.take_from(block)))
    }

    /// Page `index` of heap `block` is free.
    fn give(&mut self, block: u32, index: u32) {
        let slab = &mut self.slabs[block as usize];
        let before = slab.free.len() as u32;
        slab.free.insert(index);
        slab.owner[index as usize] = NONE;
        if before > 0 {
            self.order.remove(&(before, block));
        }
        self.order.insert((before + 1, block));
        self.free += 1;
    }

    /// Takes a hold on every page of `span`, mapping the new ones. `grow`
    /// makes a heap when the free pages are too few (it gives where the CPU
    /// finds the heap, or `None` if it cannot; the heap is the next number,
    /// `self.slabs.len()`). Nothing changes if it cannot.
    fn hold(&mut self, span: &Span, grow: &mut dyn FnMut() -> Option<usize>) -> Option<Held> {
        let need = (0..span.pages).filter(|&k| !self.pages.contains_key(&span.page(k))).count();
        while self.free < need {
            let cpu = grow()?;
            self.add_heap(cpu);
        }
        let mut held = Held { slots: Vec::with_capacity(span.pages as usize), cells: Vec::with_capacity(span.pages as usize), fresh: Vec::new() };
        for k in 0..span.pages {
            let at = span.page(k);
            if let Some(page) = self.pages.get_mut(&at) {
                if page.refs == 0 {
                    self.idle.remove(&at);
                }
                page.refs += 1;
                if page.refs == 2 {
                    self.shared += 1;
                }
                self.refs += 1;
                held.slots.push((page.block, page.index));
                held.cells.push(page.cell.clone());
            } else {
                let (block, index) = self.take().expect("room was made above");
                let cell = Arc::new(AtomicUsize::new(self.cpu_of(block, index)));
                let slab = &mut self.slabs[block as usize];
                slab.owner[index as usize] = at;
                let reused = std::mem::replace(&mut slab.used[index as usize], true);
                self.pages.insert(at, Page { block, index, refs: 1, released: 0, writers: 0, cell: cell.clone() });
                self.refs += 1;
                held.slots.push((block, index));
                held.cells.push(cell);
                held.fresh.push((at, block, index, reused));
            }
        }
        Some(held)
    }

    /// A window let go of its `pages` pages from `first`, at `now`.
    fn release(&mut self, first: u64, pages: u64, now: u64) {
        for k in 0..pages {
            let at = first + k * PAGE;
            let Some(page) = self.pages.get_mut(&at) else {
                continue;
            };
            if page.refs == 0 {
                continue;
            }
            page.refs -= 1;
            self.refs -= 1;
            if page.refs == 1 {
                self.shared -= 1;
            }
            if page.refs == 0 {
                page.released = now;
                self.idle.insert(at);
            }
        }
    }

    /// Pages held by no window for long enough (`old` says whether the moment
    /// they were let go is) go back to the free pages. Their title addresses,
    /// in order.
    fn sweep(&mut self, old: &dyn Fn(u64) -> bool) -> Vec<u64> {
        let mut gone: Vec<u64> = self
            .idle
            .iter()
            .copied()
            .filter(|at| self.pages.get(at).is_some_and(|p| p.refs == 0 && p.writers == 0 && old(p.released)))
            .collect();
        gone.sort_unstable();
        for at in &gone {
            if let Some(page) = self.pages.remove(at) {
                self.give(page.block, page.index);
            }
            self.idle.remove(at);
        }
        gone
    }

    /// The free pages kept for the windows that come next: a heap's, or a
    /// fiftieth of the pages mapped when that is more.
    fn reserve(&self) -> usize {
        (self.block_pages as usize).max(self.pages.len() / RESERVE_DIV)
    }

    /// Heaps all of whose pages have been free since `old` says so are given
    /// back (the highest first), as long as [`Table::reserve`] pages stay free
    /// without them. Their numbers.
    fn trim(&mut self, now: u64, old: &dyn Fn(u64) -> bool) -> Vec<u32> {
        let bp = self.block_pages as usize;
        let mut empty: Vec<u32> = Vec::new();
        for (block, slab) in self.slabs.iter_mut().enumerate() {
            if slab.gone {
                continue;
            }
            if slab.free.len() == bp {
                let since = *slab.empty_since.get_or_insert(now);
                if old(since) {
                    empty.push(block as u32);
                }
            } else {
                slab.empty_since = None;
            }
        }
        let reserve = self.reserve();
        let mut gone = Vec::new();
        for block in empty.into_iter().rev() {
            if self.free < bp + reserve {
                break;
            }
            self.order.remove(&(self.block_pages, block));
            self.free -= bp;
            let slab = &mut self.slabs[block as usize];
            *slab = Slab { cpu: 0, free: BTreeSet::new(), owner: Vec::new(), used: Vec::new(), empty_since: None, gone: true };
            self.gone += 1;
            gone.push(block);
        }
        gone.sort_unstable();
        gone
    }

    /// Free pages in the heaps that are not all free.
    fn partial_free(&self) -> usize {
        self.order.iter().filter(|&&(n, _)| n < self.block_pages).map(|&(n, _)| n as usize).sum()
    }

    /// Whether the heaps that are not all free hold a heap's pages and the
    /// reserve in free pages: a heap's worth can then be moved out of the
    /// sparsest one into the others, and what is left free is still the
    /// reserve.
    fn wants_compaction(&self) -> bool {
        self.partial_free() >= self.block_pages as usize + self.reserve()
    }

    /// Whether every page of heap `block` can be moved: none may be written
    /// by shaders.
    fn drainable(&self, block: u32) -> bool {
        self.slabs[block as usize].owner.iter().all(|&at| at == NONE || self.pages.get(&at).is_some_and(|p| p.writers == 0))
    }

    /// Moves up to `most` pages out of the sparsest heaps (those with most
    /// free pages that are not all free, whose pages can all be moved) into
    /// the free pages of the fullest other ones, while
    /// [`Table::wants_compaction`]. The table is as if they were moved; the
    /// caller copies their bytes, sets their cells and maps their tiles.
    fn compact(&mut self, most: usize) -> Vec<Move> {
        let bp = self.block_pages;
        let mut moves: Vec<Move> = Vec::new();
        while moves.len() < most && self.wants_compaction() {
            let donor = self.order.iter().rev().filter(|&&(n, _)| n < bp).map(|&(_, b)| b).find(|&b| self.drainable(b));
            let Some(donor) = donor else {
                break;
            };
            let owned: Vec<(u32, u64)> =
                self.slabs[donor as usize].owner.iter().enumerate().filter(|&(_, &at)| at != NONE).map(|(i, &at)| (i as u32, at)).collect();
            for (index, at) in owned {
                if moves.len() >= most {
                    break;
                }
                let Some(&(_, to_block)) = self.order.iter().find(|&&(n, b)| b != donor && n < bp) else {
                    return moves;
                };
                let to_index = self.take_from(to_block);
                let slab = &mut self.slabs[to_block as usize];
                slab.owner[to_index as usize] = at;
                slab.used[to_index as usize] = true;
                self.give(donor, index);
                let page = self.pages.get_mut(&at).expect("an owned page is in the table");
                page.block = to_block;
                page.index = to_index;
                moves.push(Move { at, from: (donor, index), to: (to_block, to_index), cell: page.cell.clone() });
            }
        }
        moves
    }

    /// Shaders of a window may write the pages of title memory `[from, to)`.
    fn declare_writes(&mut self, from: u64, to: u64) {
        for at in pages_of(from, to) {
            if let Some(page) = self.pages.get_mut(&at) {
                page.writers += 1;
            }
        }
    }

    /// What [`Table::declare_writes`] declared is done with.
    fn finish_writes(&mut self, from: u64, to: u64) {
        for at in pages_of(from, to) {
            if let Some(page) = self.pages.get_mut(&at) {
                page.writers = page.writers.saturating_sub(1);
            }
        }
    }

    /// The parts of `[from, to)` that lie in pages some window's shaders may
    /// be writing, in order, next to one another as one.
    fn writing_in(&self, from: u64, to: u64) -> Vec<(u64, u64)> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        for at in pages_of(from, to) {
            if self.pages.get(&at).is_none_or(|p| p.writers == 0) {
                continue;
            }
            let (a, b) = (at.max(from), (at + PAGE).min(to));
            match out.last_mut() {
                Some(last) if last.1 == a => last.1 = b,
                _ => out.push((a, b)),
            }
        }
        out
    }

    fn mapped(&self) -> u64 {
        self.pages.len() as u64
    }

    fn live_blocks(&self) -> u64 {
        self.slabs.len() as u64 - u64::from(self.gone)
    }

    /// Pages of the heaps alive that no title page is in.
    fn unused(&self) -> u64 {
        self.live_blocks() * u64::from(self.block_pages) - self.mapped()
    }

    /// What must always hold (for the tests): the free pages, the order, the
    /// owners and the cells agree with the pages.
    #[cfg(test)]
    fn check(&self) {
        let bp = self.block_pages as usize;
        let mut free = 0;
        for (block, slab) in self.slabs.iter().enumerate() {
            if slab.gone {
                assert!(slab.free.is_empty() && slab.owner.is_empty(), "heap {block} was given back");
                continue;
            }
            assert_eq!(slab.free.len() + slab.owner.iter().filter(|&&at| at != NONE).count(), bp, "heap {block}: free and held pages are all of them");
            for &index in &slab.free {
                assert_eq!(slab.owner[index as usize], NONE, "heap {block} page {index} is free and owned");
            }
            assert_eq!(self.order.contains(&(slab.free.len() as u32, block as u32)), !slab.free.is_empty(), "heap {block} in the order");
            free += slab.free.len();
        }
        assert_eq!(free, self.free, "the free pages");
        assert_eq!(self.order.len(), self.slabs.iter().filter(|s| !s.gone && !s.free.is_empty()).count(), "the order has no other heap");
        assert_eq!(self.slabs.iter().filter(|s| s.gone).count() as u32, self.gone);
        for (&at, page) in &self.pages {
            assert_eq!(self.slabs[page.block as usize].owner[page.index as usize], at, "the owner of the page of {at:#x}");
            assert_eq!(page.cell.load(Ordering::Relaxed), self.cpu_of(page.block, page.index), "the cell of the page of {at:#x}");
        }
        assert_eq!(self.idle.len(), self.pages.values().filter(|p| p.refs == 0).count(), "the idle pages");
        assert_eq!(self.refs, self.pages.values().map(|p| u64::from(p.refs)).sum::<u64>(), "the holds");
        assert_eq!(self.shared, self.pages.values().filter(|p| p.refs > 1).count() as u64, "the shared pages");
    }
}

/// The addresses of the pages that hold title memory `[from, to)`.
fn pages_of(from: u64, to: u64) -> impl Iterator<Item = u64> {
    let first = from & !(PAGE - 1);
    (0..to.saturating_sub(first).div_ceil(PAGE)).map(move |k| first + k * PAGE)
}

// ---------------------------------------------------------------------------
// What the mirror asks of the card.

/// What the mirror needs of the card's side: the real one is [`D3d`].
pub(crate) trait Backing: Send {
    /// The reserved buffer that mirrors the title addresses from `base`: its
    /// GPU address and the buffer.
    fn region(&mut self, base: u64) -> Option<(u64, Option<ID3D12Resource>)>;
    /// A new heap of the table's pages, mapped for the CPU: the address of its
    /// first byte.
    fn block(&mut self) -> Option<usize>;
    /// Maps `runs` of tiles of the region at `base`; the calls made.
    fn map(&mut self, base: u64, runs: &[Run]) -> u32;
    /// Takes the memory off `runs` of tiles of the region at `base`; the calls
    /// made.
    fn unmap(&mut self, base: u64, runs: &[Run]) -> u32;
    /// The heap `block` is given back (nothing is mapped to it).
    fn give_back(&mut self, block: u32);
}

/// Counted under the mirror's lock; the lines say the differences.
#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    windows_made: u64,
    windows_alive: u64,
    tiles_mapped: u64,
    tiles_unmapped: u64,
    map_calls: u64,
    unmap_calls: u64,
    micros: u64,
    blocks_given_back: u64,
    /// Compaction: pages moved, the microseconds that took (the copies and the
    /// mapping calls), the calls, the sweeps that had pages to move and could
    /// not (the host was not at rest), and the sweeps that ran out of pages or
    /// of time with pages still to move.
    tiles_moved: u64,
    move_micros: u64,
    move_calls: u64,
    put_off: u64,
    capped: u64,
}

struct Inner {
    backing: Box<dyn Backing>,
    /// The title addresses one reserved buffer mirrors ([`REGION`]).
    region: u64,
    /// By the title address of a region's first byte: the buffer's GPU
    /// address, and the buffer.
    regions: HashMap<u64, (u64, Option<ID3D12Resource>)>,
    table: Table,
    stats: Stats,
}

// SAFETY: D3D12 objects are free-threaded; a `cpu` address of the table is that
// of a mapping that lives as long as its heap, and no page of a heap given back
// is held.
unsafe impl Send for Inner {}

/// The mirror of title memory: the pages, and the card's side of them.
pub(crate) struct Mirror {
    inner: Arc<Mutex<Inner>>,
}

/// What [`Mirror::census`] says, for the lines of memory.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Census {
    /// Heaps alive and their bytes.
    pub(crate) heaps: u64,
    pub(crate) heap_bytes: u64,
    /// Reserved buffers (4 GiB of title addresses each).
    pub(crate) regions: u64,
    /// Windows that are views, alive, and made since the start.
    pub(crate) windows: u64,
    pub(crate) windows_made: u64,
    /// Pages of title memory mapped (held and idle), of them held by no
    /// window, and held by more than one.
    pub(crate) pages: u64,
    pub(crate) idle: u64,
    pub(crate) shared: u64,
    /// The pages the windows alive cover, added up: what they would hold as
    /// copies of their own, in pages.
    pub(crate) covered: u64,
    /// Tiles mapped and unmapped since the start, the calls and their
    /// microseconds, heaps given back.
    pub(crate) tiles_mapped: u64,
    pub(crate) tiles_unmapped: u64,
    pub(crate) map_calls: u64,
    pub(crate) unmap_calls: u64,
    pub(crate) micros: u64,
    pub(crate) given_back: u64,
    /// Pages of the heaps alive that no title page is in.
    pub(crate) unused: u64,
    /// Pages compaction moved since the start, the microseconds that took, the
    /// mapping calls it made, the sweeps that had pages to move and did not
    /// because the host was not at rest, and those that stopped at their pages
    /// or their time with pages still to move.
    pub(crate) tiles_moved: u64,
    pub(crate) move_micros: u64,
    pub(crate) move_calls: u64,
    pub(crate) put_off: u64,
    pub(crate) capped: u64,
    /// Windows that fell back to a copy of their own, by [`Fallback`], since
    /// the start.
    pub(crate) fallbacks: [u64; 6],
    /// Buffer views over windows left null, by [`Refusal`], since the start.
    pub(crate) refusals: [u64; 3],
}

impl Census {
    /// What share of the heaps' pages holds no title page, in percent.
    pub(crate) fn unused_percent(&self) -> f64 {
        if self.heap_bytes == 0 { 0.0 } else { self.unused as f64 * PAGE as f64 * 100.0 / self.heap_bytes as f64 }
    }

    /// Bytes the windows alive would hold as copies of their own beyond what
    /// the mirror holds (page by page: the copies were 64 KiB buffers too).
    pub(crate) fn saved(&self) -> u64 {
        self.covered.saturating_sub(self.pages) * PAGE
    }
}

impl Mirror {
    pub(crate) fn new(backing: Box<dyn Backing>, block_pages: u32) -> Mirror {
        Mirror::with_region(backing, block_pages, REGION)
    }

    /// A mirror whose regions are `region` bytes of title addresses (the
    /// backing makes buffers of that size): a test makes small ones.
    pub(crate) fn with_region(backing: Box<dyn Backing>, block_pages: u32, region: u64) -> Mirror {
        Mirror {
            inner: Arc::new(Mutex::new(Inner {
                backing,
                region,
                regions: HashMap::new(),
                table: Table::new(block_pages),
                stats: Stats::default(),
            })),
        }
    }

    /// A view of title memory `[start, start + len)`: the region's buffer (if
    /// the backing has one), the GPU address of `start`, and the view that
    /// holds its pages.
    pub(crate) fn view(&self, start: u64, len: u64) -> Result<(Option<ID3D12Resource>, u64, View), Fallback> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let inner = &mut *guard;
        let span = span_in(inner.region, start, len)?;
        // A window in the region's last tile: a view over it could end where
        // the card cannot size a shader view (see `srv_limit`).
        if at_the_edge(inner.region, start, len) {
            return Err(Fallback::Edge);
        }
        if !inner.regions.contains_key(&span.base) {
            if inner.regions.len() >= MOST_REGIONS {
                return Err(Fallback::Regions);
            }
            let region = inner.backing.region(span.base).ok_or(Fallback::Regions)?;
            inner.regions.insert(span.base, region);
        }
        let Inner { backing, table, .. } = &mut *inner;
        let held = table.hold(&span, &mut || backing.block()).ok_or(Fallback::Heap)?;
        if !held.fresh.is_empty() {
            // A page that held other title bytes is zeroed before it is mapped
            // (no tile of it is mapped now, and none read it).
            for &(_, block, index, _) in held.fresh.iter().filter(|fresh| fresh.3) {
                // SAFETY: a page of a heap alive (nothing of it is held by a
                // window), mapped for the CPU for as long as the heap is.
                unsafe { std::ptr::write_bytes(inner.table.cpu_of(block, index) as *mut u8, 0, PAGE as usize) };
            }
            let tiles: Vec<(u32, u32, u32)> =
                held.fresh.iter().map(|&(at, block, index, _)| (span.tile((at - span.first) / PAGE), block, index)).collect();
            let began = std::time::Instant::now();
            let calls = inner.backing.map(span.base, &runs(&tiles));
            inner.stats.micros += began.elapsed().as_micros() as u64;
            inner.stats.map_calls += u64::from(calls);
            inner.stats.tiles_mapped += tiles.len() as u64;
        }
        inner.stats.windows_made += 1;
        inner.stats.windows_alive += 1;
        ALIVE.fetch_add(1, Ordering::Relaxed);
        let (gpu, buffer) = inner.regions[&span.base].clone();
        Ok((buffer, gpu + (start - span.base), View { owner: self.inner.clone(), base: span.base, first: span.first, cells: held.cells }))
    }

    /// Pages no window held for as long as `old_page` says go back to the
    /// free pages, their tiles unmapped; heaps free for as long as `old_block`
    /// says go back to the system. (`now`: for noting since when a heap is
    /// free.) No page is moved.
    #[cfg(test)]
    pub(crate) fn sweep(&self, now: u64, old_page: &dyn Fn(u64) -> bool, old_block: &dyn Fn(u64) -> bool) {
        self.sweep_with(now, old_page, old_block, 0);
    }

    /// [`Mirror::sweep`], and in between (after the pages are given back, before
    /// the heaps are) up to `moves` pages moved out of sparse heaps into fuller
    /// ones ([`Mirror::compact`]); 0: none, and a sweep that had some to move
    /// is counted as put off. The caller says that moving is safe: nothing runs
    /// on the card and nothing reads or writes the pages by the CPU.
    pub(crate) fn sweep_with(&self, now: u64, old_page: &dyn Fn(u64) -> bool, old_block: &dyn Fn(u64) -> bool, moves: usize) {
        self.release_old(old_page);
        if moves > 0 {
            self.compact(moves, MOVE_MICROS);
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.table.wants_compaction() {
                // Pages to move still: not allowed to, or not all in the pages and the time given.
                if moves == 0 {
                    guard.stats.put_off += 1;
                } else {
                    guard.stats.capped += 1;
                }
            }
        }
        self.give_back(now, old_block);
    }

    /// The pages no window held for as long as `old_page` says are unmapped
    /// and free.
    fn release_old(&self, old_page: &dyn Fn(u64) -> bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let inner = &mut *guard;
        let freed = inner.table.sweep(old_page);
        if freed.is_empty() {
            return;
        }
        let mut by_region: std::collections::BTreeMap<u64, Vec<(u32, u32, u32)>> = Default::default();
        for at in &freed {
            let base = at & !(inner.region - 1);
            let tile = ((at - base) / PAGE) as u32;
            by_region.entry(base).or_default().push((tile, 0, tile));
        }
        for (base, tiles) in by_region {
            let began = std::time::Instant::now();
            let calls = inner.backing.unmap(base, &runs(&tiles));
            inner.stats.micros += began.elapsed().as_micros() as u64;
            inner.stats.unmap_calls += u64::from(calls);
            inner.stats.tiles_unmapped += tiles.len() as u64;
        }
    }

    /// The heaps free for as long as `old_block` says go back to the system.
    fn give_back(&self, now: u64, old_block: &dyn Fn(u64) -> bool) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let inner = &mut *guard;
        for block in inner.table.trim(now, old_block) {
            inner.backing.give_back(block);
            inner.stats.blocks_given_back += 1;
        }
    }

    /// Moves up to `most` pages out of the sparsest heaps into the free pages
    /// of fuller ones, while the heaps hold a heap's pages and the reserve in
    /// free pages that are not in an empty heap ([`Table::wants_compaction`]),
    /// so that the sparse heaps empty and go back. A page's 64 KiB are copied
    /// by the CPU, its cell (where its views find it) is set, and its tile is
    /// mapped to the new page on the host's queue, before any list submitted
    /// after reads it; its GPU address does not change. `micros`: stops after
    /// that long. The lock is let go of every [`MOVE_BATCH`] pages, for the
    /// windows made on other threads. Returns how many were moved.
    ///
    /// Only to be called when nothing runs on the card (a list that ran before
    /// the new mapping reads the old page, which is not touched, but one that
    /// is writing it would be lost) and no other thread reads or writes pages
    /// by the CPU: `crate::host::at_rest`, which is where [`sweep`] is.
    pub(crate) fn compact(&self, most: usize, micros: u64) -> usize {
        let began = std::time::Instant::now();
        let mut done = 0;
        while done < most {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let inner = &mut *guard;
            let batch = inner.table.compact(MOVE_BATCH.min(most - done));
            if batch.is_empty() {
                break;
            }
            let took = std::time::Instant::now();
            let mut by_region: std::collections::BTreeMap<u64, Vec<(u32, u32, u32)>> = Default::default();
            for m in &batch {
                let (from, to) = (inner.table.cpu_of(m.from.0, m.from.1), inner.table.cpu_of(m.to.0, m.to.1));
                // SAFETY: two different pages of heaps alive, mapped for the
                // CPU for as long as the heaps are; nothing else touches them
                // now (see above).
                unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, PAGE as usize) };
                // The views find the page here from now on.
                m.cell.store(to, Ordering::Release);
                let base = m.at & !(inner.region - 1);
                by_region.entry(base).or_default().push((((m.at - base) / PAGE) as u32, m.to.0, m.to.1));
            }
            for (base, tiles) in by_region {
                inner.stats.move_calls += u64::from(inner.backing.map(base, &runs(&tiles)));
            }
            inner.stats.tiles_moved += batch.len() as u64;
            inner.stats.move_micros += took.elapsed().as_micros() as u64;
            done += batch.len();
            drop(guard);
            if began.elapsed().as_micros() as u64 >= micros {
                break;
            }
        }
        done
    }

    /// Whether compaction has anything to do (see [`Mirror::compact`]).
    #[cfg(test)]
    pub(crate) fn wants_compaction(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).table.wants_compaction()
    }

    pub(crate) fn census(&self) -> Census {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (t, s) = (&inner.table, &inner.stats);
        Census {
            heaps: t.live_blocks(),
            heap_bytes: t.live_blocks() * u64::from(t.block_pages) * PAGE,
            regions: inner.regions.len() as u64,
            windows: s.windows_alive,
            windows_made: s.windows_made,
            pages: t.mapped(),
            idle: t.idle.len() as u64,
            shared: t.shared,
            covered: t.refs,
            tiles_mapped: s.tiles_mapped,
            tiles_unmapped: s.tiles_unmapped,
            map_calls: s.map_calls,
            unmap_calls: s.unmap_calls,
            micros: s.micros,
            given_back: s.blocks_given_back,
            unused: t.unused(),
            tiles_moved: s.tiles_moved,
            move_micros: s.move_micros,
            move_calls: s.move_calls,
            put_off: s.put_off,
            capped: s.capped,
            fallbacks: [0; 6],
            refusals: [0; 3],
        }
    }
}

/// The pages of a window: held while the window lives.
pub(crate) struct View {
    /// The mirror it is of.
    owner: Arc<Mutex<Inner>>,
    /// The title address of the region's first byte.
    base: u64,
    /// Title address of the first page held, and where the CPU finds each page
    /// (cells that compaction sets when it moves a page; `Page::cell`).
    first: u64,
    cells: Vec<Arc<AtomicUsize>>,
}

impl View {
    /// Bytes from the region buffer's start to title address `start`.
    pub(crate) fn bias(&self, start: u64) -> u64 {
        start - self.base
    }

    /// Where the CPU reads and writes title address `address` in the mirror,
    /// and how many bytes from there lie in the same page. (Valid until the
    /// next sweep: compaction may move the page; callers use it for the one
    /// copy or compare, never keep it.)
    pub(crate) fn at(&self, address: u64) -> Option<(*mut u8, usize)> {
        let page = address.checked_sub(self.first)? / PAGE;
        let cpu = self.cells.get(page as usize)?.load(Ordering::Acquire);
        let within = (address % PAGE) as usize;
        Some(((cpu + within) as *mut u8, PAGE as usize - within))
    }

    /// Shaders of the window may write title memory `[from, to)`: no other
    /// window's refresh puts title bytes there until [`View::writing_done`].
    pub(crate) fn writing(&self, from: u64, to: u64) {
        WRITING.fetch_add(1, Ordering::AcqRel);
        self.owner.lock().unwrap_or_else(|e| e.into_inner()).table.declare_writes(from, to);
    }

    /// What [`View::writing`] declared is copied back.
    pub(crate) fn writing_done(&self, from: u64, to: u64) {
        self.owner.lock().unwrap_or_else(|e| e.into_inner()).table.finish_writes(from, to);
        let _ = WRITING.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
    }

    /// The parts of title memory `[from, to)` whose pages some window's
    /// shaders may be writing: what a refresh of this window leaves alone.
    pub(crate) fn others_writing(&self, from: u64, to: u64) -> Vec<(u64, u64)> {
        // Nearly always none anywhere (windows are rarely written by shaders),
        // and this is asked at every refresh: no lock then.
        if WRITING.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        self.owner.lock().unwrap_or_else(|e| e.into_inner()).table.writing_in(from, to)
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let now = crate::host::moment();
        let mut guard = self.owner.lock().unwrap_or_else(|e| e.into_inner());
        guard.table.release(self.first, self.cells.len() as u64, now);
        guard.stats.windows_alive = guard.stats.windows_alive.saturating_sub(1);
        ALIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// The card's side.

/// A heap of the pages and the buffer placed over it, mapped.
struct Block {
    heap: ID3D12Heap,
    placed: ID3D12Resource,
}

/// The real [`Backing`]: reserved buffers, heaps in the PC's memory, tile
/// mappings on the host's queue.
pub(crate) struct D3d {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    /// For the layer (waits for new memory to be resident and mapped, names
    /// and counts the memory made); tests make plain objects.
    layer: bool,
    block_pages: u32,
    /// The bytes of a reserved buffer ([`REGION`]).
    region: u64,
    blocks: Vec<Option<Block>>,
    regions: HashMap<u64, ID3D12Resource>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for D3d {}

fn buffer_desc(bytes: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

impl D3d {
    pub(crate) fn new(device: ID3D12Device, queue: ID3D12CommandQueue, layer: bool, block_pages: u32, region: u64) -> D3d {
        D3d { device, queue, layer, block_pages, region, blocks: Vec::new(), regions: HashMap::new() }
    }
}

impl Backing for D3d {
    fn region(&mut self, base: u64) -> Option<(u64, Option<ID3D12Resource>)> {
        let mut desc = buffer_desc(self.region);
        desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation; nothing is mapped until tiles are.
        if let Err(e) = unsafe { self.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) } {
            tracing::warn!(error = %e, "no reserved buffer for the window mirror: its windows are copies");
            if !self.layer {
                eprintln!("no reserved buffer of {} bytes: {e}", self.region);
            }
            return None;
        }
        let buffer = buffer?;
        if self.layer {
            let region = self.region;
            crate::host::name(&buffer, || format!("window mirror of title memory {base:#x}+{region:#x}"));
        }
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        self.regions.insert(base, buffer.clone());
        Some((gpu, Some(buffer)))
    }

    fn block(&mut self) -> Option<usize> {
        let bytes = u64::from(self.block_pages) * PAGE;
        let flags = D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | if self.layer { crate::host::not_resident() } else { D3D12_HEAP_FLAG_NONE };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
            Alignment: PAGE,
            Flags: flags,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creations in a heap of our own, mapped once.
        let made = unsafe {
            self.device.CreateHeap(&desc, &mut heap).ok().and(heap.take()).and_then(|heap| {
                if self.layer && (crate::host::resident(&self.device, &heap).is_err() || crate::host::mapped(&self.device).is_err()) {
                    return None;
                }
                let mut placed: Option<ID3D12Resource> = None;
                self.device
                    .CreatePlacedResource(&heap, 0, &buffer_desc(bytes), D3D12_RESOURCE_STATE_COMMON, None, &mut placed)
                    .ok()?;
                let placed = placed?;
                let mut cpu: *mut std::ffi::c_void = std::ptr::null_mut();
                placed.Map(0, None, Some(&mut cpu)).ok()?;
                Some((Block { heap, placed }, cpu as usize))
            })
        };
        let Some((block, cpu)) = made else {
            tracing::warn!(bytes, "no heap for the window mirror: its windows are copies");
            return None;
        };
        if self.layer {
            crate::host::name(&block.placed, || "window mirror heap".into());
            crate::procmem::tracked(Some(&block.placed), crate::procmem::Held::Mirror, bytes);
        }
        self.blocks.push(Some(block));
        Some(cpu)
    }

    fn map(&mut self, base: u64, runs: &[Run]) -> u32 {
        let Some(buffer) = self.regions.get(&base) else {
            return 0;
        };
        let mut calls = 0;
        let mut at = 0;
        while at < runs.len() {
            let block = runs[at].block;
            let end = runs[at..].iter().position(|r| r.block != block).map_or(runs.len(), |p| at + p);
            let group = &runs[at..end];
            at = end;
            let Some(Some(heap)) = self.blocks.get(block as usize).map(|b| b.as_ref().map(|b| b.heap.clone())) else {
                continue;
            };
            let n = group.len() as u32;
            let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
                group.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
            let sizes: Vec<D3D12_TILE_REGION_SIZE> = group
                .iter()
                .map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.count, UseBox: false.into(), Width: 1, Height: 1, Depth: 1 })
                .collect();
            let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; group.len()];
            let offsets: Vec<u32> = group.iter().map(|r| r.index).collect();
            let counts: Vec<u32> = group.iter().map(|r| r.count).collect();
            // SAFETY: arrays of `n` entries each that live through the call;
            // tiles inside the buffer (a region is `REGION` bytes), pages
            // inside the heap.
            unsafe {
                self.queue.UpdateTileMappings(
                    buffer,
                    n,
                    Some(coords.as_ptr()),
                    Some(sizes.as_ptr()),
                    &heap,
                    n,
                    Some(flags.as_ptr()),
                    Some(offsets.as_ptr()),
                    Some(counts.as_ptr()),
                    D3D12_TILE_MAPPING_FLAG_NONE,
                );
            }
            calls += 1;
        }
        calls
    }

    fn unmap(&mut self, base: u64, runs: &[Run]) -> u32 {
        let Some(buffer) = self.regions.get(&base) else {
            return 0;
        };
        if runs.is_empty() {
            return 0;
        }
        let n = runs.len() as u32;
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            runs.iter().map(|r| D3D12_TILED_RESOURCE_COORDINATE { X: r.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> = runs
            .iter()
            .map(|r| D3D12_TILE_REGION_SIZE { NumTiles: r.count, UseBox: false.into(), Width: 1, Height: 1, Depth: 1 })
            .collect();
        let flags = vec![D3D12_TILE_RANGE_FLAG_NULL; runs.len()];
        let offsets = vec![0u32; runs.len()];
        let counts: Vec<u32> = runs.iter().map(|r| r.count).collect();
        // SAFETY: as above; no heap with only null ranges.
        unsafe {
            self.queue.UpdateTileMappings(
                buffer,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                None::<&ID3D12Heap>,
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
        1
    }

    fn give_back(&mut self, block: u32) {
        let Some(gone) = self.blocks.get_mut(block as usize).and_then(Option::take) else {
            return;
        };
        if self.layer {
            // Lists in the air may have read its tiles before they were
            // unmapped: it goes when they are done.
            crate::host::retire(gone.placed);
            crate::host::retire(gone.heap);
        }
    }
}

// ---------------------------------------------------------------------------
// The mirror of the layer.

/// Whether a card of tiled resources `tier` gets the mirror: tier 2 or more
/// (a tile with no memory reads zeros there, and a window is read past its
/// end; below, such a read is undefined).
pub(crate) fn tier_ok(tier: i32) -> bool {
    tier >= 2
}

/// The tier of tiled resources the host's card has (0: none).
fn tier(device: &ID3D12Device) -> i32 {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query into a struct of its own size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32)
    };
    if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 }
}

/// The layer's mirror, or why there is none.
fn global() -> Result<&'static Mirror, Fallback> {
    static MIRROR: std::sync::OnceLock<Option<Mirror>> = std::sync::OnceLock::new();
    let host = crate::host::host().ok_or(Fallback::Host)?;
    MIRROR
        .get_or_init(|| {
            let tier = tier(&host.device);
            let on = tier_ok(tier);
            tracing::info!(
                tier,
                on,
                "windows of title memory are views into a mirror of it, each title page held once (VICTORY_WINDOW_MIRROR=1); \
                 tiled resources of tier 2 are needed, otherwise the windows are copies of their own"
            );
            on.then(|| {
                let backing = D3d::new(host.device.clone(), host.queue().clone(), true, BLOCK_PAGES, REGION);
                Mirror::new(Box::new(backing), BLOCK_PAGES)
            })
        })
        .as_ref()
        .ok_or(Fallback::Tier)
}

/// A view of title memory `[start, start + len)` in the layer's mirror: the
/// region's buffer, the GPU address of `start`, and the view holding its
/// pages. The error (counted) means the caller makes a copy as before.
pub(crate) fn view(start: u64, len: u64) -> Result<(ID3D12Resource, u64, View), Fallback> {
    let made = global().and_then(|mirror| {
        let (buffer, gpu, view) = mirror.view(start, len)?;
        Ok((buffer.ok_or(Fallback::Regions)?, gpu, view))
    });
    if let Err(why) = &made {
        FALLBACKS[*why as usize].fetch_add(1, Ordering::Relaxed);
    }
    made
}

/// Before a submission, by the thread that submits: pages no window held for
/// [`KEEP_MS`] are unmapped and go back to the free pages, pages of sparse
/// heaps are moved into fuller ones (a bounded number, only at rest), and a
/// heap that has been free for [`TRIM_MS`] goes back to the system.
pub(crate) fn sweep() {
    if !on() {
        return;
    }
    if let Ok(mirror) = global() {
        // Pages move only when nothing runs on the card and the thread that
        // submits is the one here (`crate::host::at_rest`).
        let moves = if crate::host::at_rest() { MOVE_PER_SWEEP } else { 0 };
        mirror.sweep_with(
            crate::host::moment(),
            &|released| crate::host::long_ago(released, KEEP_MS, KEEP_FRAMES),
            &|since| crate::host::long_ago(since, TRIM_MS, KEEP_FRAMES),
            moves,
        );
    }
}

/// For the lines of memory: what the layer's mirror holds (all zeros while it
/// has none), and the windows that fell back to copies.
pub(crate) fn census() -> Census {
    // (Not `global()` with the switch off: that makes the mirror.)
    if !on() {
        return Census::default();
    }
    let mut census = global().map(Mirror::census).unwrap_or_default();
    census.fallbacks = FALLBACKS.each_ref().map(|n| n.load(Ordering::Relaxed));
    census.refusals = REFUSALS.each_ref().map(|n| n.load(Ordering::Relaxed));
    census
}

/// With the frame line, in step with the others (`crate::shadow::exact_line`):
/// every five seconds while the switch is on, what the mirror did, per frame:
/// windows served, tiles mapped and unmapped, what it saves against separate
/// copies, and the fallbacks by reason.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    static LAST: Mutex<Option<(u64, f64, Census)>> = Mutex::new(None);
    let now = crate::host::now_ms();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let (since, seen, before) = last.get_or_insert((now, 0.0, Census::default()));
    *seen += frames;
    if now < *since + 5000 {
        return;
    }
    let c = census();
    if c.windows_made == 0 && c.fallbacks.iter().all(|&n| n == 0) {
        return;
    }
    tracing::info!("{}", line_text(&c, before, *seen, (now - *since) as f64 / 1000.0));
    *last = Some((now, 0.0, c));
}

/// The text of [`line`]: `c` is what the mirror holds now, `before` what it
/// held at the last line, `frames` and `secs` how many frames and seconds
/// there were in between.
fn line_text(c: &Census, before: &Census, frames: f64, secs: f64) -> String {
    let per = |after: u64, before: u64| after.saturating_sub(before) as f64 / frames.max(1.0);
    let per_second = |after: u64, before: u64| after.saturating_sub(before) as f64 / secs.max(0.001);
    let mb = |bytes: u64| bytes >> 20;
    let fell: Vec<String> = Fallback::ALL.iter().map(|&f| format!("{} {}", f.name(), c.fallbacks[f as usize])).collect();
    let left_null: Vec<String> = Refusal::ALL.iter().map(|&r| format!("{} {}", r.name(), c.refusals[r as usize])).collect();
    format!(
        "window mirror (VICTORY_WINDOW_MIRROR=1), per frame over the last {secs:.0} s: {:.2} windows served as views, {:.1} tiles mapped in \
         {:.2} calls, {:.1} tiles unmapped in {:.2} calls, {:.2} ms in those calls | now: {} windows alive cover {} MB of title \
         pages, which separate copies would hold; the mirror holds {} pages ({} MB; {} of them shared by more than one window, {} held \
         by none, {} MB), so {} MB are saved; {} heaps hold {} MB, of which {} MB are mapped and {} MB unused ({:.1} %), behind {} \
         reserved buffers | compaction, per second: {:.1} tiles moved in {:.2} ms and {:.2} calls; since the start {} moved, {} sweeps \
         put off (the host not at rest), {} sweeps out of pages or time with more to move; heaps given back: {} in these seconds, \
         {} since the start | windows made as copies of their own instead, since the start: {} | buffer views over windows left null \
         instead of made (a copy's view is refused there too; a shader view the card cannot size removes the device), since the start: {}",
        per(c.windows_made, before.windows_made),
        per(c.tiles_mapped, before.tiles_mapped),
        per(c.map_calls, before.map_calls),
        per(c.tiles_unmapped, before.tiles_unmapped),
        per(c.unmap_calls, before.unmap_calls),
        c.micros.saturating_sub(before.micros) as f64 / 1000.0 / frames.max(1.0),
        c.windows,
        mb(c.covered * PAGE),
        c.pages,
        mb(c.pages * PAGE),
        c.shared,
        c.idle,
        mb(c.idle * PAGE),
        mb(c.saved()),
        c.heaps,
        mb(c.heap_bytes),
        mb(c.pages * PAGE),
        mb(c.unused * PAGE),
        c.unused_percent(),
        c.regions,
        per_second(c.tiles_moved, before.tiles_moved),
        c.move_micros.saturating_sub(before.move_micros) as f64 / 1000.0 / secs.max(0.001),
        per_second(c.move_calls, before.move_calls),
        c.tiles_moved,
        c.put_off,
        c.capped,
        c.given_back.saturating_sub(before.given_back),
        c.given_back,
        fell.join(", "),
        left_null.join(", ")
    )
}

/// Of title windows `keys` (start, bytes), those that overlap `[at, at + len)`:
/// what the title freeing that memory lets go of.
pub(crate) fn overlapping(keys: impl Iterator<Item = (u64, u64)>, at: u64, len: u64) -> Vec<(u64, u64)> {
    if len == 0 {
        return Vec::new();
    }
    let end = at.saturating_add(len);
    keys.filter(|&(start, bytes)| start < end && start + bytes > at).collect()
}

/// A mirror over a backing with no card: heaps are plain memory, and the calls
/// it is asked for are kept. For the tests here and those of what reads and
/// writes through a view (`crate::shadow`).
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Calls {
        pub(crate) maps: Vec<(u64, Vec<Run>)>,
        pub(crate) unmaps: Vec<(u64, Vec<Run>)>,
        pub(crate) given: Vec<u32>,
        blocks: Vec<Vec<u8>>,
    }

    struct Fake {
        calls: Arc<Mutex<Calls>>,
        /// Heaps it makes before it refuses.
        heaps: usize,
        regions: usize,
        block_pages: usize,
    }

    impl Backing for Fake {
        fn region(&mut self, base: u64) -> Option<(u64, Option<ID3D12Resource>)> {
            if self.regions == 0 {
                return None;
            }
            self.regions -= 1;
            Some((0x10_0000_0000 + (base >> 32) * REGION, None))
        }

        fn block(&mut self) -> Option<usize> {
            if self.heaps == 0 {
                return None;
            }
            self.heaps -= 1;
            let mut calls = self.calls.lock().unwrap();
            calls.blocks.push(vec![0; self.block_pages * PAGE as usize]);
            Some(calls.blocks.last().unwrap().as_ptr() as usize)
        }

        fn map(&mut self, base: u64, runs: &[Run]) -> u32 {
            self.calls.lock().unwrap().maps.push((base, runs.to_vec()));
            1
        }

        fn unmap(&mut self, base: u64, runs: &[Run]) -> u32 {
            self.calls.lock().unwrap().unmaps.push((base, runs.to_vec()));
            1
        }

        fn give_back(&mut self, block: u32) {
            self.calls.lock().unwrap().given.push(block);
        }
    }

    /// A mirror of heaps of 8 pages of which `heaps` can be made and `regions`
    /// reserved buffers; the calls it gets.
    pub(crate) fn fake_mirror(heaps: usize, regions: usize) -> (Mirror, Arc<Mutex<Calls>>) {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let fake = Fake { calls: calls.clone(), heaps, regions, block_pages: 8 };
        (Mirror::new(Box::new(fake), 8), calls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: u64 = 7 << 32;

    // The arithmetic.

    #[test]
    fn a_window_covers_the_pages_it_touches() {
        // Page aligned: exactly its pages.
        assert_eq!(span(BASE + 0x1_0000, 4 * PAGE), Ok(Span { base: BASE, first: BASE + 0x1_0000, pages: 4 }));
        // Not aligned: the page it starts in and the one it ends in.
        let s = span(BASE + 0x1_0100, 4 * PAGE).unwrap();
        assert_eq!((s.first, s.pages), (BASE + 0x1_0000, 5));
        // A byte, and nothing (asked for with no length): one page.
        assert_eq!(span(BASE + 5 * PAGE + 7, 1).unwrap().pages, 1);
        assert_eq!(span(BASE + 5 * PAGE + 7, 0).unwrap().pages, 1);
        // Ending exactly on a page line: no page more.
        assert_eq!(span(BASE + 0x4000, PAGE - 0x4000).unwrap().pages, 1);
        assert_eq!(span(BASE + 0x4000, PAGE - 0x4000 + 1).unwrap().pages, 2);
    }

    #[test]
    fn a_page_is_a_tile_of_its_regions_buffer_by_its_distance_from_the_regions_start() {
        let s = span(BASE + 3 * PAGE + 9, 2 * PAGE).unwrap();
        assert_eq!((s.tile(0), s.tile(1), s.tile(2)), (3, 4, 5));
        assert_eq!(s.page(2), BASE + 5 * PAGE);
        // The last tile of a region.
        let last = span(BASE + REGION - PAGE, PAGE).unwrap();
        assert_eq!(last.tile(0), (REGION / PAGE - 1) as u32);
    }

    #[test]
    fn only_a_card_with_tiled_resources_of_tier_two_gets_the_mirror() {
        assert!(!tier_ok(0), "none");
        assert!(!tier_ok(1), "a tile with no memory is not read as zeros");
        assert!(tier_ok(2));
        assert!(tier_ok(3));
        // The reasons are counted apart and named.
        let names: std::collections::HashSet<&str> = Fallback::ALL.iter().map(|f| f.name()).collect();
        assert_eq!(names.len(), Fallback::ALL.len());
        assert!(Fallback::ALL.iter().enumerate().all(|(i, &f)| f as usize == i), "the counters are indexed by reason");
    }

    #[test]
    fn a_window_across_a_regions_end_is_not_mirrored() {
        assert_eq!(span(BASE + REGION - PAGE, PAGE), Ok(Span { base: BASE, first: BASE + REGION - PAGE, pages: 1 }));
        assert_eq!(span(BASE + REGION - PAGE, PAGE + 1), Err(Fallback::Crosses));
        assert_eq!(span(BASE + REGION - 1, 2), Err(Fallback::Crosses));
        assert_eq!(span(u64::MAX - 10, 100), Err(Fallback::Crosses));
        // Asked for with no length at the last byte: still inside.
        assert!(span(BASE + REGION - 1, 0).is_ok());
    }

    /// The device removal of 2026-12-01: the views of the title buffer that ends on a 4 GiB line were
    /// 775,700 dwords from dword 1,072,966,124 of the region's buffer, and so on, all ending at the
    /// buffer's end, 4 GiB. The card refuses (and the layer removes the device for) a shader view of a
    /// 4 GiB buffer that ends in its last eight elements, so a window that reaches the last tile of a
    /// region is not a view into the mirror.
    #[test]
    fn a_window_that_reaches_a_regions_last_tile_is_not_mirrored() {
        let (mirror, calls) = fake::fake_mirror(16, 4);
        let end = BASE + REGION;
        // The evidence: a buffer of 775,700 dwords that ends where the region does.
        assert_eq!(mirror.view(end - 775_700 * 4, 775_700 * 4).err(), Some(Fallback::Edge));
        // Just inside the last tile, and the last byte: also not.
        assert_eq!(mirror.view(end - PAGE, 1).err(), Some(Fallback::Edge));
        assert_eq!(mirror.view(end - 1, 1).err(), Some(Fallback::Edge));
        assert_eq!(mirror.view(end - 1, 0).err(), Some(Fallback::Edge), "asked for with no length");
        // Nothing was held or mapped for them.
        assert!(calls.lock().unwrap().maps.is_empty());
        assert_eq!(mirror.census().pages, 0);
        // The window that ends where the last tile begins is a view; so is one far from the end.
        assert!(mirror.view(end - PAGE - 100, 100).is_ok());
        assert!(mirror.view(end - 10 * PAGE, 3 * PAGE).is_ok());
        // Across the line it is still the other reason.
        assert_eq!(mirror.view(end - PAGE, PAGE + 1).err(), Some(Fallback::Crosses));
    }

    #[test]
    fn the_edge_is_the_last_tile_of_the_region_whatever_its_size() {
        const SMALL: u64 = 64 << 20;
        let base = 5 * SMALL;
        assert!(!at_the_edge(SMALL, base, 1));
        assert!(!at_the_edge(SMALL, base + SMALL - PAGE - 1, 1));
        assert!(!at_the_edge(SMALL, base + SMALL - 2 * PAGE, PAGE), "ends where the last tile begins");
        assert!(at_the_edge(SMALL, base + SMALL - 2 * PAGE, PAGE + 1));
        assert!(at_the_edge(SMALL, base + SMALL - PAGE, 1));
        assert!(at_the_edge(SMALL, base + SMALL - 1, 0));
        // A region of 4 GiB at 4 GiB lines: the same.
        assert!(at_the_edge(REGION, BASE + REGION - 16, 16));
        assert!(!at_the_edge(REGION, BASE, REGION - PAGE));
        assert!(at_the_edge(REGION, BASE, REGION - PAGE + 1));
    }

    /// The card refuses (and the layer removes the device for) a shader view of a 4 GiB buffer that
    /// ends in the buffer's last eight elements, which a copy's buffer never is. The views of 2026-12-01.
    #[test]
    fn a_shader_view_of_a_regions_buffer_stays_inside_the_window_and_below_what_the_card_sizes() {
        // The evidence: five views of one title buffer that ends where the region does, as dwords
        // of the region's buffer (first, count).
        let evidence = [(1_072_966_124u64, 775_700u64), (1_072_971_016, 770_808), (1_072_971_508, 770_316), (1_072_971_568, 770_256), (1_072_971_628, 770_196)];
        let end = REGION;
        // (An edge window cannot be a view; this is what a view over it would have been.)
        let (lo, hi) = (end - 775_700 * 4 - 0x40, end);
        for (first, count) in evidence {
            let (from, to) = (first * 4, (first + count) * 4);
            assert_eq!(to, end, "it ends at the buffer's end");
            // The window's own bytes: where a copy's view, which ends at its copy's end, is.
            assert_eq!(within(lo, hi, from, to), Ok(()));
            // But the card cannot size it.
            assert!(to > srv_limit(REGION, 4), "{first} {count}");
            // One more element asked for: past the window, as past a copy.
            assert_eq!(within(lo, hi, from, to + 4), Err(Refusal::Past));
        }
        // A window with room to spare before the edge: a view asking for more than the window
        // has, from inside it, is past it (and was before: it ended inside the region's buffer).
        let (lo, hi) = (end - (16 << 20) - 0x2000, end - (16 << 20));
        let from = lo + 0x100;
        assert_eq!(within(lo, hi, from, hi), Ok(()));
        assert_eq!(within(lo, hi, from, from + 775_701 * 4), Err(Refusal::Past));
        assert_eq!(within(lo, hi, from, from + 775_700 * 4), Err(Refusal::Past));
        assert!(from + 775_700 * 4 < srv_limit(REGION, 4), "inside the region's buffer: what was taken");
        // Before the window's first byte (a title view that began before the memory the window has).
        assert_eq!(within(lo, hi, lo - 16, lo + 16), Err(Refusal::Before));
        assert_eq!(within(lo, hi, lo, lo + 16), Ok(()));
        // Other sizes: nothing changes below 4 GiB; at 4 GiB the last eight elements are out, as the
        // card measured: bytes 8, 16-bit 16, dwords and raw 32, 16-byte elements 128 bytes.
        assert_eq!(srv_limit(3 << 30, 4), 3 << 30);
        assert_eq!(srv_limit(1, 1), 1);
        assert_eq!(srv_limit(REGION, 1), REGION - 8);
        assert_eq!(srv_limit(REGION, 2), REGION - 16);
        assert_eq!(srv_limit(REGION, 4), REGION - 32);
        assert_eq!(srv_limit(REGION, 16), REGION - 128);
        assert_eq!(srv_limit(2 * REGION, 4), REGION - 32);
    }

    /// The counts of what is left null are in the mirror's line, with the new reason of fallback.
    #[test]
    fn the_line_says_the_windows_made_as_copies_for_the_edge_and_the_views_left_null() {
        let c = Census { fallbacks: [0, 1, 0, 0, 0, 7], refusals: [2, 3, 5], windows_made: 10, ..Default::default() };
        let text = line_text(&c, &Census::default(), 100.0, 5.0);
        assert!(text.contains("in a region's last tile 7"), "{text}");
        assert!(
            text.ends_with("before the window's start 2, past the window's end 3, ending in the last 8 elements of 4 GiB 5"),
            "{text}"
        );
    }

    #[test]
    fn tiles_next_to_one_another_that_go_to_pages_next_to_one_another_are_one_run() {
        // Tiles 4, 5, 6 to pages 10, 11, 12 of heap 0; tile 7 to page 40; tile 9 to page 41 (a tile between).
        let tiles = [(6, 0, 12), (4, 0, 10), (5, 0, 11), (7, 0, 40), (9, 0, 41)];
        assert_eq!(
            runs(&tiles),
            [
                Run { tile: 4, block: 0, index: 10, count: 3 },
                Run { tile: 7, block: 0, index: 40, count: 1 },
                Run { tile: 9, block: 0, index: 41, count: 1 },
            ]
        );
        // The same tile numbers in two heaps are not one run, and come heap by heap.
        let two = [(2, 1, 5), (1, 0, 3), (3, 1, 6), (2, 0, 4)];
        assert_eq!(
            runs(&two),
            [Run { tile: 1, block: 0, index: 3, count: 2 }, Run { tile: 2, block: 1, index: 5, count: 2 }]
        );
        // Unmapping: the run is of tiles alone.
        let gone = [(8, 0, 8), (9, 0, 9), (10, 0, 10), (20, 0, 20)];
        assert_eq!(runs(&gone), [Run { tile: 8, block: 0, index: 8, count: 3 }, Run { tile: 20, block: 0, index: 20, count: 1 }]);
        assert!(runs(&[]).is_empty());
    }

    #[test]
    fn the_windows_that_a_free_overlaps_are_found_by_their_ends() {
        let windows = [(0x1000u64, 0x1000u64), (0x2000, 0x1000), (0x3000, 0x2000), (0x8000, 0x1000)];
        let hit = |at, len| overlapping(windows.iter().copied(), at, len);
        assert_eq!(hit(0x2000, 0x1000), [(0x2000, 0x1000)]);
        // One byte into the next window, and one byte short of it.
        assert_eq!(hit(0x2fff, 2), [(0x2000, 0x1000), (0x3000, 0x2000)]);
        assert_eq!(hit(0x2000, 0xfff), [(0x2000, 0x1000)]);
        assert!(hit(0x5000, 0x3000).is_empty());
        assert_eq!(hit(0, u64::MAX).len(), 4);
        assert!(hit(0x4000, 0).is_empty(), "nothing freed overlaps nothing");
    }

    // The table.

    /// Makes heaps for a table (up to `fail_after` of them): each is at a
    /// fake CPU address of its own, 16 MiB from the one before.
    fn grower(table_blocks: &mut u32, fail_after: u32) -> impl FnMut() -> Option<usize> + '_ {
        move || {
            if *table_blocks >= fail_after {
                return None;
            }
            *table_blocks += 1;
            Some(0x10_0000_0000 + *table_blocks as usize * 0x100_0000)
        }
    }

    /// What the mirror does with `moves` after the table has made them: the
    /// views' cells are set to the new pages.
    fn applied(table: &Table, moves: &[Move]) {
        for m in moves {
            m.cell.store(table.cpu_of(m.to.0, m.to.1), Ordering::Release);
        }
    }

    #[test]
    fn windows_over_the_same_pages_hold_each_title_page_once() {
        let mut table = Table::new(16);
        let mut made = 0;
        // Four pages, and four pages two further on: pages 2 and 3 are in both.
        let a = span(BASE, 4 * PAGE).unwrap();
        let b = span(BASE + 2 * PAGE, 4 * PAGE).unwrap();
        let held_a = table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        let held_b = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held_a.fresh.len(), 4);
        assert_eq!(held_b.fresh.len(), 2, "only the pages not mapped yet are new");
        // The shared pages are the same heap pages.
        assert_eq!(held_a.slots[2..], held_b.slots[..2]);
        assert_eq!((table.mapped(), table.refs, table.shared), (6, 8, 2));
        // A third window over the same ones: nothing new, three holders.
        let held_c = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert!(held_c.fresh.is_empty());
        assert_eq!((table.mapped(), table.refs, table.shared), (6, 12, 4));
        assert_eq!(made, 1, "one heap of 16 pages was enough");
    }

    #[test]
    fn a_page_goes_idle_when_its_last_window_lets_go_and_stays_until_it_is_old() {
        let mut table = Table::new(8);
        let mut made = 0;
        let a = span(BASE, 3 * PAGE).unwrap();
        let b = span(BASE + PAGE, 3 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        // a goes: its first page is held by nobody now; the other two by b.
        table.release(a.first, a.pages, 100);
        assert_eq!((table.idle.len(), table.shared, table.refs), (1, 0, 3));
        // Not old yet: nothing goes.
        assert!(table.sweep(&|released| released + 50 <= 120).is_empty());
        assert_eq!(table.mapped(), 4);
        // Old: the idle page goes back, the held ones stay.
        assert_eq!(table.sweep(&|released| released + 50 <= 160), [BASE]);
        assert_eq!((table.mapped(), table.idle.len()), (3, 0));
        // And is the first the next window gets.
        let again = span(BASE + 8 * PAGE, PAGE).unwrap();
        let held = table.hold(&again, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.fresh, [(BASE + 8 * PAGE, 0, 0, true)], "a page that held title bytes before");
    }

    #[test]
    fn a_page_that_held_other_title_bytes_is_zeroed_before_it_is_mapped_again() {
        let (mirror, _) = fake_mirror(9, 9);
        let (_, _, a) = mirror.view(BASE, 2 * PAGE).unwrap();
        // The pages of a window: filled by the CPU with what title memory holds.
        for k in 0..2 {
            let (p, _) = a.at(BASE + k * PAGE).unwrap();
            // SAFETY: the fake heap's memory.
            unsafe { std::ptr::write_bytes(p, 0xCC, PAGE as usize) };
        }
        drop(a);
        mirror.sweep(0, &|_| true, &|_| false);
        // Other title pages take them: all zeros, as the buffer of a copy is made.
        let (_, _, b) = mirror.view(BASE + 50 * PAGE, 3 * PAGE).unwrap();
        for k in 0..3 {
            let (p, room) = b.at(BASE + (50 + k) * PAGE).unwrap();
            // SAFETY: as above.
            let page = unsafe { std::slice::from_raw_parts(p, room) };
            assert!(page.iter().all(|&x| x == 0), "page {k} holds what the title page before it held");
        }
    }

    #[test]
    fn a_page_held_again_is_not_swept() {
        let mut table = Table::new(8);
        let mut made = 0;
        let a = span(BASE, 2 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        table.release(a.first, a.pages, 10);
        assert_eq!(table.idle.len(), 2);
        let held = table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        assert!(held.fresh.is_empty(), "still mapped");
        assert!(table.idle.is_empty());
        assert!(table.sweep(&|_| true).is_empty());
        assert_eq!(table.mapped(), 2);
    }

    #[test]
    fn a_hold_that_cannot_get_room_changes_nothing() {
        let mut table = Table::new(4);
        let mut made = 0;
        let a = span(BASE, 3 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 1)).unwrap();
        // Six more pages would take a second heap, which the card refuses.
        let big = span(BASE + 2 * PAGE, 6 * PAGE).unwrap();
        assert!(table.hold(&big, &mut grower(&mut made, 1)).is_none());
        assert_eq!((table.mapped(), table.refs, table.shared), (3, 3, 0));
        assert_eq!(table.free, 1);
        // The pages that were there are held once and let go once.
        table.release(a.first, a.pages, 1);
        assert_eq!(table.refs, 0);
    }

    #[test]
    fn the_fullest_heap_with_a_free_page_fills_first_and_the_emptiest_last() {
        let mut table = Table::new(4);
        let mut made = 0;
        let a = span(BASE, 12 * PAGE).unwrap();
        let held = table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.slots[..5], [(0, 0), (0, 1), (0, 2), (0, 3), (1, 0)], "an empty heap is filled from its lowest page");
        // Pages 2, 4 to 6 and 8, 9 of the title go back: heap 0 has one free
        // page, heap 1 three, heap 2 two.
        for (page, count) in [(2, 1), (4, 3), (8, 2)] {
            table.release(BASE + page * PAGE, count, 5);
        }
        assert_eq!(table.sweep(&|_| true).len(), 6);
        table.check();
        // The next pages take the fullest heap's free page, then the next fullest's, and the sparse heap last
        // (the lowest heap would have taken them all first).
        let b = span(BASE + 40 * PAGE, 4 * PAGE).unwrap();
        let held = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.slots, [(0, 2), (2, 0), (2, 1), (1, 0)]);
        assert_eq!(made, 3, "no heap was made: the free pages were enough");
        table.check();
    }

    #[test]
    fn a_hold_makes_a_heap_only_when_the_free_pages_are_too_few_and_uses_them_first() {
        let mut table = Table::new(4);
        let mut made = 0;
        let a = span(BASE, 6 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        // Two free pages are left in heap 1; five are asked for: the free ones first, then a new heap.
        let b = span(BASE + 10 * PAGE, 5 * PAGE).unwrap();
        let held = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.slots, [(1, 2), (1, 3), (2, 0), (2, 1), (2, 2)]);
        assert_eq!(made, 3);
        table.check();
    }

    #[test]
    fn a_heap_that_has_been_free_a_long_time_goes_back_but_a_reserve_stays() {
        let mut table = Table::new(2);
        let mut made = 0;
        let a = span(BASE, 6 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(table.live_blocks(), 3);
        table.release(a.first, a.pages, 1);
        assert_eq!(table.sweep(&|_| true).len(), 6);
        // First look: all three are free, since now.
        assert!(table.trim(10, &|since| since + 100 <= 10).is_empty());
        // Later: the two above the lowest go.
        assert_eq!(table.trim(200, &|since| since + 100 <= 200), [1, 2]);
        assert_eq!(table.live_blocks(), 1);
        // New pages come from the one that is left, and then from a new heap.
        let b = span(BASE + 100 * PAGE, 3 * PAGE).unwrap();
        let held = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.slots, [(0, 0), (0, 1), (3, 0)]);
        assert_eq!(made, 4, "the heap numbers go on");
    }

    #[test]
    fn a_heap_that_is_in_use_is_not_given_back() {
        let mut table = Table::new(2);
        let mut made = 0;
        let a = span(BASE, 4 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        table.release(a.first, 2, 1);
        table.sweep(&|_| true);
        table.trim(5, &|_| true);
        assert!(table.trim(500, &|_| true).is_empty(), "heap 1 holds two pages still, and heap 0 is the reserve");
        // With more pages mapped the reserve is a fiftieth of them, and an empty heap above it goes.
        let mut table = Table::new(2);
        let mut made = 0;
        let big = span(BASE, 200 * PAGE).unwrap();
        table.hold(&big, &mut grower(&mut made, 999)).unwrap();
        assert_eq!(table.live_blocks(), 100);
        table.release(big.first + 192 * PAGE, 8, 1);
        table.sweep(&|_| true);
        assert_eq!(table.reserve(), 3, "a fiftieth of 192 pages is 3 (a heap's 2 pages at least)");
        // Four heaps are empty (8 free pages); two go and four free pages stay, the reserve being 3.
        assert_eq!(table.trim(1, &|_| true), [98, 99]);
        assert_eq!((table.free, table.live_blocks()), (4, 98));
    }

    #[test]
    fn a_sparse_heap_is_emptied_by_moving_its_pages_into_fuller_ones() {
        // Five heaps of 8 pages full; three pages go back from each of the first four, seven from the fifth
        // (one of its pages is left, the title's page 39).
        let mut table = Table::new(8);
        let mut made = 0;
        let a = span(BASE, 40 * PAGE).unwrap();
        let held = table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        for heap in 0..4u64 {
            table.release(BASE + heap * 8 * PAGE, 3, 1);
        }
        table.release(BASE + 32 * PAGE, 7, 1);
        assert_eq!(table.sweep(&|_| true).len(), 19);
        table.check();
        assert_eq!((table.free, table.partial_free(), table.reserve()), (19, 19, 8));
        assert!(table.wants_compaction(), "19 free pages in heaps that are not empty: a heap's 8 and the reserve of 8 and 3 more");
        let page39 = held.cells[39].clone();
        let was = page39.load(Ordering::Relaxed);
        assert_eq!(was, table.cpu_of(4, 7));
        let moves = table.compact(100);
        assert_eq!(moves.len(), 1, "one page was in the way of heap 4 being empty");
        assert_eq!((moves[0].at, moves[0].from, moves[0].to), (BASE + 39 * PAGE, (4, 7), (0, 0)), "into the fullest heap that has room, its lowest free page");
        // The table says it is there; the cell says so when the caller has copied the bytes.
        assert_eq!(page39.load(Ordering::Relaxed), was);
        applied(&table, &moves);
        assert_eq!(page39.load(Ordering::Relaxed), table.cpu_of(0, 0));
        table.check();
        assert_eq!(table.order.last(), Some(&(8, 4)), "heap 4 is empty");
        assert!(!table.wants_compaction(), "11 free pages are left in the heaps with pages, under a heap's 8 and the reserve");
        assert!(table.compact(100).is_empty());
        // It is empty: it goes back (the reserve of 8 stays: the 11 free pages of the others and 8 of its own).
        assert_eq!(table.trim(1, &|_| true), [4]);
        assert_eq!((table.free, table.live_blocks()), (11, 4));
        table.check();
    }

    #[test]
    fn what_shaders_may_write_stays_where_it_is() {
        let mut table = Table::new(8);
        let mut made = 0;
        let a = span(BASE, 40 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        for heap in 0..4u64 {
            table.release(BASE + heap * 8 * PAGE, 3, 1);
        }
        table.release(BASE + 32 * PAGE, 7, 1);
        table.sweep(&|_| true);
        // The page that keeps heap 4 from being empty may be written by shaders: heap 4 stays as it is, and
        // the sparsest of the others is the one that is emptied (heap 3, whose 5 pages go to heaps 0 and 1).
        table.declare_writes(BASE + 39 * PAGE + 5, BASE + 39 * PAGE + 6);
        let moves = table.compact(100);
        assert_eq!(moves.len(), 5, "{moves:?}");
        assert!(moves.iter().all(|m| m.from.0 == 3), "nothing leaves heap 4: {moves:?}");
        assert!(moves.iter().all(|m| m.at != BASE + 39 * PAGE), "the written page was not moved");
        assert_eq!(table.pages[&(BASE + 39 * PAGE)].block, 4);
        applied(&table, &moves);
        table.check();
        // Once shaders are done with it, it can go: heap 4 is the sparsest again.
        table.finish_writes(BASE + 39 * PAGE + 5, BASE + 39 * PAGE + 6);
        assert!(table.drainable(4));
    }

    #[test]
    fn compaction_moves_no_more_than_it_is_asked_and_goes_on_where_it_stopped() {
        let mut table = Table::new(8);
        let mut made = 0;
        // Eight heaps full; two pages are left of the last one, and 2 are free in each of the first six.
        let a = span(BASE, 64 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        for heap in 0..6u64 {
            table.release(BASE + heap * 8 * PAGE, 2, 1);
        }
        table.release(BASE + 56 * PAGE, 6, 1);
        table.sweep(&|_| true);
        // 18 free pages, a heap's 8 and the reserve of 8 are 16: heap 7 (2 pages) is the one to empty.
        assert!(table.wants_compaction());
        let first = table.compact(1);
        assert_eq!(first.len(), 1);
        applied(&table, &first);
        table.check();
        // The same heap goes on (it has most free pages now), not another one.
        let rest = table.compact(100);
        assert_eq!(rest.len(), 1);
        assert!(first.iter().chain(&rest).all(|m| m.from.0 == 7), "{first:?} {rest:?}");
        applied(&table, &rest);
        table.check();
        assert_eq!(table.order.last(), Some(&(8, 7)));
        assert!(table.compact(100).is_empty(), "10 free pages are left in heaps with pages: under 16");
    }

    #[test]
    fn compaction_leaves_what_is_free_at_a_heap_and_the_reserve_and_no_more() {
        // Many pages, spread over heaps: the free pages left in heaps with pages end under a heap and the
        // reserve, and every title page is where the table says, once.
        let mut table = Table::new(16);
        let mut made = 0;
        let a = span(BASE, 1600 * PAGE).unwrap();
        let held = table.hold(&a, &mut grower(&mut made, 999)).unwrap();
        // Every third page goes back, and every seventh of the rest.
        for k in 0..1600u64 {
            if k % 3 == 0 || k % 7 == 0 {
                table.release(BASE + k * PAGE, 1, 1);
            }
        }
        table.sweep(&|_| true);
        table.check();
        let before = table.pages.len();
        let mut all = Vec::new();
        loop {
            let moves = table.compact(64);
            if moves.is_empty() {
                break;
            }
            applied(&table, &moves);
            all.extend(moves);
            table.check();
        }
        assert!(!all.is_empty());
        assert_eq!(table.pages.len(), before, "no page was lost or made");
        assert!(table.partial_free() < 16 + table.reserve(), "{} free in heaps with pages", table.partial_free());
        let empty = table.order.iter().filter(|&&(n, _)| n == 16).count();
        let gone = table.trim(1, &|_| true).len();
        assert!(gone > 0 && gone <= empty);
        assert!(table.free >= table.reserve(), "the reserve stays");
        table.check();
        // The title page k is where every view that holds it finds it.
        for (k, cell) in held.cells.iter().enumerate() {
            if let Some(page) = table.pages.get(&(BASE + k as u64 * PAGE)) {
                assert_eq!(cell.load(Ordering::Relaxed), table.cpu_of(page.block, page.index));
            }
        }
    }

    #[test]
    fn nothing_moves_while_the_free_pages_are_in_empty_heaps_or_under_a_heap_and_the_reserve() {
        let mut table = Table::new(8);
        let mut made = 0;
        let a = span(BASE, 16 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        // Heap 0 is empty, and heap 1 has one page left: moving that page would only turn a free page of
        // heap 1 into one of heap 0 (the empty heap goes back by itself; what is free in it is not slack).
        table.release(BASE, 8, 1);
        table.release(BASE + 8 * PAGE, 7, 1);
        table.sweep(&|_| true);
        assert_eq!((table.free, table.partial_free()), (15, 7));
        assert!(!table.wants_compaction());
        assert!(table.compact(10).is_empty());
        table.check();
    }

    #[test]
    fn a_heap_given_back_is_not_a_place_for_pages() {
        let mut table = Table::new(2);
        let mut made = 0;
        let a = span(BASE, 8 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        table.release(a.first + 4 * PAGE, 4, 1);
        table.sweep(&|_| true);
        // Heaps 2 and 3 are empty; the reserve of 2 free pages stays, so one of them goes (the highest).
        assert_eq!(table.trim(1, &|_| true), [3]);
        table.check();
        let b = span(BASE + 50 * PAGE, 3 * PAGE).unwrap();
        let held = table.hold(&b, &mut grower(&mut made, 9)).unwrap();
        assert_eq!(held.slots, [(2, 0), (2, 1), (4, 0)], "heap 3 is gone and its number is not used again");
        table.check();
    }

    #[test]
    fn pages_some_shaders_write_are_left_to_them_and_named_for_the_others() {
        let mut table = Table::new(16);
        let mut made = 0;
        let a = span(BASE, 6 * PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        // Shaders declare 100 bytes into page 1 to 100 bytes into page 3.
        table.declare_writes(BASE + PAGE + 100, BASE + 3 * PAGE + 100);
        assert_eq!(table.writing_in(BASE, BASE + 6 * PAGE), [(BASE + PAGE, BASE + 4 * PAGE)]);
        // Cut to what is asked about.
        assert_eq!(table.writing_in(BASE + PAGE + 10, BASE + PAGE + 20), [(BASE + PAGE + 10, BASE + PAGE + 20)]);
        assert!(table.writing_in(BASE + 4 * PAGE, BASE + 6 * PAGE).is_empty());
        // A second window declares page 3 too.
        table.declare_writes(BASE + 3 * PAGE, BASE + 3 * PAGE + 8);
        table.finish_writes(BASE + PAGE + 100, BASE + 3 * PAGE + 100);
        assert_eq!(table.writing_in(BASE, BASE + 6 * PAGE), [(BASE + 3 * PAGE, BASE + 4 * PAGE)]);
        table.finish_writes(BASE + 3 * PAGE, BASE + 3 * PAGE + 8);
        assert!(table.writing_in(BASE, BASE + 6 * PAGE).is_empty());
        // A page nobody maps is nobody's.
        assert!(table.writing_in(BASE + 20 * PAGE, BASE + 21 * PAGE).is_empty());
    }

    #[test]
    fn a_page_shaders_may_write_is_not_swept_even_when_idle() {
        let mut table = Table::new(4);
        let mut made = 0;
        let a = span(BASE, PAGE).unwrap();
        table.hold(&a, &mut grower(&mut made, 9)).unwrap();
        table.declare_writes(BASE, BASE + PAGE);
        table.release(a.first, 1, 1);
        assert!(table.sweep(&|_| true).is_empty());
        table.finish_writes(BASE, BASE + PAGE);
        assert_eq!(table.sweep(&|_| true), [BASE]);
    }

    // The mirror, over a backing that only keeps count (`super::fake`).
    use super::fake::fake_mirror;

    #[test]
    fn two_windows_share_pages_and_the_card_is_told_of_the_new_ones_only() {
        let (mirror, calls) = fake_mirror(9, 9);
        let (_, gpu_a, a) = mirror.view(BASE + 0x1_0000, 4 * PAGE).unwrap();
        let (_, gpu_b, b) = mirror.view(BASE + 3 * PAGE, 4 * PAGE).unwrap();
        // A title address has one GPU address whichever window shows it.
        assert_eq!(gpu_b - gpu_a, 2 * PAGE);
        assert_eq!(a.at(BASE + 3 * PAGE).unwrap().0, b.at(BASE + 3 * PAGE).unwrap().0, "the same memory");
        assert_eq!(a.bias(BASE + 0x1_0000), 0x1_0000);
        let c = mirror.census();
        assert_eq!((c.pages, c.shared, c.covered, c.windows, c.windows_made, c.heaps), (6, 2, 8, 2, 2, 1));
        assert_eq!(c.saved(), 2 * PAGE);
        assert_eq!(c.tiles_mapped, 6);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.maps.len(), 2);
        // The first window holds pages 1 to 4 of the region, the second 3 to 6: only 5 and 6 are new.
        let tiles: Vec<(u32, u32)> = calls.maps[1].1.iter().map(|r| (r.tile, r.count)).collect();
        assert_eq!(tiles, [(5, 2)]);
    }

    #[test]
    fn what_a_window_writes_in_a_page_is_seen_through_the_other() {
        let (mirror, _) = fake_mirror(9, 9);
        let (_, _, a) = mirror.view(BASE, 2 * PAGE).unwrap();
        let (_, _, b) = mirror.view(BASE + PAGE, 2 * PAGE).unwrap();
        // SAFETY: the fake heap's memory, a page.
        unsafe {
            let (at, room) = a.at(BASE + PAGE + 10).unwrap();
            assert_eq!(room, PAGE as usize - 10);
            at.write(0xAB);
            assert_eq!(b.at(BASE + PAGE + 10).unwrap().0.read(), 0xAB);
        }
        assert!(a.at(BASE + 2 * PAGE).is_none(), "outside its pages");
        assert!(b.at(BASE).is_none());
    }

    #[test]
    fn a_page_goes_back_when_the_last_window_over_it_is_gone_and_old() {
        let (mirror, calls) = fake_mirror(9, 9);
        let (_, _, a) = mirror.view(BASE, 2 * PAGE).unwrap();
        let (_, _, b) = mirror.view(BASE + PAGE, 2 * PAGE).unwrap();
        drop(a);
        assert_eq!(mirror.census().windows, 1);
        // Not old: nothing is unmapped.
        mirror.sweep(0, &|_| false, &|_| false);
        assert!(calls.lock().unwrap().unmaps.is_empty());
        // Old: the first page (held by nobody) goes; the second is still b's.
        mirror.sweep(0, &|_| true, &|_| false);
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.unmaps, [(BASE, vec![Run { tile: 0, block: 0, index: 0, count: 1 }])]);
        }
        let c = mirror.census();
        assert_eq!((c.pages, c.tiles_unmapped, c.idle), (2, 1, 0));
        drop(b);
        mirror.sweep(0, &|_| true, &|_| false);
        assert_eq!(mirror.census().pages, 0);
    }

    #[test]
    fn a_heap_idle_for_long_goes_back_to_the_system() {
        let (mirror, calls) = fake_mirror(9, 9);
        // 20 pages: three heaps of 8.
        let (_, _, a) = mirror.view(BASE, 20 * PAGE).unwrap();
        assert_eq!(mirror.census().heaps, 3);
        drop(a);
        mirror.sweep(1, &|_| true, &|_| false);
        mirror.sweep(2, &|_| true, &|since| since < 2);
        assert_eq!(calls.lock().unwrap().given, [1, 2]);
        let c = mirror.census();
        assert_eq!((c.heaps, c.given_back, c.heap_bytes), (1, 2, 8 * PAGE));
    }

    #[test]
    fn a_window_the_card_cannot_make_room_for_is_refused_with_its_reason() {
        let (mirror, _) = fake_mirror(0, 9);
        assert_eq!(mirror.view(BASE, PAGE).err(), Some(Fallback::Heap));
        let (mirror, _) = fake_mirror(9, 0);
        assert_eq!(mirror.view(BASE, PAGE).err(), Some(Fallback::Regions));
        let (mirror, _) = fake_mirror(9, 1);
        let _first = mirror.view(BASE, PAGE).expect("the first region");
        assert_eq!(mirror.view(BASE + REGION, PAGE).err(), Some(Fallback::Regions), "the second region is refused");
        assert_eq!(mirror.view(BASE + REGION - PAGE, 2 * PAGE).err(), Some(Fallback::Crosses));
        assert_eq!(mirror.census().windows, 1, "none of them counted");
    }

    #[test]
    fn windows_in_two_regions_have_a_region_each() {
        let (mirror, calls) = fake_mirror(9, 9);
        let (_, gpu_a, _a) = mirror.view(BASE + 5 * PAGE, PAGE).unwrap();
        let (_, gpu_b, _b) = mirror.view(BASE + REGION + 5 * PAGE, PAGE).unwrap();
        assert_ne!(gpu_a, gpu_b);
        assert_eq!(mirror.census().regions, 2);
        let calls = calls.lock().unwrap();
        assert_eq!((calls.maps[0].0, calls.maps[1].0), (BASE, BASE + REGION));
        assert_eq!(calls.maps[1].1[0].tile, 5, "tiles count from the region's start");
    }

    #[test]
    fn a_window_that_declares_writes_keeps_every_other_off_those_pages() {
        let (mirror, _) = fake_mirror(9, 9);
        let (_, _, a) = mirror.view(BASE, 4 * PAGE).unwrap();
        let (_, _, b) = mirror.view(BASE + 2 * PAGE, 4 * PAGE).unwrap();
        a.writing(BASE + PAGE, BASE + 3 * PAGE);
        // b sees page 2 (shared) as written, not page 4.
        assert_eq!(b.others_writing(BASE + 2 * PAGE, BASE + 6 * PAGE), [(BASE + 2 * PAGE, BASE + 3 * PAGE)]);
        a.writing_done(BASE + PAGE, BASE + 3 * PAGE);
        assert!(b.others_writing(BASE + 2 * PAGE, BASE + 6 * PAGE).is_empty());
    }

    // Compaction through the mirror, over heaps of plain memory (`super::fake`).

    /// 40 windows of one page each fill five heaps of 8 pages (title page `k`
    /// in heap `k / 8`), every byte of page `k` being `k + 1`; the first three
    /// pages of each of the first four heaps and the first seven of the fifth
    /// are let go. Heap 4 has one page left, title page 39.
    fn five_heaps_with_holes() -> (Mirror, Arc<Mutex<fake::Calls>>, Vec<Option<View>>) {
        let (mirror, calls) = fake_mirror(60, 9);
        let mut views: Vec<Option<View>> = (0..40u64)
            .map(|k| {
                let (_, _, view) = mirror.view(BASE + k * PAGE, PAGE).unwrap();
                let (page, room) = view.at(BASE + k * PAGE).unwrap();
                assert_eq!(room, PAGE as usize);
                // SAFETY: the fake heap's memory, a page.
                unsafe { std::ptr::write_bytes(page, k as u8 + 1, PAGE as usize) };
                Some(view)
            })
            .collect();
        for k in (0..32).filter(|k| k % 8 < 3).chain(32..39) {
            views[k] = None;
        }
        (mirror, calls, views)
    }

    fn bytes_of(view: &View, address: u64) -> Vec<u8> {
        let (page, room) = view.at(address).unwrap();
        // SAFETY: the fake heap's memory.
        unsafe { std::slice::from_raw_parts(page, room) }.to_vec()
    }

    #[test]
    fn a_moved_page_keeps_its_bytes_its_views_follow_it_and_its_tile_is_mapped_anew() {
        let (mirror, calls, views) = five_heaps_with_holes();
        let last = views[39].as_ref().unwrap();
        let was = last.at(BASE + 39 * PAGE).unwrap().0;
        let again = mirror.view(BASE + 39 * PAGE, PAGE).unwrap().2;
        mirror.sweep_with(0, &|_| true, &|_| true, 100);
        let c = mirror.census();
        assert_eq!((c.pages, c.tiles_unmapped, c.tiles_moved), (21, 19, 1));
        // Its bytes are in the page it was moved to, which both views find; the old page is free.
        let now = last.at(BASE + 39 * PAGE).unwrap().0;
        assert_ne!(now, was);
        assert_eq!(now, again.at(BASE + 39 * PAGE).unwrap().0, "a view made before and one made after the move agree");
        assert!(bytes_of(last, BASE + 39 * PAGE).iter().all(|&b| b == 40));
        // The pages that did not move did not change.
        for k in (0..32u64).filter(|k| k % 8 >= 3) {
            let view = views[k as usize].as_ref().unwrap();
            assert!(bytes_of(view, BASE + k * PAGE).iter().all(|&b| b == k as u8 + 1), "page {k}");
        }
        {
            let calls = calls.lock().unwrap();
            // The tile of title page 39 is mapped to the first free page of heap 0, in the region's buffer.
            let (base, runs) = calls.maps.last().unwrap();
            assert_eq!((*base, runs.as_slice()), (BASE, &[Run { tile: 39, block: 0, index: 0, count: 1 }][..]));
            // The emptied heap went back, none of the others.
            assert_eq!(calls.given, [4]);
        }
        assert_eq!((c.heaps, c.heap_bytes, c.unused, c.given_back), (4, 4 * 8 * PAGE, 32 - 21, 1));
        assert!((c.unused_percent() - 100.0 * 11.0 / 32.0).abs() < 1e-9);
        assert_eq!(c.move_calls, 1);
        mirror.inner.lock().unwrap().table.check();
    }

    #[test]
    fn a_sweep_that_may_not_move_pages_says_it_put_compaction_off() {
        let (mirror, calls, _views) = five_heaps_with_holes();
        mirror.sweep_with(0, &|_| true, &|_| true, 0);
        assert!(mirror.wants_compaction());
        let c = mirror.census();
        assert_eq!((c.tiles_moved, c.put_off, c.given_back), (0, 1, 0));
        assert!(calls.lock().unwrap().given.is_empty(), "heap 4 still has its page");
        // At rest the next one does it.
        mirror.sweep_with(0, &|_| true, &|_| true, 100);
        assert_eq!(mirror.census().tiles_moved, 1);
        mirror.sweep_with(0, &|_| true, &|_| true, 0);
        assert_eq!(mirror.census().put_off, 1, "nothing was left to move");
    }

    #[test]
    fn a_sweep_that_runs_out_of_pages_with_more_to_move_says_so() {
        let (mirror, _) = fake_mirror(100, 9);
        let mut views: Vec<Option<View>> = (0..200u64).map(|k| Some(mirror.view(BASE + k * PAGE, PAGE).unwrap().2)).collect();
        for k in (0..200).filter(|k| k % 8 < 4) {
            views[k] = None;
        }
        // 44 pages are to move in all: 5 are not enough, and 100 are.
        mirror.sweep_with(0, &|_| true, &|_| false, 5);
        let c = mirror.census();
        assert_eq!((c.tiles_moved, c.capped, c.put_off), (5, 1, 0));
        mirror.sweep_with(0, &|_| true, &|_| false, 100);
        let c = mirror.census();
        assert_eq!((c.tiles_moved, c.capped, c.put_off), (44, 1, 0));
    }

    #[test]
    fn the_line_says_the_heaps_the_pages_and_what_compaction_did() {
        let before = Census { tiles_moved: 1000, move_micros: 20_000, move_calls: 100, given_back: 4, ..Default::default() };
        let now = Census {
            heaps: 100,
            heap_bytes: 100 * 256 * PAGE,
            pages: 23_936,
            idle: 1_600,
            unused: 1_664,
            tiles_moved: 1_500,
            move_micros: 26_000,
            move_calls: 130,
            put_off: 2,
            capped: 3,
            given_back: 9,
            ..Default::default()
        };
        let line = line_text(&now, &before, 60.0, 5.0);
        // 100 heaps of 16 MiB hold 23,936 pages (1,496 MB), and 1,664 pages (104 MB) are unused: 6.5 %.
        assert!(line.contains("100 heaps hold 1600 MB, of which 1496 MB are mapped and 104 MB unused (6.5 %)"), "{line}");
        assert!(line.contains("1600 held by none, 100 MB"), "{line}");
        // 500 tiles in 5 s: 100 a second, in 6 ms: 1.2 ms a second, 30 calls: 6 a second.
        assert!(line.contains("compaction, per second: 100.0 tiles moved in 1.20 ms and 6.00 calls"), "{line}");
        assert!(line.contains("1500 moved, 2 sweeps put off (the host not at rest), 3 sweeps out of pages or time"), "{line}");
        assert!(line.contains("heaps given back: 5 in these seconds, 9 since the start"), "{line}");
    }

    #[test]
    fn compaction_takes_its_batches_with_the_lock_let_go_between_and_stops_when_its_time_is_up() {
        // 200 pages in 25 heaps, four of every heap's eight left: 100 free pages in heaps that are half empty.
        let (mirror, _) = fake_mirror(100, 9);
        let mut views: Vec<Option<View>> = (0..200u64).map(|k| Some(mirror.view(BASE + k * PAGE, PAGE).unwrap().2)).collect();
        for k in (0..200).filter(|k| k % 8 < 4) {
            views[k] = None;
        }
        mirror.sweep_with(0, &|_| true, &|_| false, 0);
        mirror.inner.lock().unwrap().table.check();
        // No time: one batch.
        assert_eq!(mirror.compact(1000, 0), MOVE_BATCH);
        // Bounded by what it is asked, and by the batch.
        assert_eq!(mirror.compact(5, u64::MAX), 5);
        // Then as far as it needs to go.
        let rest = mirror.compact(10_000, u64::MAX);
        assert!(rest > 0);
        assert!(!mirror.wants_compaction());
        assert_eq!(mirror.census().tiles_moved as usize, MOVE_BATCH + 5 + rest);
        let c = mirror.census();
        eprintln!("compaction over plain memory: {} pages in {} us ({:.1} us a page, copies and the table's calls)", c.tiles_moved, c.move_micros, c.move_micros as f64 / c.tiles_moved as f64);
        mirror.inner.lock().unwrap().table.check();
        // Every page is where its view finds it: the bytes written through the views are the same after a read.
        assert_eq!(mirror.census().pages, 100);
        assert!(views.iter().flatten().all(|v| v.at(v.first).is_some()));
    }

    // The heaps against the pages mapped, over a run like the measured one.

    /// A small generator of numbers: the runs are the same every time.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn unit(&mut self) -> f64 {
            self.next() as f64 / (1u64 << 31) as f64
        }
    }

    /// A window of the run: its pages, and the seconds it is made and let go.
    struct Life {
        span: Span,
        born: u64,
        dies: u64,
    }

    /// The seconds of the run.
    const SECONDS: u64 = 100;

    /// 17,000 windows (the measured run made 17,059) over 60,000 pages of title
    /// memory (3.7 GiB): 60 % of 4 pages, 20 % of 8, 12 % of 16, 6 % of 32 and
    /// 2 % of 64, so that the pages of those alive overlap as in the run (a
    /// third of what is mapped is shared by more than one window).
    ///
    /// The scene loads first: 10,000 of the windows are made in the first 15
    /// seconds, and 90 % of those are let go between the 25th second and the
    /// 60th as the title frees what it loaded (the rest are like the others).
    /// The other 7,000 come steadily: 56 % live to the end, 10 % live 10 to 60
    /// seconds and the others a few (2 on average). About 4,200 are alive at
    /// the end (4,497 were), and the pages the others leave go idle, are given
    /// back 30 seconds later, and are taken again.
    ///
    /// Calibrated on the mirror as it was: its 16 MiB heaps hold 33 % too many
    /// pages at the end (156 heaps for 26,500 pages mapped, 3,600 held by none;
    /// the run measured 170 heaps for 27,740 pages, 2,908 held by none, 36 %).
    fn run(seed: u64) -> Vec<Life> {
        const LOADING: u64 = 10_000;
        let mut dice = Lcg(seed);
        (0..170 * SECONDS)
            .map(|i| {
                let size = match dice.unit() {
                    u if u < 0.50 => 4,
                    u if u < 0.75 => 8,
                    u if u < 0.90 => 12,
                    _ => 16,
                };
                // A window starts on a cell of 4 pages (256 KiB), and some cells are asked for far more than others.
                let cell = (dice.unit().powf(1.3) * 12_000.0) as u64;
                let span = span_in(REGION, BASE + cell * 4 * PAGE, size * PAGE).unwrap();
                let born = if i < LOADING { i * 15 / LOADING } else { 15 + (i - LOADING) * 85 / (170 * SECONDS - LOADING) };
                let dies = match dice.unit() {
                    u if i < LOADING && u < 0.90 => 25 + dice.below(36),
                    u if u < 0.56 => u64::MAX,
                    u if u < 0.66 => born + 10 + dice.below(51),
                    _ => born + 1 + (-2.0 * (1.0 - dice.unit()).ln()) as u64,
                };
                Life { span, born, dies }
            })
            .collect()
    }

    /// A pool of heap pages for the run: what the mirror did before (lowest
    /// free page first, a heap back after 60 seconds all free) and what it
    /// does now.
    trait Pool {
        fn made(&mut self, span: &Span);
        fn let_go(&mut self, span: &Span, now: u64);
        /// The seconds' housekeeping; pages moved.
        fn tick(&mut self, now: u64) -> u64;
        /// The pages of the heaps alive, and the pages mapped, of them held by none.
        fn measure(&self) -> (u64, u64, u64);
    }

    /// What the mirror did before this change, as it was.
    struct Before {
        bp: u32,
        /// By title page: windows holding it, its heap page, when it was let go.
        pages: HashMap<u64, (u32, (u32, u32), u64)>,
        free: BTreeSet<(u32, u32)>,
        blocks: u32,
        gone: HashSet<u32>,
        empty_since: HashMap<u32, u64>,
    }

    impl Before {
        fn new(bp: u32) -> Before {
            Before { bp, pages: HashMap::new(), free: BTreeSet::new(), blocks: 0, gone: HashSet::new(), empty_since: HashMap::new() }
        }
    }

    impl Pool for Before {
        fn made(&mut self, span: &Span) {
            let need = (0..span.pages).filter(|&k| !self.pages.contains_key(&span.page(k))).count();
            while self.free.len() < need {
                let block = self.blocks;
                self.blocks += 1;
                self.free.extend((0..self.bp).map(|i| (block, i)));
            }
            for k in 0..span.pages {
                match self.pages.get_mut(&span.page(k)) {
                    Some(page) => page.0 += 1,
                    None => {
                        let slot = self.free.pop_first().unwrap();
                        self.pages.insert(span.page(k), (1, slot, 0));
                    }
                }
            }
        }

        fn let_go(&mut self, span: &Span, now: u64) {
            for k in 0..span.pages {
                let page = self.pages.get_mut(&span.page(k)).unwrap();
                page.0 -= 1;
                if page.0 == 0 {
                    page.2 = now;
                }
            }
        }

        fn tick(&mut self, now: u64) -> u64 {
            let old: Vec<u64> = self.pages.iter().filter(|(_, p)| p.0 == 0 && p.2 + KEEP_MS / 1000 <= now).map(|(&at, _)| at).collect();
            for at in old {
                let (_, slot, _) = self.pages.remove(&at).unwrap();
                self.free.insert(slot);
            }
            let mut free_in: HashMap<u32, u32> = HashMap::new();
            for &(block, _) in &self.free {
                *free_in.entry(block).or_default() += 1;
            }
            let empty: Vec<u32> = free_in.iter().filter(|&(_, &n)| n == self.bp).map(|(&b, _)| b).collect();
            self.empty_since.retain(|b, _| empty.contains(b));
            let lowest = (0..self.blocks).find(|b| !self.gone.contains(b));
            for block in empty {
                let since = *self.empty_since.entry(block).or_insert(now);
                if Some(block) != lowest && since + 60 <= now {
                    self.free.retain(|&(b, _)| b != block);
                    self.empty_since.remove(&block);
                    self.gone.insert(block);
                }
            }
            0
        }

        fn measure(&self) -> (u64, u64, u64) {
            let alive = u64::from(self.blocks) - self.gone.len() as u64;
            (alive * u64::from(self.bp), self.pages.len() as u64, self.pages.values().filter(|p| p.0 == 0).count() as u64)
        }
    }

    /// The table of the mirror, housekept as `sweep_with` does: pages gone for
    /// long are freed, `moves` pages are moved, heaps free for long go back.
    struct Now {
        table: Table,
        made: u32,
        moves: usize,
    }

    impl Now {
        fn new(bp: u32, moves: usize) -> Now {
            Now { table: Table::new(bp), made: 0, moves }
        }
    }

    impl Pool for Now {
        fn made(&mut self, span: &Span) {
            self.table.hold(span, &mut grower(&mut self.made, u32::MAX)).unwrap();
        }

        fn let_go(&mut self, span: &Span, now: u64) {
            self.table.release(span.first, span.pages, now);
        }

        fn tick(&mut self, now: u64) -> u64 {
            self.table.sweep(&|released| released + KEEP_MS / 1000 <= now);
            let moves = self.table.compact(self.moves);
            applied(&self.table, &moves);
            self.table.trim(now, &|since| since + TRIM_MS / 1000 <= now);
            moves.len() as u64
        }

        fn measure(&self) -> (u64, u64, u64) {
            (self.table.live_blocks() * u64::from(self.table.block_pages), self.table.mapped(), self.table.idle.len() as u64)
        }
    }

    /// What a pool holds second by second: the share of its heaps' pages that
    /// holds no title page, at the end of each second, and the pages moved.
    struct Series {
        unused: Vec<f64>,
        moved: u64,
        end: (u64, u64, u64),
        peak_moved: u64,
        /// The most pages mapped at the end of a second.
        peak_mapped: u64,
    }

    fn simulate(pool: &mut dyn Pool, life: &[Life]) -> Series {
        let mut by_death: Vec<Vec<usize>> = vec![Vec::new(); SECONDS as usize + 1];
        let mut series = Series { unused: Vec::new(), moved: 0, end: (0, 0, 0), peak_moved: 0, peak_mapped: 0 };
        let mut next = 0;
        for now in 0..SECONDS {
            for &i in &by_death[now as usize] {
                pool.let_go(&life[i].span, now);
            }
            while next < life.len() && life[next].born == now {
                pool.made(&life[next].span);
                if life[next].dies <= SECONDS {
                    by_death[life[next].dies as usize].push(next);
                }
                next += 1;
            }
            let moved = pool.tick(now);
            series.moved += moved;
            series.peak_moved = series.peak_moved.max(moved);
            let (heap, mapped, _) = pool.measure();
            series.peak_mapped = series.peak_mapped.max(mapped);
            series.unused.push(if heap == 0 { 0.0 } else { (heap - mapped) as f64 * 100.0 / heap as f64 });
        }
        series.end = pool.measure();
        series
    }

    #[test]
    fn the_run_is_like_the_measured_one() {
        let life = run(7);
        assert_eq!(life.len(), 17_000);
        let alive = life.iter().filter(|w| w.dies > SECONDS - 1).count();
        assert!((4000..5200).contains(&alive), "{alive} alive at the end (4,497 were)");
        // What the old policy held on this run: the measured waste (36 % of the heaps free, 170 heaps of 256 pages).
        let mut before = Before::new(256);
        let series = simulate(&mut before, &life);
        let (heap, mapped, idle) = series.end;
        let unused = series.unused[SECONDS as usize - 1];
        eprintln!(
            "before: {} heaps, {mapped} pages mapped ({idle} held by none; {} at the most), {unused:.1} % of the heaps unused, {alive} windows alive",
            heap / 256,
            series.peak_mapped
        );
        assert!((25.0..50.0).contains(&unused), "the old policy wastes {unused:.1} % here, as it did in the measured run (36 %)");
        assert!((20_000..36_000).contains(&mapped), "{mapped} pages mapped (27,740 were)");
    }

    #[test]
    fn heaps_hold_close_to_what_is_mapped_after_17000_windows_with_4500_alive() {
        let life = run(7);
        for (bp, name) in [(256, "16 MiB heaps"), (64, "4 MiB heaps")] {
            // The same pages, with the fullest heap first and the heaps back sooner, and then with compaction too.
            let mut placed = Now::new(bp, 0);
            let without = simulate(&mut placed, &life);
            let mut compacting = Now::new(bp, MOVE_PER_SWEEP);
            let with = simulate(&mut compacting, &life);
            let (heap, mapped, idle) = with.end;
            let sampled = |s: &Series| -> String { (45..SECONDS as usize).step_by(5).map(|t| format!("{:.1}", s.unused[t])).collect::<Vec<_>>().join(" ") };
            let mut before = Before::new(bp);
            let old = simulate(&mut before, &life);
            eprintln!(
                "{name}: % of the heaps unused at 45, 50, ... 95 s: before this change [{}], placement alone [{}], with compaction [{}]; \
                 with compaction {heap} pages of heaps for {mapped} mapped ({idle} held by none) at the end; {} pages moved in all, at most {} \
                 in a second",
                sampled(&old),
                sampled(&without),
                sampled(&with),
                with.moved,
                with.peak_moved,
            );
            for budget in [128, 256, 1024] {
                let mut other = Now::new(bp, budget);
                let s = simulate(&mut other, &life);
                eprintln!("with a budget of {budget} pages a second: [{}], {} pages moved, {} at the most", sampled(&s), s.moved, s.peak_moved);
            }
            compacting.table.check();
            // The heaps are within 5 % of the pages mapped at the end, and within 8 % through the last twenty
            // seconds, where the title's wave of frees comes in (the pages of the windows let go are held 30
            // seconds, and the heaps they leave come back as they are moved out).
            let tail = &with.unused[SECONDS as usize - 20..];
            let (mean, worst) = (tail.iter().sum::<f64>() / tail.len() as f64, tail.iter().copied().fold(0.0, f64::max));
            eprintln!("{name}: last 20 seconds with compaction: mean {mean:.1} %, worst {worst:.1} % unused");
            assert!(mean < 5.0 && worst < 8.0, "{name}: {mean:.1} % unused on average, {worst:.1} % at the worst, in the last 20 seconds");
            assert!(with.unused[SECONDS as usize - 1] < 5.0);
            assert!(old.unused[SECONDS as usize - 1] > 20.0, "{name}: the old policy left {:.1} %", old.unused[SECONDS as usize - 1]);
            assert!(with.peak_moved <= MOVE_PER_SWEEP as u64);
            assert!(heap >= mapped, "the heaps hold every page that is mapped");
        }
    }

    #[test]
    fn heaps_back_to_the_system_and_pages_moved_are_not_more_than_the_run_needs() {
        let life = run(7);
        let mut pool = Now::new(256, MOVE_PER_SWEEP);
        let series = simulate(&mut pool, &life);
        // 17,000 windows made about 58,000 pages mapped in the measured run; what compaction moves is a part of
        // that, each at a copy of 64 KiB (a few ms a second at the most).
        assert!(series.moved < 30_000, "{} pages moved", series.moved);
        assert!(series.peak_moved <= MOVE_PER_SWEEP as u64);
        // The heaps ended near the pages: 170 heaps were 36 % too many.
        let (heap, mapped, _) = series.end;
        assert!((heap as f64) < mapped as f64 * 1.05, "{heap} pages of heaps for {mapped} mapped");
    }

    // The part with a device, on the software adapter.

    /// The rule behind [`srv_limit`], as the card has it (the layer's message when it does not: "FirstElement
    /// ... NumElements (value = N) must be between 1 and N", with N the very value given, and the device removed):
    /// on a reserved buffer of 4 GiB, a shader view that ends in the buffer's last eight elements is refused,
    /// whatever its start, format and length, though it is inside the buffer; an unordered access view is taken
    /// up to the end. Each case is made on a device of its own (a refused view removes it).
    ///
    /// `VICTORY_MIRROR_TEST_CARD=1 cargo test -p scarturtlett-gpu a_shader_view_that_ends -- --ignored --nocapture`:
    /// the software adapter has no room for a reserved buffer of 4 GiB, so there it does nothing. No commit: a
    /// reserved buffer holds no memory.
    #[test]
    #[ignore = "creates devices on the card: VICTORY_MIRROR_TEST_CARD=1, run by name with --ignored --nocapture"]
    fn on_the_card_a_shader_view_that_ends_in_the_last_8_elements_of_a_4_gib_buffer_is_refused() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_UNKNOWN,
        };
        use windows::core::Interface;

        if !std::env::var_os("VICTORY_MIRROR_TEST_CARD").is_some_and(|v| v == "1") {
            eprintln!("VICTORY_MIRROR_TEST_CARD=1 runs this on the card (the software adapter makes no reserved buffer of 4 GiB): skipped");
            return;
        }
        // SAFETY: plain object creation on devices of our own.
        unsafe {
            let mut layer: Option<ID3D12Debug> = None;
            if D3D12GetDebugInterface(&mut layer).is_err() || layer.is_none() {
                eprintln!("no D3D12 debug layer (Windows optional feature \"Graphics Tools\"): not run on the card without it");
                return;
            }
            layer.iter().for_each(|l| l.EnableDebugLayer());
            // Whether the card took a view of `bytes` of a reserved buffer: (first element, count, stride, format, raw, unordered).
            let taken = |bytes: u64, first: u64, count: u32, stride: u32, format: DXGI_FORMAT, raw: bool, unordered: bool| -> Option<bool> {
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let messages = device.cast::<ID3D12InfoQueue>().ok()?;
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() })
                    .ok()?;
                let at = heap.GetCPUDescriptorHandleForHeapStart();
                let mut desc = buffer_desc(bytes);
                desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                let mut buffer: Option<ID3D12Resource> = None;
                if let Err(e) = device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) {
                    eprintln!("no reserved buffer of {bytes} bytes: {e}");
                    return None;
                }
                let buffer = buffer?;
                messages.ClearStoredMessages();
                if unordered {
                    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: first,
                                NumElements: count,
                                StructureByteStride: stride,
                                CounterOffsetInBytes: 0,
                                Flags: if raw { D3D12_BUFFER_UAV_FLAG_RAW } else { D3D12_BUFFER_UAV_FLAG_NONE },
                            },
                        },
                    };
                    device.CreateUnorderedAccessView(&buffer, None::<&ID3D12Resource>, Some(&uav), at);
                } else {
                    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: format,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: first,
                                NumElements: count,
                                StructureByteStride: stride,
                                Flags: if raw { D3D12_BUFFER_SRV_FLAG_RAW } else { D3D12_BUFFER_SRV_FLAG_NONE },
                            },
                        },
                    };
                    device.CreateShaderResourceView(&buffer, Some(&srv), at);
                }
                Some(messages.GetNumStoredMessages() == 0 && device.GetDeviceRemovedReason().is_ok())
            };
            let g = 1u64 << 30;
            let region = 4 * g;
            // Shader views of 16 KiB that end `k` elements before the buffer's end, of each kind of element: the
            // card takes them from the eighth element before the end on, and not after.
            let kinds = [
                ("typed 8 bit", DXGI_FORMAT_R8_UINT, 0u32, false, 1u64),
                ("typed 16 bit", DXGI_FORMAT_R16_UINT, 0, false, 2),
                ("typed 32 bit", DXGI_FORMAT_R32_UINT, 0, false, 4),
                ("typed 128 bit", DXGI_FORMAT_R32G32B32A32_FLOAT, 0, false, 16),
                ("raw", DXGI_FORMAT_R32_TYPELESS, 0, true, 4),
                ("structured 4", DXGI_FORMAT_UNKNOWN, 4, false, 4),
                ("structured 16", DXGI_FORMAT_UNKNOWN, 16, false, 16),
                ("structured 64", DXGI_FORMAT_UNKNOWN, 64, false, 64),
            ];
            let mut asked = 0;
            for (name, format, stride, raw, element) in kinds {
                for k in [0u64, 1, 7, 8, 9, 100] {
                    let back = k * element;
                    let (first, count) = ((region - 16384) / element, (16384 / element - k) as u32);
                    let Some(took) = taken(region, first, count, stride, format, raw, false) else { return };
                    assert_eq!(took, k >= 8, "{name}: a view that ends {k} elements ({back} bytes) before the end");
                    // What `srv_limit` allows, the card takes (it may refuse more, never less).
                    assert_eq!(took, region - back <= srv_limit(region, element), "{name}, {k} elements");
                    asked += 1;
                }
            }
            // The evidence of 2026-12-01: 775,700 dwords from dword 1,072,966,124 (to the end), and 775,692 (eight dwords short).
            assert_eq!(taken(region, 1_072_966_124, 775_700, 0, DXGI_FORMAT_R32_TYPELESS, true, false), Some(false));
            assert_eq!(taken(region, 1_072_966_124, 775_699, 0, DXGI_FORMAT_R32_TYPELESS, true, false), Some(false));
            assert_eq!(taken(region, 1_072_966_124, 775_692, 0, DXGI_FORMAT_R32_TYPELESS, true, false), Some(true));
            // Not a rule of unordered access views, nor of buffers of another size.
            assert_eq!(taken(region, (region - 2048) / 4, 512, 0, DXGI_FORMAT_R32_TYPELESS, true, true), Some(true));
            assert_eq!(taken(3 * g, (3 * g - 2048) / 4, 512, 0, DXGI_FORMAT_R32_TYPELESS, true, false), Some(true));
            eprintln!("on the card: {asked} kinds of shader views ending near the end of a 4 GiB buffer, as `srv_limit` says");
        }
    }

    /// Two windows over the same title pages are one memory to the card, and a
    /// page given back reads zeros, on the software adapter, with the debug
    /// layer on and every message read (none may be an error). Small: heaps of
    /// 16 pages, at most 2 MiB of the PC's memory in all.
    ///
    /// `cargo test -p scarturtlett-gpu window_mirror -- --ignored --nocapture`
    ///
    /// With `VICTORY_MIRROR_TEST_CARD=1` it runs on the default adapter (the
    /// card), with the layer's own reserved buffer of 4 GiB: the way to know,
    /// before a run of the title, whether the card makes one and maps tiles of
    /// a heap in the PC's memory. It does not run on the card without the
    /// debug layer.
    #[test]
    #[ignore = "creates a device: run it by name with --ignored --nocapture"]
    fn on_the_software_adapter_windows_share_pages_and_the_card_reads_them() {
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        // SAFETY: plain object creation on a device of our own.
        unsafe {
            let mut layer: Option<ID3D12Debug> = None;
            let layered = D3D12GetDebugInterface(&mut layer).is_ok() && layer.is_some();
            layer.iter().for_each(|l| l.EnableDebugLayer());
            eprintln!("window mirror test: debug layer {}", if layered { "on" } else { "NOT INSTALLED" });
            // The process's commit, to say what the test holds (it must stay under 256 MiB).
            let commit = || {
                use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
                use windows_sys::Win32::System::Threading::GetCurrentProcess;
                let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
                // (Inside the test's `unsafe`: our own process and a sized structure.)
                K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
                c.PagefileUsage
            };
            let commit_before = commit();
            // The software adapter, which nothing it does can reach the card's
            // driver or the screen, unless `VICTORY_MIRROR_TEST_CARD=1` asks for
            // the default adapter (and then only with the debug layer, and with
            // the reserved buffer of 4 GiB the layer makes, to see whether the
            // card makes one).
            let card = std::env::var_os("VICTORY_MIRROR_TEST_CARD").is_some_and(|v| v == "1");
            if card && !layered {
                eprintln!("no D3D12 debug layer (Windows optional feature \"Graphics Tools\"): not run on the card without it");
                return;
            }
            let mut device: Option<ID3D12Device> = None;
            if card {
                if D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                    eprintln!("no device; skipped");
                    return;
                }
            } else {
                let Ok(adapter) = crate::host::warp_adapter() else {
                    eprintln!("no software adapter; skipped");
                    return;
                };
                if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                    eprintln!("no device; skipped");
                    return;
                }
            }
            eprintln!("window mirror test: {}", if card { "ON THE CARD" } else { "on the software adapter" });
            let device = device.unwrap();
            let messages = device.cast::<ID3D12InfoQueue>().ok();
            let tier = tier(&device);
            eprintln!("tiled resources tier {tier}");
            if tier < 2 {
                eprintln!("below tier 2: the mirror is not used there; skipped");
                return;
            }
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event: HANDLE = CreateEventW(None, false, false, None).unwrap();
            let mut submitted = 0u64;

            let said = || -> Vec<String> {
                let Some(queue) = messages.as_ref() else {
                    return Vec::new();
                };
                let mut errors = Vec::new();
                for i in 0..queue.GetNumStoredMessages() {
                    let mut size = 0;
                    if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                        continue;
                    }
                    let mut buffer = vec![0u64; size.div_ceil(8)];
                    let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                        let m = &*message;
                        let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                        let text = String::from_utf8_lossy(text).trim_end_matches('\0').to_owned();
                        eprintln!("D3D12 says (severity {}, id {}): {text}", m.Severity.0, m.ID.0);
                        if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                            errors.push(text);
                        }
                    }
                }
                queue.ClearStoredMessages();
                errors
            };
            let mut read_back = |buffer: &ID3D12Resource, at: u64, bytes: u64| -> Vec<u8> {
                let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
                let mut out: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(bytes), D3D12_RESOURCE_STATE_COPY_DEST, None, &mut out)
                    .unwrap();
                let out = out.unwrap();
                list.CopyBufferRegion(&out, 0, buffer, at, bytes);
                list.Close().unwrap();
                let run: ID3D12CommandList = list.cast().unwrap();
                queue.ExecuteCommandLists(&[Some(run)]);
                submitted += 1;
                queue.Signal(&fence, submitted).unwrap();
                fence.SetEventOnCompletion(submitted, event).unwrap();
                // (On the card no wait is longer than Windows' own two seconds.)
                assert_eq!(WaitForSingleObject(event, if card { 1500 } else { 20_000 }), WAIT_OBJECT_0, "the copy did not finish");
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                let mut data = std::ptr::null_mut();
                out.Map(0, None, Some(&mut data)).unwrap();
                std::slice::from_raw_parts(data.cast::<u8>(), bytes as usize).to_vec()
            };

            // (Regions of 64 MiB on the software adapter, which has no room for a reserved buffer of 4 GiB.)
            let region = if card { REGION } else { 64 << 20 };
            let mirror = Mirror::with_region(Box::new(D3d::new(device.clone(), queue.clone(), false, 16, region)), 16, region);
            // Window A: pages 1..5 of the region; window B: pages 3..7 (two shared).
            let (start_a, start_b) = (BASE + PAGE + 0x100, BASE + 3 * PAGE + 0x80);
            let (buffer_a, gpu_a, a) = mirror.view(start_a, 4 * PAGE).unwrap();
            let (buffer_b, gpu_b, b) = mirror.view(start_b, 4 * PAGE).unwrap();
            let (buffer_a, buffer_b) = (buffer_a.unwrap(), buffer_b.unwrap());
            assert_eq!(buffer_a.as_raw(), buffer_b.as_raw(), "one buffer for the region");
            assert_eq!(gpu_b - gpu_a, start_b - start_a);
            let census = mirror.census();
            assert_eq!((census.pages, census.shared, census.covered), (7, 3, 10), "{census:?}");
            // The CPU writes each title page's number in all of its bytes, through the window that has it first.
            let fill = |view: &View, from: u64, to: u64| {
                let mut at = from;
                while at < to {
                    let (p, room) = view.at(at).unwrap();
                    let n = room.min((to - at) as usize);
                    std::ptr::write_bytes(p, (((at - BASE) / PAGE) as u8) + 1, n);
                    at += n as u64;
                }
            };
            fill(&a, start_a, start_a + 4 * PAGE);
            fill(&b, start_b + 2 * PAGE - 0x80, start_b + 4 * PAGE);
            assert_eq!(said(), Vec::<String>::new());
            // The card reads, through window B's address of the shared title page 4: the byte window A wrote.
            let tile_bytes = read_back(&buffer_b, (start_b - BASE) & !(PAGE - 1), 3 * PAGE);
            let expect: Vec<u8> = (3..6).flat_map(|p| std::iter::repeat_n(p as u8 + 1, PAGE as usize)).collect();
            assert!(tile_bytes == expect, "the card did not read what the CPU wrote through the mirror");
            assert_eq!(said(), Vec::<String>::new());
            // The region's last tile is no window's: the card cannot size a shader view of a 4 GiB buffer that ends
            // in its last eight elements (`srv_limit`; the real regions are 4 GiB, these are not), so a window there is a
            // copy of its own. The window nearest to it that is a view has a shader view over its last bytes that the
            // layer takes, and the view is inside the window's bytes of the region's buffer (`within`).
            assert_eq!(mirror.view(BASE + region - PAGE, PAGE).err(), Some(Fallback::Edge));
            let near = BASE + region - PAGE - 0x400;
            let (buffer_e, _, e) = mirror.view(near, 0x400).unwrap();
            let buffer_e = buffer_e.unwrap();
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, ..Default::default() })
                .unwrap();
            let (lo, hi) = (near - BASE, near - BASE + 0x400);
            let (from, to) = (hi - 0x100, hi);
            assert_eq!(within(lo, hi, from, to), Ok(()));
            assert_eq!(within(lo, hi, from, to + 4), Err(Refusal::Past));
            assert!(to <= srv_limit(region, 4));
            let raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV { FirstElement: from / 4, NumElements: ((to - from) / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
                },
            };
            device.CreateShaderResourceView(&buffer_e, Some(&raw), heap.GetCPUDescriptorHandleForHeapStart());
            assert_eq!(said(), Vec::<String>::new());
            drop(e);
            // Both windows go; the pages are given back and the card reads zeros there.
            drop((a, b));
            mirror.sweep(0, &|_| true, &|_| false);
            let c = mirror.census();
            // (The seven pages of A and B, and the one of the window by the region's edge.)
            assert_eq!((c.pages, c.tiles_unmapped), (0, 8));
            let zeros = read_back(&buffer_a, PAGE, 2 * PAGE);
            assert!(zeros.iter().all(|&b| b == 0), "a tile with no memory must read zeros");
            assert_eq!(said(), Vec::<String>::new());
            // A new window over other pages takes the pages that were given back, and the card reads what is put in them.
            let (_, _, c) = mirror.view(BASE + 40 * PAGE, 2 * PAGE).unwrap();
            let (p, _) = c.at(BASE + 40 * PAGE).unwrap();
            std::ptr::write_bytes(p, 0x5a, PAGE as usize);
            let (p, _) = c.at(BASE + 41 * PAGE).unwrap();
            std::ptr::write_bytes(p, 0xa5, PAGE as usize);
            let reused = read_back(&buffer_a, 40 * PAGE, 2 * PAGE);
            assert!(reused[..PAGE as usize].iter().all(|&b| b == 0x5a) && reused[PAGE as usize..].iter().all(|&b| b == 0xa5));
            // The old address of a page given back still reads zeros.
            let still = read_back(&buffer_a, PAGE, PAGE);
            assert!(still.iter().all(|&b| b == 0));
            // Compaction: 48 windows of one page fill three heaps of 16 pages (title page 200 + k is in heap k / 16);
            // all but five pages of the first two and all but the last of the third are let go; the card then reads
            // the pages that are left at the same addresses, the last one having been moved into the first heap, and
            // what was let go reads zeros.
            drop(c);
            mirror.sweep_with(0, &|_| true, &|_| true, 0);
            let mut windows: Vec<Option<View>> = (0..48u64)
                .map(|k| {
                    let at = BASE + (200 + k) * PAGE;
                    let (_, _, view) = mirror.view(at, PAGE).unwrap();
                    std::ptr::write_bytes(view.at(at).unwrap().0, 0x10 + k as u8, PAGE as usize);
                    Some(view)
                })
                .collect();
            for k in (5..16).chain(21..32).chain(32..47) {
                windows[k as usize] = None;
            }
            let heap_of = |k: u64| mirror.inner.lock().unwrap().table.pages[&(BASE + (200 + k) * PAGE)].block;
            assert_eq!((heap_of(0), heap_of(16), heap_of(47)), (0, 1, 2), "pages 0, 16 and 47 are in the first, the second and the third heap");
            // (The emptied heap is given back after the card has done with the mappings: a heap is dropped at once
            // here, and what the layer does is `host::retire` it.)
            mirror.sweep_with(0, &|_| true, &|_| false, 100);
            let c = mirror.census();
            assert_eq!((c.tiles_moved, c.given_back, c.pages, c.heaps), (1, 0, 11, 3), "{c:?}");
            assert_eq!(heap_of(47), 0, "the last page of the third heap is in the first now");
            for k in (0..5).chain(16..21).chain(std::iter::once(47)) {
                let page = read_back(&buffer_a, (200 + k) * PAGE, PAGE);
                assert!(page.iter().all(|&b| b == 0x10 + k as u8), "page {k} is not what the CPU wrote, after the move");
                // The CPU finds it in the page it was moved to, too.
                let view = windows[k as usize].as_ref().unwrap();
                assert!(view.at(BASE + (200 + k) * PAGE).unwrap().1 == PAGE as usize);
                // SAFETY: a page of a heap alive.
                let held = std::slice::from_raw_parts(view.at(BASE + (200 + k) * PAGE).unwrap().0, PAGE as usize);
                assert!(held.iter().all(|&b| b == 0x10 + k as u8));
            }
            let gone = read_back(&buffer_a, 205 * PAGE, PAGE);
            assert!(gone.iter().all(|&b| b == 0), "a page let go reads zeros");
            // The card is idle now (the reads waited for it): the empty heap goes back.
            mirror.sweep_with(0, &|_| true, &|_| true, 0);
            let c = mirror.census();
            assert_eq!((c.given_back, c.heaps, c.pages), (1, 2, 11), "{c:?}");
            let errors = said();
            assert!(errors.is_empty(), "the debug layer reported errors: {errors:?}");
            let grown = commit() as i64 - commit_before as i64;
            eprintln!("window mirror test: passed, {} messages of error, commit grew {} KiB", errors.len(), grown >> 10);
            assert!(grown < 256 << 20, "the test holds at most 256 MiB of commit");
        }
    }
}
