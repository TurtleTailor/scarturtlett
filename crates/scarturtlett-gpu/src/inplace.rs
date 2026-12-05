//! Title memory as the card's own memory: a host heap opened on memory
//! the title already has, and a buffer placed in it, so that shaders read
//! and write the title's bytes themselves and no host copy stands between
//! (the console's one memory). This file holds the two openings Direct3D
//! has, a probe that says what this PC's driver makes of them
//! (`VICTORY_INPLACE_PROBE`), and a census of which title memory could be
//! opened.
//!
//! What the Direct3D runtime and the kernel answer, measured on this PC
//! with the software adapter (the rules are theirs, not the adapter's;
//! what the card's driver adds is what the probe is for):
//!
//! - `OpenExistingHeapFromAddress` takes the base address of a whole
//!   `VirtualAlloc` allocation and nothing inside it; every page must be
//!   committed and have one protection. Opening locks every page into the
//!   PC's memory at once (256 MiB never touched: 70 ms and 256 MB of
//!   working set).
//! - `OpenExistingHeapFromAddress1` (`ID3D12Device13`) takes any committed
//!   part of an allocation, with the same rule for its pages; parts may
//!   overlap, and the whole may be opened beside them. It also takes a
//!   committed view of a section.
//! - `OpenExistingHeapFromFileMapping` takes a section made with
//!   `SEC_COMMIT` and refuses one made with `SEC_RESERVE` (how `xmem`
//!   makes the title's page pool; on the card with `E_INVALIDARG`, "must
//!   be a committed memory region", even when every page is committed).
//!   The heap is the section, not a view of it. THIS TREE NEVER MAKES THE
//!   CALL: on the card (RTX 3050 Laptop, driver 610.88) it locks the whole
//!   section into the PC's memory and the section's commit charge is never
//!   returned, not by releasing the heap, not by the process ending (see
//!   [`From`] for the numbers).
//! - On the card, a view of ours of a section opened with
//!   `OpenExistingHeapFromAddress1` (`examples/section_probe.rs`, `view`):
//!   works for a reserved section whose pages are committed; locks every page
//!   of the range into the PC's memory, also those nothing wrote (256 MB: 73
//!   ms, working set +256 MB, the card's shared account +256 MB; 128 MB: 36
//!   ms; 512 MB: 140 ms); the buffer's bytes are the title's through its own
//!   view; the title's view may be unmapped with the heap standing; and the
//!   commit charge returns when the heap, our view and the handle are gone.
//! - The heap is a custom heap in the PC's memory (write-back pages, pool
//!   L0), shared and cross-adapter shared, 64 KiB aligned. A buffer in it
//!   must have `ALLOW_CROSS_ADAPTER`; unordered access beside it is taken.
//!   A texture must be row-major with one level. Tile mappings into such
//!   a heap are refused and REMOVE THE DEVICE: never call them.
//! - While a heap opened from an address stands, the title cannot
//!   decommit, release or protect the pages in it (`VirtualFree` and
//!   `VirtualProtect` fail with error 87), nor unmap a view in it. Pages
//!   outside the opened part are free to change.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s};
use windows_sys::Win32::System::Memory as mem;

/// The unit heaps and placed buffers are cut on, and the console's page.
const K64: usize = 64 << 10;
/// The host's write watching (not in windows-sys' memory module).
const MEM_WRITE_WATCH: u32 = 0x20_0000;

/// `VICTORY_INPLACE_PROBE`: 0 (unset) nothing; 1 the probe on memory of
/// its own at the first sweep, and the census 30 and 150 seconds later;
/// 2 also opens one part of the title's own memory for a moment at the
/// first census.
pub(crate) fn probe_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_INPLACE_PROBE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// `VICTORY_INPLACE`: 0 (unset) off. 1: a window of title memory outside
/// buffers that lies in private memory committed whole is not copied: a
/// part of the title's allocation is opened as a host heap and the window
/// is a buffer placed over it ([`place_for`]). 2: title buffers too,
/// except the big ones in the card's memory.
///
/// What stage 1 covers is private memory (`XMemVirtualAlloc`'s). View
/// memory (the page pool) is turned down here: its section is made
/// reserved, which the host refuses, and what a view shows changes when
/// the title maps pages.
///
/// What it assumes, for 2: nothing reads title memory that a submission
/// not yet run writes through such a buffer. With every submission waited
/// for (the default) that holds; with `VICTORY_LATE_WAIT` it does not,
/// since the flights' rules know shader writes only by the ranges copies
/// declare. Do not combine 2 with late wait.
///
/// shortcut: while a window is in place the title cannot decommit, free
/// or protect its pages (the call fails with error 87; the probe shows
/// it). The title's heaps are allocated once and kept, and nothing of the
/// kind was seen; [`title_memory_freeing`] is there for the runtime to
/// call before such a call once it takes them over.
pub(crate) fn level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_INPLACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// `VICTORY_INPLACE_VIEW`: 0 (unset) off, nothing changes. 1: a window of
/// title memory outside buffers that lies in the page pool's view memory, all
/// of it one run of one section (its pages in the section in the order of its
/// addresses, none missing, all committed), is not copied: a view of ours of
/// those pages is opened as a host heap of its own (`OpenExistingHeapFromAddress1`)
/// and the window is a buffer placed in it ([`place_view_in`]). 2: title
/// buffers too, except the big ones in the card's memory, as `VICTORY_INPLACE=2`.
///
/// Why not the section itself (`OpenExistingHeapFromFileMapping`, which needs the
/// section made `SEC_COMMIT`): on the card it works (`examples/section_probe.rs`:
/// bytes agree both ways through any remapping) but every section opened that
/// way kept its whole commit charge after the heap, the views and the handle were
/// gone and after the process ended (16 GB of commit gone from a machine until
/// the driver is reset), and it locks the whole section, not the part in use.
/// A view of ours opened by address returned everything in the same probe.
///
/// What it costs: the pages opened are locked into the PC's memory while the
/// heap stands (their bytes count against [`most`]); our view of them stays
/// mapped until the driver has let the heap go. The runtime's sections, commit
/// and mappings are untouched.
///
/// What it assumes, as `VICTORY_INPLACE=2` does: nothing reads title memory
/// that a submission not yet run writes through a placed buffer. With every
/// submission waited for (the default) that holds; with submissions in the air
/// ([`crate::host::late`]) it does not (the flights' rules know shader writes
/// only by the ranges copies declare), and nothing is placed then, as the line
/// says. It also assumes the title does not rewrite, while a submission runs,
/// what that submission reads (on the console the card reads title memory when
/// it runs; a copy was taken when the list was submitted).
pub(crate) fn view_level() -> u8 {
    static LEVEL: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| std::env::var("VICTORY_INPLACE_VIEW").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// Whether [`view_level`] asks for a window (`window`) or a title buffer.
fn view_wanted(level: u8, window: bool) -> bool {
    level >= if window { 1 } else { 2 }
}

/// The most title memory in place at once, in bytes
/// (`VICTORY_INPLACE_MB`, 4096): opening locks the pages into the PC's
/// memory, also those the title never touched. For view memory the bytes are
/// the pages of the placed buffers.
fn most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("VICTORY_INPLACE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(4096) << 20)
}

/// In place now: windows and their bytes, title buffers and their bytes;
/// then, since the start: asks turned down because the memory is a view
/// or not private memory committed whole, because the host refused,
/// because of [`most`]; and what was let go because its memory changed.
static STATS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// A buffer placed over title memory, and its heap.
pub(crate) struct Placed {
    pub(crate) buffer: ID3D12Resource,
    pub(crate) heap: ID3D12Heap,
    /// The host GPU address of the title memory's first byte.
    pub(crate) gpu: u64,
    /// Bytes from the buffer's first byte to the title memory's first.
    pub(crate) bias: u64,
    /// For view memory: our view of the pages the heap stands on, kept while
    /// the placement lives ([`ViewKeep`]).
    pub(crate) keep: Option<ViewKeep>,
}

/// Our own view of the section pages a heap of view memory stands on. The heap
/// is opened on it (the title's views stay the title's: it may unmap and map
/// them as it likes), and it is unmapped when the placement is gone: the
/// shadow holds this after its heap, so the heap is released first. The host
/// lets a heap go a moment after its last reference (the pages it holds cannot
/// be unmapped until then), so a view that will not unmap yet is tried again by
/// [`tick`] (the line says how many wait).
pub(crate) struct ViewKeep {
    base: usize,
    /// Once the placement is counted: whether a window, and the bytes of its
    /// pages (what the cap counts and the opening locks).
    live: Option<(bool, u64)>,
}

impl Drop for ViewKeep {
    fn drop(&mut self) {
        if let Some((window, bytes)) = self.live {
            let at = if window { 0 } else { 2 };
            VIEW[at].fetch_sub(1, Ordering::Relaxed);
            VIEW[at + 1].fetch_sub(bytes, Ordering::Relaxed);
        }
        unmap_or_wait(self.base);
    }
}

/// Views of ours that the host would not unmap yet.
static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn unmap_or_wait(base: usize) {
    // SAFETY: a view of ours; nothing of ours reads it any more.
    let gone = unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }) } != 0;
    if !gone {
        WAITING.lock().unwrap_or_else(|e| e.into_inner()).push(base);
        VIEW[V_WAITING].fetch_add(1, Ordering::Relaxed);
    }
}

/// Tries again the views of ours that would not unmap.
fn retry_unmaps() {
    if VIEW[V_WAITING].load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    waiting.retain(|&base| {
        // SAFETY: as in `unmap_or_wait`.
        let gone = unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }) } != 0;
        if gone {
            VIEW[V_WAITING].fetch_sub(1, Ordering::Relaxed);
        }
        !gone
    });
}

/// View memory (`VICTORY_INPLACE_VIEW`), in order: windows in place now and
/// their pages' bytes; title buffers and theirs; then, since the start: asks,
/// placed; turned down by [`Turned`], in its order (9 slots); the microseconds
/// spent opening the placed; and views of ours waiting to be unmapped now.
static VIEW: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
const V_ASKED: usize = 4;
const V_PLACED: usize = 5;
const V_TURNED: usize = 6;
const V_OPEN_US: usize = 15;
const V_WAITING: usize = 16;

/// The longest window ever placed from view memory: a window may be longer than
/// the 4 MiB grid, and what lets go a window whose pages change looks that far
/// below the change ([`crate::shadow::in_place_let_go`]).
static LONGEST: AtomicU64 = AtomicU64::new(0);

/// See [`LONGEST`].
pub(crate) fn placed_longest() -> u64 {
    LONGEST.load(Ordering::Relaxed)
}

/// A window of `len` bytes is placed from view memory ([`LONGEST`]).
pub(crate) fn note_longest(len: u64) {
    LONGEST.fetch_max(len, Ordering::Relaxed);
}

/// Why a range of view memory was not placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Turned {
    /// Nothing of the title's pages at its first byte (private or other memory).
    Unmapped,
    /// Some of its pages are not mapped.
    Holes,
    /// Its pages are in more than one section.
    Crosses,
    /// One section, but its pages are not in the section in the order of its
    /// addresses.
    NotContiguous,
    /// A page of our view of it is not committed read-write.
    Uncommitted,
    /// The host refused (a view, a heap or a buffer), or has no device.
    Host,
    /// More than [`most`] would be locked.
    Cap,
    /// Submissions are in the air ([`crate::host::late`]).
    Late,
    /// The runtime was changing a mapping.
    Changing,
}

impl Turned {
    fn slot(self) -> usize {
        V_TURNED + self as usize
    }
}

/// How the title's views lie over a range of its memory.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Layout {
    /// No view holds its first byte.
    Unmapped,
    /// Views hold a part of it only (a page is missing).
    Holes,
    /// All of it is mapped, from more than one section.
    CrossesSections,
    /// All of it is mapped from one section, its pages not in order.
    NotContiguous,
    /// All of it is one run of one section: the section and the offset of the
    /// first byte in it.
    Run(usize, u64),
}

fn layout_in(views: &BTreeMap<usize, (usize, usize, u64)>, at: usize, len: usize) -> Layout {
    let end = at + len.max(1);
    let Some((&base, &(bytes, section, offset))) = views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at) else {
        return Layout::Unmapped;
    };
    let first = (section, offset + (at - base) as u64);
    let (mut reached, mut crosses, mut ordered) = (base + bytes, false, true);
    while reached < end {
        let Some(&(bytes, s, o)) = views.get(&reached) else {
            return Layout::Holes;
        };
        crosses |= s != first.0;
        ordered &= o == first.1 + (reached - at) as u64;
        reached += bytes;
    }
    if crosses {
        Layout::CrossesSections
    } else if !ordered {
        Layout::NotContiguous
    } else {
        Layout::Run(first.0, first.1)
    }
}

/// [`Layout`] of `[at, at + len)` by the title's views as they are now.
fn layout_of(at: usize, len: usize) -> Layout {
    layout_in(&views().views, at, len)
}

/// The section and offset a placement is made at, or why not.
fn turned_down(layout: Layout) -> Result<(usize, u64), Turned> {
    match layout {
        Layout::Run(section, offset) => Ok((section, offset)),
        Layout::Holes => Err(Turned::Holes),
        Layout::CrossesSections => Err(Turned::Crosses),
        Layout::NotContiguous => Err(Turned::NotContiguous),
        Layout::Unmapped => Err(Turned::Unmapped),
    }
}

/// The 64 KiB pages that hold title memory `[start, start + len)`: their first
/// address and bytes. An ask of no bytes is one.
fn held_by(start: u64, len: u64) -> (u64, u64) {
    let at = start & !(K64 as u64 - 1);
    (at, (start + len.max(1)).next_multiple_of(K64 as u64) - at)
}

/// Whether `bytes` more may be locked when `pinned` are.
fn within_cap(pinned: u64, bytes: u64, most: u64) -> bool {
    pinned.checked_add(bytes).is_some_and(|all| all <= most)
}

/// Whether every page of `[at, at + len)` is committed with one protection,
/// read-write: what the host takes of a view it opens a heap on.
fn committed_rw(at: usize, len: usize) -> bool {
    let end = at.saturating_add(len);
    let mut here = at;
    while here < end {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const c_void, &mut info, size_of_val(&info)) } == 0
            || info.State != mem::MEM_COMMIT
            || info.Protect != mem::PAGE_READWRITE
        {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

/// Title memory `[start, start + len)` that is one run of one section, placed
/// in a heap opened on a view of ours of its pages: the work of
/// [`place_view`] without the switch, the counts and the gates, for the
/// caller that holds [`crate::watch::title_memory_reading`] (the runtime
/// changes no mapping meanwhile) and has the device.
pub(crate) fn place_view_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, Turned> {
    let (at, bytes) = held_by(start, len);
    let (section, offset) = turned_down(layout_of(at as usize, bytes as usize))?;
    // SAFETY: the section of a view the title has: the runtime keeps its handle
    // open while a view of it is there, which the caller's hold on the mapping
    // makes sure of; the range is inside it.
    let base = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if base == 0 {
        if VIEW[Turned::Host.slot()].load(Ordering::Relaxed) < 8 {
            tracing::warn!(section = format_args!("{section:#x}"), offset, bytes, error = %std::io::Error::last_os_error(), "no view of the title's pages beside its own");
        }
        return Err(Turned::Host);
    }
    // Dropped last: the heap goes first.
    let keep = ViewKeep { base, live: None };
    if !committed_rw(base, bytes as usize) {
        return Err(Turned::Uncommitted);
    }
    let refused = |what: &str, e: windows::core::Error| {
        if VIEW[Turned::Host.slot()].load(Ordering::Relaxed) < 8 {
            tracing::warn!(start = format_args!("{start:#x}"), len, error = %e, "title memory in view memory not placed ({what}): a copy instead");
        }
        Turned::Host
    };
    let heap = open(device, From::Part(base, bytes as usize)).map_err(|e| refused("heap", e))?;
    let buffer = place(device, &heap, 0, bytes).map_err(|e| refused("buffer", e))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap, gpu, bias: start - at, keep: Some(keep) })
}

/// [`place_view_in`] for a window or title buffer the switch asks for: refused
/// while submissions are in the air, over the cap, or while the runtime
/// changes a mapping; counted, and the refusals by reason.
fn place_view(start: u64, len: u64, window: bool) -> Option<Placed> {
    VIEW[V_ASKED].fetch_add(1, Ordering::Relaxed);
    let (_, bytes) = held_by(start, len);
    let tried = std::time::Instant::now();
    let result = (|| {
        if crate::host::late() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    "VICTORY_INPLACE_VIEW: submissions are sent without a wait for each (VICTORY_LATE_WAIT / VICTORY_RELAY): nothing is placed in view memory, \
                     since the flights' rules do not know what shaders write through a placed buffer"
                );
            });
            return Err(Turned::Late);
        }
        if !within_cap(VIEW[1].load(Ordering::Relaxed) + VIEW[3].load(Ordering::Relaxed), bytes, most()) {
            return Err(Turned::Cap);
        }
        let host = crate::host::host().ok_or(Turned::Host)?;
        // No change of mapping while the pages are looked at and the view is made
        // (it is let go of afterwards by `title_memory_freeing`). Not waited for:
        // the runtime may be waiting for a lock the caller holds.
        let Some(_mapping) = crate::watch::title_memory_reading_now() else {
            return Err(Turned::Changing);
        };
        place_view_in(&host.device, start, len)
    })();
    match result {
        Ok(mut placed) => {
            let at = if window { 0 } else { 2 };
            VIEW[V_PLACED].fetch_add(1, Ordering::Relaxed);
            VIEW[V_OPEN_US].fetch_add(tried.elapsed().as_micros() as u64, Ordering::Relaxed);
            VIEW[at].fetch_add(1, Ordering::Relaxed);
            VIEW[at + 1].fetch_add(bytes, Ordering::Relaxed);
            counted(window, len);
            if window {
                note_longest(len);
            }
            if let Some(keep) = &mut placed.keep {
                keep.live = Some((window, bytes));
            }
            Some(placed)
        }
        Err(why) => {
            VIEW[why.slot()].fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// Opens the 64 KiB pages that hold title memory `[start, start + len)`
/// as a heap of their own and places one buffer over all of them. `Err`
/// with nothing if the memory is not private memory committed whole
/// (nothing was asked of the host), with the host's error if it refused.
pub(crate) fn place_part(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, Option<windows::core::Error>> {
    let at = start & !(K64 as u64 - 1);
    let bytes = (start + len.max(1)).next_multiple_of(K64 as u64) - at;
    if !private_whole(at as usize, bytes as usize) {
        return Err(None);
    }
    let heap = open(device, From::Part(at as usize, bytes as usize)).map_err(Some)?;
    let buffer = place(device, &heap, 0, bytes).map_err(Some)?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap, gpu, bias: start - at, keep: None })
}

/// Title memory `[start, start + len)` in place, for a window outside
/// buffers or a title buffer, if [`level`] (private memory) or [`view_level`]
/// (the page pool's view memory) asks for it and the memory can be opened;
/// `None` leaves the caller to make a copy, as before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    let private = level() >= if window { 1 } else { 2 };
    let view = view_wanted(view_level(), window);
    if !private && !view {
        return None;
    }
    if view {
        let (at, bytes) = held_by(start, len);
        if layout_of(at as usize, bytes as usize) != Layout::Unmapped {
            return place_view(start, len, window);
        }
        if !private {
            // Not view memory, and private memory is not asked for.
            VIEW[Turned::Unmapped.slot()].fetch_add(1, Ordering::Relaxed);
            return None;
        }
    } else if cover(start as usize, len as usize) != Cover::None {
        // View memory: known from the runtime without asking Windows.
        STATS[4].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if STATS[1].load(Ordering::Relaxed) + STATS[3].load(Ordering::Relaxed) + len > most() {
        STATS[6].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let host = crate::host::host()?;
    match place_part(&host.device, start, len) {
        Ok(placed) => {
            let at = if window { 0 } else { 2 };
            STATS[at].fetch_add(1, Ordering::Relaxed);
            STATS[at + 1].fetch_add(len, Ordering::Relaxed);
            Some(placed)
        }
        Err(None) => {
            STATS[4].fetch_add(1, Ordering::Relaxed);
            None
        }
        Err(Some(e)) => {
            if STATS[5].fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::warn!(start = format_args!("{start:#x}"), len, error = %e, "title memory not opened in place: a copy instead");
            }
            None
        }
    }
}

/// Something placed elsewhere (`crate::port`) in the same form: counted as
/// [`place_for`] counts, so that [`gone`] takes it off again.
pub(crate) fn counted(window: bool, bytes: u64) {
    let at = if window { 0 } else { 2 };
    STATS[at].fetch_add(1, Ordering::Relaxed);
    STATS[at + 1].fetch_add(bytes, Ordering::Relaxed);
}

/// What [`place_for`] gave is gone.
pub(crate) fn gone(window: bool, bytes: u64) {
    let at = if window { 0 } else { 2 };
    STATS[at].fetch_sub(1, Ordering::Relaxed);
    STATS[at + 1].fetch_sub(bytes, Ordering::Relaxed);
}

/// Title memory `[at, at + len)` is about to show something else, or the
/// title is about to decommit, free or protect it: what is in place there
/// is let go (the tables forget it; its heap goes when the last list and
/// slot that hold it do). Called for memory the runtime maps anew; for
/// the runtime to call before the title's own `VirtualFree` once it takes
/// that call over.
pub fn title_memory_freeing(at: usize, len: usize) {
    // Renderer port 1's regions there: no longer what the title shows.
    crate::port::forget(at, len);
    if STATS[0].load(Ordering::Relaxed) + STATS[2].load(Ordering::Relaxed) == 0 {
        return;
    }
    let gone = crate::shadow::in_place_let_go(at as u64, len as u64);
    STATS[7].fetch_add(gone, Ordering::Relaxed);
}

/// The line of what is in place, every ten seconds while [`level`] is on.
fn say() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let last = LAST.load(Ordering::Relaxed);
    if now < last + 10_000 || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    tracing::info!(
        "title memory in place: {} windows {} MB, {} title buffers {} MB (no copy, no refresh, no copy-back); turned down: {} view memory or not private memory committed whole, \
         {} refused by the host, {} over VICTORY_INPLACE_MB; {} let go because their memory changed",
        s[0],
        s[1] >> 20,
        s[2],
        s[3] >> 20,
        s[4],
        s[5],
        s[6],
        s[7]
    );
    if view_level() > 0 {
        let v: Vec<u64> = VIEW.iter().map(|s| s.load(Ordering::Relaxed)).collect();
        let placed = v[V_PLACED].max(1);
        tracing::info!(
            "title memory in place from the page pool's view memory (VICTORY_INPLACE_VIEW={}; counted in the totals above, no host copy): {} windows {} MB and {} title buffers {} MB \
             of pages locked in the PC's memory now; since the start {} asked, {} placed (opening them took {:.1} ms each); turned down: {} not view memory, {} with pages not mapped, \
             {} across sections, {} not contiguous in the section, {} not committed, {} refused by the host, {} over VICTORY_INPLACE_MB, {} with submissions in the air \
             (VICTORY_LATE_WAIT, VICTORY_RELAY), {} while the runtime changed a mapping; {} views of ours waiting for the host to let their heap go",
            view_level(),
            v[0],
            v[1] >> 20,
            v[2],
            v[3] >> 20,
            v[V_ASKED],
            v[V_PLACED],
            v[V_OPEN_US] as f64 / 1000.0 / placed as f64,
            v[V_TURNED],
            v[V_TURNED + 1],
            v[V_TURNED + 2],
            v[V_TURNED + 3],
            v[V_TURNED + 4],
            v[V_TURNED + 5],
            v[V_TURNED + 6],
            v[V_TURNED + 7],
            v[V_TURNED + 8],
            v[V_WAITING]
        );
    }
}

/// What a heap is opened on.
///
/// There is no variant for a section's handle (`OpenExistingHeapFromFileMapping`),
/// and the call is made nowhere in this tree. Measured on the card (RTX 3050
/// Laptop, driver 610.88, `examples/section_probe.rs`, 2026-12-01): it works
/// (bytes agree both ways, through views unmapped and mapped elsewhere), but each
/// section opened that way kept its whole commit charge for good: after the heap
/// was released, every view unmapped and the handle closed the system's commit
/// was still up by the section's size (a 256 MB section, then four of 1,200 MB,
/// again and again: +256 MB and +4,836 MB each run, 16 GB in all), and it stayed
/// up after the process ended, with no process holding it. Only a driver reset or
/// a reboot gives it back. A view of the same section opened by address
/// (`Part`) gave everything back in the same probe. Do not add the call again
/// without a probe that watches the commit across the process's end.
pub(crate) enum From {
    /// A whole `VirtualAlloc` allocation, by its base address.
    Region(usize),
    /// A committed part of one, or of a view of a section: address and bytes.
    Part(usize, usize),
}

/// Opens a heap on memory the process has.
pub(crate) fn open(device: &ID3D12Device, from: From) -> windows::core::Result<ID3D12Heap> {
    // SAFETY: the calls take an address and check it themselves; a refusal
    // is an error code.
    unsafe {
        match from {
            From::Region(at) => device.cast::<ID3D12Device3>()?.OpenExistingHeapFromAddress(at as *const c_void),
            From::Part(at, bytes) => device.cast::<ID3D12Device13>()?.OpenExistingHeapFromAddress1(at as *const c_void, bytes),
        }
    }
}

fn buffer_desc(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

/// A buffer of `size` bytes at `offset` (a multiple of 64 KiB) of an
/// opened heap, which shaders may read and write, in the common state.
pub(crate) fn place(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let mut placed: Option<ID3D12Resource> = None;
    // The heap is cross-adapter shared, so the buffer must say so too.
    let flags = D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &buffer_desc(size, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

// The title's views of its physical pages, as the runtime maps them: the
// census needs them to say which view memory is one run of a section (one
// placed buffer could show it) and which is scattered pages.

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// By section and byte offset of a 64 KiB page: the address of that
    /// page in every view that shows it. A write through one view of a
    /// page is a write of the bytes every other view shows
    /// (`crate::watch` guards them all).
    pages: BTreeMap<(usize, u64), Vec<usize>>,
    /// Of those, how many are shown more than once.
    pages_twice: usize,
    /// Sections by handle: bytes, and whether made committed.
    sections: Vec<(usize, u64, bool)>,
    /// Our own view of a whole section, by its handle (0: the host gave
    /// none), made when first asked for ([`beside`]) and kept.
    whole: Vec<(usize, usize)>,
}

/// Read by many threads at once (write faults, landings), changed when the
/// runtime maps or unmaps.
static VIEWS: std::sync::RwLock<Views> = std::sync::RwLock::new(Views {
    views: BTreeMap::new(),
    pages: BTreeMap::new(),
    pages_twice: 0,
    sections: Vec::new(),
    whole: Vec::new(),
});

fn views() -> std::sync::RwLockReadGuard<'static, Views> {
    VIEWS.read().unwrap_or_else(|e| e.into_inner())
}

fn views_mut() -> std::sync::RwLockWriteGuard<'static, Views> {
    VIEWS.write().unwrap_or_else(|e| e.into_inner())
}

/// The runtime made a section of `bytes` for physical pages; `committed`
/// if with `SEC_COMMIT` (the census says which; nothing opens a section
/// itself as a heap, see `From`).
pub fn title_memory_section(section: usize, bytes: u64, committed: bool) {
    // A handle's number given out again: nothing of the section that had it
    // stands on its pages any more (`crate::alias_rt`).
    crate::alias_rt::section_gone(section);
    let mut v = views_mut();
    v.sections.retain(|s| s.0 != section);
    // A handle's number given out again: the view was of the section that
    // had it before (it stays mapped: someone may be writing through it).
    v.whole.retain(|w| w.0 != section);
    v.sections.push((section, bytes, committed));
}

/// The runtime lets go of a section, and of its handle: no view the title
/// sees is of it any more, and [`beside`]'s view goes.
pub fn title_memory_section_gone(section: usize) {
    // The card's memory behind its pages goes with them.
    crate::alias_rt::section_gone(section);
    let whole = {
        let mut v = views_mut();
        let at = v.whole.iter().position(|w| w.0 == section);
        at.map(|i| v.whole.swap_remove(i).1)
    };
    if let Some(base) = whole.filter(|&base| base != 0) {
        // SAFETY: a view of ours. Who writes through it found the section
        // in a view the title saw and holds off its unmapping
        // (`crate::watch::title_memory_reading`), which came before this.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }) };
    }
}

/// The title freed pages of its sections (`XMemFreePhysicalPages`): each is a
/// section and the page's index in it. The card's memory behind a chunk of 256
/// pages goes once none of them is left (`crate::alias_rt`).
pub fn title_memory_pages_freed(freed: &[(usize, usize)]) {
    if !crate::alias_rt::on() {
        return;
    }
    let mut by_section: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
    for &(section, index) in freed {
        if let Ok(index) = u32::try_from(index) {
            by_section.entry(section).or_default().push(index);
        }
    }
    for (section, pages) in by_section {
        crate::alias_rt::pages_freed(section, &pages);
    }
}

/// What the title's views show of each 64 KiB page of `[start, start + len)`
/// (the pages that hold those bytes), in address order: the section, the page's
/// number in it, at how many addresses it is shown and the bytes of the
/// section; `None` for a page no view shows. For `crate::alias_rt`, which maps
/// a target's tiles onto the pages it shows.
pub(crate) fn alias_pages(start: usize, len: usize) -> Vec<Option<crate::alias_rt::PageFact>> {
    let first = start & !(K64 - 1);
    let end = start.saturating_add(len).next_multiple_of(K64);
    let v = views();
    (first..end)
        .step_by(K64)
        .map(|at| {
            let (&base, &(bytes, section, offset)) =
                v.views.range(..=at).next_back().filter(|(base, view)| at < **base + view.0)?;
            let _ = bytes;
            let at_offset = offset + (at - base) as u64;
            let shown = v.pages.get(&(section, at_offset)).map_or(0, Vec::len);
            let section_bytes = v.sections.iter().find(|s| s.0 == section).map(|s| s.1)?;
            Some(crate::alias_rt::PageFact {
                section,
                page: u32::try_from(at_offset / K64 as u64).ok()?,
                shown,
                section_bytes,
            })
        })
        .collect()
}

/// The runtime mapped `[at, at + len)` as a view of `section` from
/// `offset` on. Call after [`crate::title_memory_remapped`] of the range.
pub fn title_memory_view(at: usize, len: usize, section: usize, offset: u64) {
    {
        let mut v = views_mut();
        v.views.insert(at, (len, section, offset));
        for k in 0..len.div_ceil(K64) {
            let shown = v.pages.entry((section, offset + (k * K64) as u64)).or_default();
            shown.push(at + k * K64);
            let twice = shown.len() == 2;
            v.pages_twice += usize::from(twice);
        }
    }
    // This view is writable from now on: a guard over the same bytes at
    // another view must look at them again, and the pages are noted written
    // there (`crate::watch`).
    crate::watch::views_mapped(section, offset, len);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(at: usize, len: usize) {
    // Targets that stand on pages shown there are looked at again before their
    // next use (`crate::alias_rt`).
    crate::alias_rt::remapped(at, len);
    let mut v = views_mut();
    if v.views.is_empty() {
        return;
    }
    let end = at.saturating_add(len);
    let first = v.views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at).map(|(base, _)| *base);
    let gone: Vec<usize> = first.into_iter().chain(v.views.range(at.saturating_add(1)..end).map(|(base, _)| *base)).collect();
    for base in gone {
        let Some((bytes, section, offset)) = v.views.remove(&base) else {
            continue;
        };
        for k in 0..bytes.div_ceil(K64) {
            let key = (section, offset + (k * K64) as u64);
            if let Some(pages) = v.pages.get_mut(&key) {
                let page = base + k * K64;
                let before = pages.len();
                pages.retain(|&shown| shown != page);
                let after = pages.len();
                if after == 0 {
                    v.pages.remove(&key);
                }
                v.pages_twice = v.pages_twice.saturating_sub(usize::from(before >= 2 && after < 2));
            }
        }
    }
}

/// The 64 KiB pages of `[start, end)` that the title shows at other
/// addresses too, in address order, each with those; not the ones it shows
/// in very many views (`crate::watch::MANY_VIEWS`).
pub(crate) fn shown_elsewhere(start: usize, end: usize) -> Vec<(usize, Vec<usize>)> {
    let v = views();
    let mut out = Vec::new();
    if start >= end || v.pages_twice == 0 {
        return out;
    }
    let first = v.views.range(..=start).next_back().filter(|(base, view)| *base + view.0 > start).map(|(base, _)| *base);
    for (&base, &(bytes, section, offset)) in v.views.range(first.unwrap_or(start)..end) {
        let from = start.max(base) & !(K64 - 1);
        for page in (from..end.min(base + bytes)).step_by(K64) {
            let Some(shown) = v.pages.get(&(section, offset + (page - base) as u64)) else {
                continue;
            };
            if (2..=crate::watch::MANY_VIEWS).contains(&shown.len()) {
                out.push((page, shown.iter().copied().filter(|&at| at != page).collect()));
            }
        }
    }
    out
}

/// The address of the 64 KiB page shown at `page` in every title view that
/// shows it, `page`'s own address included; empty if `page` is not a view.
pub(crate) fn pages_of(page: usize) -> Vec<usize> {
    let v = views();
    let Some((&base, &(bytes, section, offset))) = v.views.range(..=page).next_back() else {
        return Vec::new();
    };
    let within = page.wrapping_sub(base);
    if within >= bytes || !within.is_multiple_of(K64) {
        return Vec::new();
    }
    v.pages.get(&(section, offset + within as u64)).cloned().unwrap_or_default()
}

/// The title views that show any of the physical bytes `[offset, offset +
/// len)` of `section`, as `(address, bytes)` ranges in address order; not
/// those of a page shown in very many views (`MANY_VIEWS`).
pub(crate) fn views_of_section(section: usize, offset: u64, len: usize) -> Vec<(usize, usize)> {
    if len == 0 {
        return Vec::new();
    }
    let v = views();
    let end = offset.saturating_add(len as u64);
    let mut pages: Vec<usize> = Vec::new();
    let mut at = offset - offset % K64 as u64;
    while at < end {
        if let Some(shown) = v.pages.get(&(section, at))
            && shown.len() <= crate::watch::MANY_VIEWS
        {
            pages.extend(shown.iter().copied());
        }
        match at.checked_add(K64 as u64) {
            Some(next) => at = next,
            None => break,
        }
    }
    pages.sort_unstable();
    pages.dedup();
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(pages.len());
    for page in pages {
        match runs.last_mut() {
            Some((first, bytes)) if *first + *bytes == page => *bytes += K64,
            _ => runs.push((page, K64)),
        }
    }
    runs
}

/// How many bytes of `[at, at + len)` views of physical pages show; `None`
/// if no view touches it (nothing is mapped there, or memory of another
/// kind). The runtime's own record of what it mapped: no question to the
/// host.
pub(crate) fn shown_bytes(at: usize, len: usize) -> Option<u64> {
    let end = at.saturating_add(len);
    let v = views();
    let first = v.views.range(..=at).next_back();
    let rest = v.views.range(at.saturating_add(1)..end.max(at.saturating_add(1)));
    let (mut there, mut any) = (0u64, false);
    for (&base, view) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), base.saturating_add(view.0).min(end));
        if from < to {
            there += (to - from) as u64;
            any = true;
        }
    }
    any.then_some(there)
}

/// What of `[at, at + len)` views of physical pages show, in order, pieces
/// that touch as one: (address, bytes). Empty: nothing, or memory of another
/// kind.
pub(crate) fn shown_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    let end = at.saturating_add(len);
    let v = views();
    let first = v.views.range(..=at).next_back();
    let rest = v.views.range(at.saturating_add(1)..end.max(at.saturating_add(1)));
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&base, view) in first.into_iter().chain(rest) {
        let (from, to) = (base.max(at), base.saturating_add(view.0).min(end));
        if from >= to {
            continue;
        }
        match runs.last_mut() {
            Some((run, bytes)) if *run + *bytes == from => *bytes += to - from,
            _ => runs.push((from, to - from)),
        }
    }
    runs
}

/// How the views cover `[at, at + len)`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) enum Cover {
    /// No view holds its first byte.
    None,
    /// Views hold a part of it only.
    Holes,
    /// Views hold all of it, from more than one place.
    Scattered,
    /// All of it is one run of one section: the section and the offset of
    /// `at` in it.
    Run(usize, u64),
}

fn cover_in(views: &BTreeMap<usize, (usize, usize, u64)>, at: usize, len: usize) -> Cover {
    let end = at + len.max(1);
    let Some((&base, &(bytes, section, offset))) = views.range(..=at).next_back().filter(|(base, view)| *base + view.0 > at) else {
        return Cover::None;
    };
    let first = (section, offset + (at - base) as u64);
    let (mut reached, mut one) = (base + bytes, true);
    while reached < end {
        let Some(&(bytes, s, o)) = views.get(&reached) else {
            return Cover::Holes;
        };
        one &= s == first.0 && o == first.1 + (reached - at) as u64;
        reached += bytes;
    }
    if one { Cover::Run(first.0, first.1) } else { Cover::Scattered }
}

/// [`Cover`] of `[at, at + len)` by the title's views as they are now.
pub(crate) fn cover(at: usize, len: usize) -> Cover {
    cover_in(&views().views, at, len)
}

/// The whole stretch of views around `[at, at + len)` that follow one
/// another in memory and in one section alike, if the range is one run of a
/// section ([`Cover::Run`]): its first address, its bytes, the section and
/// the offset of its first byte in it.
pub(crate) fn stretch(at: usize, len: usize) -> Option<(usize, usize, usize, u64)> {
    let v = views();
    stretch_in(&v.views, at, len)
}

fn stretch_in(views: &BTreeMap<usize, (usize, usize, u64)>, at: usize, len: usize) -> Option<(usize, usize, usize, u64)> {
    let Cover::Run(section, offset) = cover_in(views, at, len) else {
        return None;
    };
    // Every view of the stretch has the same address less section offset.
    let delta = at as i128 - offset as i128;
    let follows = |a: usize, s: usize, o: u64| s == section && a as i128 - o as i128 == delta;
    let (&first, &(n, _, _)) = views.range(..=at).next_back()?;
    let mut start = first;
    for (&a, &(n, s, o)) in views.range(..first).rev() {
        if a + n != start || !follows(a, s, o) {
            break;
        }
        start = a;
    }
    let mut stop = first + n;
    for (&a, &(n, s, o)) in views.range(first + 1..) {
        if a != stop || !follows(a, s, o) {
            break;
        }
        stop = a + n;
    }
    Some((start, stop - start, section, (start as i128 - delta) as u64))
}

/// Another address of the title memory `[at, at + len)`, if it is a view of
/// the title's pages, all of it one run of a section: in a view of ours of
/// the whole section, which is never guarded (`crate::watch`) nor changed.
///
/// The section's pages are reserved and the runtime commits each before it
/// shows it, which holds for every view of the section. The caller holds
/// `crate::watch::title_memory_reading`: until it lets go the title sees
/// the same pages at `at`.
pub(crate) fn beside(at: usize, len: usize) -> Option<usize> {
    let known = {
        let v = views();
        let Cover::Run(section, offset) = cover_in(&v.views, at, len) else {
            return None;
        };
        v.whole.iter().find(|w| w.0 == section).map(|w| (w.1, offset))
    };
    if let Some((base, offset)) = known {
        return (base != 0).then(|| base + offset as usize);
    }
    let mut v = views_mut();
    let Cover::Run(section, offset) = cover_in(&v.views, at, len) else {
        return None;
    };
    let base = match v.whole.iter().find(|w| w.0 == section) {
        Some(w) => w.1,
        None => {
            let &(_, bytes, _) = v.sections.iter().find(|s| s.0 == section)?;
            // SAFETY: the whole of a section the runtime made; a view the
            // title sees is of it, so its handle is open.
            let base = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, 0, 0, bytes as usize) }.Value as usize;
            if base == 0 {
                tracing::warn!(error = %std::io::Error::last_os_error(), "no view of the title's pages beside its own");
            }
            v.whole.push((section, base));
            base
        }
    };
    (base != 0).then(|| base + offset as usize)
}

/// Our own address of the 64 KiB page the title sees at `page` ([`beside`]),
/// and every address the title sees it at (0: no more); `None` if the page is
/// in no view of a section, or in very many. While the caller holds
/// `crate::watch::title_memory_reading`.
pub(crate) fn beside_page(page: usize) -> Option<(usize, [usize; 8])> {
    for asked in [false, true] {
        {
            let v = views();
            let (&base, &(bytes, section, offset)) = v.views.range(..=page).next_back()?;
            let within = page.wrapping_sub(base);
            if within >= bytes || !within.is_multiple_of(K64) {
                return None;
            }
            let offset = offset + within as u64;
            if let Some(whole) = v.whole.iter().find(|w| w.0 == section) {
                let mut shown = [0; 8];
                let all = v.pages.get(&(section, offset))?;
                shown.get_mut(..all.len())?.copy_from_slice(all);
                return (whole.1 != 0).then(|| (whole.1 + offset as usize, shown));
            }
        }
        if asked || beside(page, K64).is_none() {
            return None;
        }
    }
    None
}

/// Whether `[at, at + len)` is private memory, all committed and
/// read-write: what [`From::Part`] takes. One question to Windows (it
/// walks the page tables to the end of the pages that share the first
/// one's state: a millisecond in the title's big blocks, so ask when a
/// copy is made, not when it is used).
pub(crate) fn private_whole(at: usize, len: usize) -> bool {
    // SAFETY: plain data filled in by the query.
    let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { mem::VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == mem::MEM_COMMIT
        && info.Type == mem::MEM_PRIVATE
        && info.Protect == mem::PAGE_READWRITE
        && (info.BaseAddress as usize).saturating_add(info.RegionSize) >= at.saturating_add(len)
}

fn hr<T>(result: &windows::core::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(e) => format!("REFUSED {:#010x} ({})", e.code().0, e.message().trim()),
    }
}

/// A queue, a list and a fence of the probe's own on `device`: nothing of
/// the host's submissions is touched.
pub(crate) struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    done: u64,
    event: HANDLE,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // SAFETY: our event.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.event);
        }
    }
}

impl Rig {
    pub(crate) fn new(device: &ID3D12Device) -> windows::core::Result<Rig> {
        // SAFETY: plain creation of objects of our own.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Rig { device: device.clone(), queue, allocator, list, fence, done: 0, event })
        }
    }

    /// Records with `record`, runs it and waits (ten seconds at most).
    fn run(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> windows::core::Result<()> {
        // SAFETY: our own list and queue, one run at a time.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            record(&self.list);
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.done += 1;
            self.queue.Signal(&self.fence, self.done)?;
            self.fence.SetEventOnCompletion(self.done, self.event)?;
            if WaitForSingleObject(self.event, 10_000).0 != 0 {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
            self.device.GetDeviceRemovedReason()
        }
    }

    fn committed(&self, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(size, D3D12_RESOURCE_FLAG_NONE), state, None, &mut buffer)?
        };
        buffer.ok_or_else(windows::core::Error::empty)
    }

    /// What the GPU reads of `size` bytes of `resource` from `offset`.
    pub(crate) fn fetch(&mut self, resource: &ID3D12Resource, offset: u64, size: usize) -> windows::core::Result<Vec<u8>> {
        let back = self.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // SAFETY: two live buffers, the range inside both.
        self.run(|list| unsafe { list.CopyBufferRegion(&back, 0, resource, offset, size as u64) })?;
        let mut data = std::ptr::null_mut();
        // SAFETY: the mapping holds `size` bytes until unmapped.
        unsafe {
            back.Map(0, None, Some(&mut data))?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
            back.Unmap(0, None);
            Ok(bytes)
        }
    }

    /// The GPU writes `bytes` at `offset` of `resource` (a copy).
    pub(crate) fn store(&mut self, resource: &ID3D12Resource, offset: u64, bytes: &[u8]) -> windows::core::Result<()> {
        let up = self.committed(D3D12_HEAP_TYPE_UPLOAD, bytes.len() as u64, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let mut data = std::ptr::null_mut();
        // SAFETY: the mapping holds the buffer's bytes until unmapped.
        unsafe {
            up.Map(0, None, Some(&mut data))?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len());
            up.Unmap(0, None);
        }
        // SAFETY: two live buffers, the range inside both.
        self.run(|list| unsafe { list.CopyBufferRegion(resource, offset, &up, 0, bytes.len() as u64) })
    }

    /// A compute shader stores, through a root unordered-access view at
    /// `gpu`, the sum of the buffer's first two words in its third.
    fn shade(&mut self, gpu: u64) -> windows::core::Result<()> {
        const SOURCE: &str = "#define RS \"UAV(u0)\"\nRWByteAddressBuffer b : register(u0);\n[RootSignature(RS)]\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(8, b.Load(0) + b.Load(4)); }\n";
        let mut code: Option<ID3DBlob> = None;
        // SAFETY: the source and names live through the call; then the
        // blob's own bytes, which hold the root signature too.
        let (root, pso): (ID3D12RootSignature, ID3D12PipelineState) = unsafe {
            D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), s!("inplace"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, None)?;
            let code = code.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
            let pso = self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            })?;
            (root, pso)
        };
        // SAFETY: an open list of ours; the view names a live buffer.
        self.run(|list| unsafe {
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRootUnorderedAccessView(0, gpu);
            list.Dispatch(1, 1, 1);
        })
    }

    /// Milliseconds the card takes to copy `bytes` of `from` into its own
    /// memory, the best of three.
    fn copy_ms(&mut self, from: &ID3D12Resource, bytes: u64) -> windows::core::Result<f64> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut to: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe {
            self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COMMON, None, &mut to)?
        };
        let to = to.ok_or_else(windows::core::Error::empty)?;
        let mut best = f64::MAX;
        for _ in 0..3 {
            let started = std::time::Instant::now();
            // SAFETY: two live buffers of `bytes` bytes or more.
            self.run(|list| unsafe { list.CopyBufferRegion(&to, 0, from, 0, bytes) })?;
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        Ok(best)
    }
}

fn fill(at: *mut u8, len: usize, seed: u8) {
    for i in 0..len {
        // SAFETY: the caller's own committed memory of `len` bytes.
        unsafe { at.add(i).write((i as u8).wrapping_mul(31).wrapping_add(seed)) };
    }
}

fn same(at: *const u8, bytes: &[u8]) -> bool {
    // SAFETY: the caller's own committed memory of that length.
    unsafe { std::slice::from_raw_parts(at, bytes.len()) == bytes }
}

/// The process's working set in MB.
fn working_set_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut counters = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(windows_sys::Win32::System::Threading::GetCurrentProcess(), &mut counters, counters.cb) };
    counters.WorkingSetSize as u64 >> 20
}

/// What the probe found. The lines are the whole account; the flags are
/// what the stages build on.
#[derive(Default)]
pub(crate) struct Probe {
    pub(crate) lines: Vec<String>,
    /// A part of private, write-watched memory opens, a buffer in it shows
    /// the memory's bytes to the GPU, also those the CPU wrote afterwards.
    pub(crate) part_reads: bool,
    /// What the GPU writes there (a copy, and a shader through unordered
    /// access) the CPU reads at the memory's address.
    pub(crate) part_writes: bool,
    /// A view of ours of a reserved section's committed pages (as `xmem` makes
    /// the page pool) is taken as a heap.
    pub(crate) section_reserved_ok: bool,
    /// The same two as above for such a heap, against the title's view of
    /// the same pages.
    pub(crate) section_reads: bool,
    pub(crate) section_writes: bool,
    /// The heap outlives the title's view: the GPU's write after the title's
    /// view is unmapped shows in our view.
    pub(crate) section_outlives_views: bool,
}

/// Tries the openings on memory of the probe's own, made the way `xmem`
/// makes title memory, with a queue of its own on `device`; `memory`
/// gives the card's memory account (`Host::video_memory`) where there is
/// one. Nothing of the title's is touched. `mb` is the size of the cost
/// measurement (0 leaves it out).
pub(crate) fn probe(device: &ID3D12Device, memory: &dyn Fn() -> Option<[u64; 4]>, mb: usize) -> Probe {
    let mut p = Probe::default();
    let mut rig = match Rig::new(device) {
        Ok(rig) => rig,
        Err(e) => {
            p.lines.push(format!("no queue of its own: {e}"));
            return p;
        }
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: a plain query that fills our structure.
    let _ = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut options).cast(), size_of_val(&options) as u32) };
    p.lines.push(format!(
        "the device: ID3D12Device3 {}, ID3D12Device13 {} (parts of an allocation); cross-adapter row-major textures {}; heap tier {}",
        device.cast::<ID3D12Device3>().is_ok(),
        device.cast::<ID3D12Device13>().is_ok(),
        options.CrossAdapterRowMajorTextureSupported.as_bool(),
        options.ResourceHeapTier.0
    ));
    // SAFETY: memory of the probe's own, made and released here; every
    // address used lies inside it.
    unsafe {
        private(&mut p, &mut rig);
        section(&mut p, &mut rig);
        if mb > 0 {
            cost(&mut p, &mut rig, memory, mb);
        }
    }
    p.lines.push(format!(
        "VERDICT: private memory in place: reads {}, writes {}; the page pool's pages in place through a view of ours of a reserved section: opened {}, reads {}, writes {}, \
         whatever the title's views do {}",
        p.part_reads, p.part_writes, p.section_reserved_ok, p.section_reads, p.section_writes, p.section_outlives_views
    ));
    p
}

fn describe(heap: &ID3D12Heap) -> String {
    // SAFETY: a plain query.
    let d = unsafe { heap.GetDesc() };
    format!(
        "heap of {} KiB: type {} (4 = custom), CPU pages {} (3 = write-back), pool {} (1 = the PC's memory), alignment {}, flags {:#x} (0x1 shared, 0x20 cross-adapter, 0x200 write watch, 0x400 shader atomics)",
        d.SizeInBytes >> 10,
        d.Properties.Type.0,
        d.Properties.CPUPageProperty.0,
        d.Properties.MemoryPoolPreference.0,
        d.Alignment,
        d.Flags.0
    )
}

/// Private memory, reserved as `xmem` reserves the title's heaps
/// (committed, read-write, write-watched): a part of it opened.
unsafe fn private(p: &mut Probe, rig: &mut Rig) {
    const SIZE: usize = 64 * K64;
    // SAFETY (the whole function): the allocation below, `SIZE` bytes.
    unsafe {
        let base = mem::VirtualAlloc(std::ptr::null(), SIZE, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
        if base.is_null() {
            p.lines.push("private memory: none to try with".to_owned());
            return;
        }
        // The part: 16 pages from the 16th on.
        let (at, bytes) = (base.add(16 * K64), 16 * K64);
        let whole = open(&rig.device, From::Region(base as usize));
        p.lines.push(format!("private memory, the whole allocation (OpenExistingHeapFromAddress): {}", hr(&whole)));
        drop(whole);
        let opened = open(&rig.device, From::Part(at as usize, bytes));
        p.lines.push(format!("private memory, a part of it (OpenExistingHeapFromAddress1): {}", hr(&opened)));
        if let Ok(heap) = &opened {
            p.lines.push(format!("  {}", describe(heap)));
            let placed = place(&rig.device, heap, K64 as u64, 4 * K64 as u64);
            p.lines.push(format!("  a buffer placed in it (cross-adapter, unordered access): {}", hr(&placed)));
            if let Ok(buffer) = &placed {
                let memory = at.add(K64);
                fill(memory, 4 * K64, 1);
                let first = rig.fetch(buffer, 0, 4 * K64).is_ok_and(|got| same(memory, &got));
                fill(memory, 4 * K64, 77);
                let second = rig.fetch(buffer, 0, 4 * K64).is_ok_and(|got| same(memory, &got));
                p.part_reads = first && second;
                p.lines.push(format!("  the GPU reads the memory's bytes: {first}; and those the CPU wrote afterwards, with no call in between: {second}"));
                mem::ResetWriteWatch(base.cast(), SIZE);
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x5a).collect();
                let copied = rig.store(buffer, 4096, &new).is_ok() && same(memory.add(4096), &new);
                let (mut found, mut count, mut granularity) = ([0usize; 64], 64usize, 0u32);
                let watched = mem::GetWriteWatch(0, base.cast(), SIZE, found.as_mut_ptr().cast(), &mut count, &mut granularity) == 0;
                memory.cast::<[u32; 3]>().write([40, 2, 0]);
                let shaded = rig.shade(buffer.GetGPUVirtualAddress());
                let shader = shaded.is_ok() && memory.cast::<[u32; 3]>().read()[2] == 42;
                p.part_writes = copied && shader;
                p.lines.push(format!(
                    "  the CPU reads at the memory's address what the GPU wrote: by a copy {copied}; by a shader through unordered access {shader} ({}); \
                     write watching saw {} of the copy's 16 pages{}",
                    hr(&shaded),
                    if watched { count } else { 0 },
                    if watched { "" } else { " (the asking failed)" }
                ));
            }
            // What the title can still do with the pages while the heap stands.
            let mut old = 0;
            let protect_in = mem::VirtualProtect(at.add(8 * K64).cast(), K64, mem::PAGE_READONLY, &mut old) != 0;
            if protect_in {
                mem::VirtualProtect(at.add(8 * K64).cast(), K64, mem::PAGE_READWRITE, &mut old);
            }
            let decommit_in = mem::VirtualFree(at.add(9 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
            let decommit_out = mem::VirtualFree(base.add(40 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
            p.lines.push(format!(
                "  with the heap standing, the title's own calls: read-only inside the part {protect_in}, decommit inside {decommit_in}, decommit outside {decommit_out} \
                 (false inside means the heap must go before the title frees or guards those pages)"
            ));
            drop(placed);
        }
        drop(opened);
        let freed = mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE) != 0;
        p.lines.push(format!("  released after the heap went: {freed}"));
    }
}

/// A section made as `xmem` makes the page pool (reserved, its pages
/// committed through the title's view of them, a placeholder cut as the title
/// cuts its reservations), and a view of ours of the same pages opened by
/// address (as [`place_view_in`] does): the card reads and writes the title's
/// bytes, the title's view goes read-only or is unmapped under the heap, and
/// our view is the one thing the host holds.
unsafe fn section(p: &mut Probe, rig: &mut Rig) {
    const SIZE: usize = 32 * K64;
    // SAFETY (the whole function): the section, placeholder and views
    // made below.
    unsafe {
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        let handle = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_RESERVE, 0, SIZE as u32, std::ptr::null());
        let hole = mem::VirtualAlloc2(process, std::ptr::null(), SIZE, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0).cast::<u8>();
        if handle.is_null() || hole.is_null() {
            p.lines.push("a reserved section: none to try with".to_owned());
            return;
        }
        // Pages 4..12 of the section at the placeholder's start, committed.
        mem::VirtualFree(hole.cast(), 8 * K64, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
        let view = mem::MapViewOfFile3(handle, process, hole.cast(), (4 * K64) as u64, 8 * K64, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
        let committed = !view.Value.is_null() && !mem::VirtualAlloc(view.Value, 8 * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null();
        let ours = mem::MapViewOfFile(handle, mem::FILE_MAP_WRITE, 0, (4 * K64) as u32, 8 * K64).Value as usize;
        let sees_committed = committed && ours != 0 && committed_rw(ours, 8 * K64);
        p.lines.push(format!("a reserved section, its pages committed through the title's view: a view of ours of them reads as committed read-write: {sees_committed}"));
        let mut unmapped = false;
        let opened = if sees_committed { Some(open(&rig.device, From::Part(ours, 8 * K64))) } else { None };
        if let Some(opened) = &opened {
            p.lines.push(format!("  the view of ours opened by address (OpenExistingHeapFromAddress1): {}", hr(opened)));
        }
        if let Some(Ok(heap)) = &opened {
            p.section_reserved_ok = true;
            p.lines.push(format!("  {}", describe(heap)));
            // The section's page 5 is the title's view's second page.
            let placed = place(&rig.device, heap, K64 as u64, 2 * K64 as u64);
            p.lines.push(format!("  a buffer placed at the offset of that page in our view: {}", hr(&placed)));
            if let Ok(buffer) = &placed {
                let memory = hole.add(K64);
                fill(memory, 2 * K64, 3);
                p.section_reads = rig.fetch(buffer, 0, 2 * K64).is_ok_and(|got| same(memory, &got));
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x33).collect();
                p.section_writes = rig.store(buffer, 0, &new).is_ok() && same(memory, &new);
                // The guard of `watch.rs`: the title's view read-only.
                let mut old = 0;
                let guarded = mem::VirtualProtect(memory.cast(), K64, mem::PAGE_READONLY, &mut old) != 0;
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x44).collect();
                let through = rig.store(buffer, 0, &new).is_ok() && same(memory, &new);
                // The title's view goes; the GPU writes; our view shows it.
                unmapped = mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0;
                let new: Vec<u8> = (0..K64).map(|i| (i as u8) ^ 0x55).collect();
                let stored = rig.store(buffer, 0, &new).is_ok();
                p.section_outlives_views = unmapped && stored && same((ours + K64) as *const u8, &new);
                p.lines.push(format!(
                    "  the GPU reads the title's bytes {}; the CPU reads through the title's view what the GPU wrote {}; the title's view made read-only under the heap {guarded}, \
                     and the GPU writes it all the same {through}; the title's view unmapped under the heap {unmapped}, the GPU's write then shows in our view {}",
                    p.section_reads, p.section_writes, p.section_outlives_views
                ));
            }
        }
        drop(opened);
        if !unmapped && !view.Value.is_null() {
            mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER);
        }
        // The host lets a heap go a moment after its last reference.
        if ours != 0 {
            let _ = (0..500).any(|_| {
                let done = mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: ours as *mut c_void }) != 0;
                if !done {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                done
            });
        }
        windows_sys::Win32::Foundation::CloseHandle(handle);
        // The placeholder was split in two: each half is released.
        mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
        mem::VirtualFree(hole.add(8 * K64).cast(), 0, mem::MEM_RELEASE);
    }
}

/// What opening costs, on `mb` MB each of private memory never touched
/// and of a committed section never touched: the time, the working set,
/// the card's account of the PC's memory shared with it; and how fast the
/// card copies out of such a heap against a shared buffer of today's kind.
unsafe fn cost(p: &mut Probe, rig: &mut Rig, memory: &dyn Fn() -> Option<[u64; 4]>, mb: usize) {
    let bytes = mb << 20;
    let shared = || memory().map_or(0, |m| m[3] >> 20);
    let ms = |speed: Option<f64>| speed.map_or("?".to_owned(), |ms| format!("{ms:.1}"));
    // SAFETY (the whole function): the allocation and the section below.
    unsafe {
        let base = mem::VirtualAlloc(std::ptr::null(), bytes, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
        if !base.is_null() {
            let (set, account, started) = (working_set_mb(), shared(), std::time::Instant::now());
            let opened = open(&rig.device, From::Part(base as usize, bytes));
            let took = started.elapsed().as_secs_f64() * 1000.0;
            let placed = opened.as_ref().ok().and_then(|heap| place(&rig.device, heap, 0, bytes as u64).ok());
            let speed = placed.as_ref().and_then(|buffer| rig.copy_ms(buffer, bytes as u64).ok());
            p.lines.push(format!(
                "cost, {mb} MB of private memory never touched: {}; opened in {took:.1} ms; working set {set} -> {} MB; shared with the card {account} -> {} MB; \
                 the card copies it out in {} ms",
                hr(&opened),
                working_set_mb(),
                shared(),
                ms(speed)
            ));
            drop((placed, opened));
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
        // A reserved section, committed through one view as the title's are, a
        // view of ours of all of it opened by address.
        let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        let handle = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_RESERVE, (bytes as u64 >> 32) as u32, bytes as u32, std::ptr::null());
        if !handle.is_null() {
            let ours = mem::MapViewOfFile(handle, mem::FILE_MAP_WRITE, 0, 0, bytes).Value;
            if !ours.is_null() && !mem::VirtualAlloc(ours, bytes, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null() {
                let (set, account, started) = (working_set_mb(), shared(), std::time::Instant::now());
                let opened = open(&rig.device, From::Part(ours as usize, bytes));
                let took = started.elapsed().as_secs_f64() * 1000.0;
                let (set_opened, account_opened) = (working_set_mb(), shared());
                let placed = opened.as_ref().ok().and_then(|heap| place(&rig.device, heap, 0, bytes as u64).ok());
                let speed = placed.as_ref().and_then(|buffer| rig.copy_ms(buffer, bytes as u64).ok());
                p.lines.push(format!(
                    "cost, {mb} MB of a reserved section's pages, committed and never touched, a view of ours opened by address: {}; opened in {took:.1} ms; \
                     working set {set} -> {set_opened} -> after the card read all of it {} MB; shared with the card {account} -> {account_opened} -> {} MB; \
                     the card copies it out in {} ms",
                    hr(&opened),
                    working_set_mb(),
                    shared(),
                    ms(speed)
                ));
                drop((placed, opened));
            }
            if !ours.is_null() {
                // The host lets a heap go a moment after its last reference.
                let _ = (0..500).any(|_| {
                    let done = mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: ours }) != 0;
                    if !done {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    done
                });
            }
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        // Today's kind of host copy, for the comparison.
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let made = rig.device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &buffer_desc(bytes as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        );
        if let (Ok(()), Some(buffer)) = (made, buffer) {
            let speed = rig.copy_ms(&buffer, bytes as u64).ok();
            p.lines.push(format!("cost, for comparison: the card copies {mb} MB out of a shared buffer of today's kind in {} ms", ms(speed)));
        }
    }
}

// The census: which of the title memory that has host copies today could
// be opened, and by which opening.

/// Counts and bytes by kind, in the order of [`KINDS`].
#[derive(Default, Clone, Copy)]
struct Tally([(u64, u64); 7]);

const KINDS: [&str; 7] = [
    "private, committed whole (a part can be opened)",
    "view memory, one run of a section (one placed buffer: VICTORY_INPLACE_VIEW)",
    "view memory, pages of more than one section",
    "view memory, one section, its pages not in the order of the addresses",
    "view memory with unmapped pages",
    "private but not committed whole, or guarded",
    "other",
];

fn kind_of(at: usize, len: usize, known: &mut Vec<(usize, usize)>) -> usize {
    // (The pages a placement would hold: the census asks for them as it does.)
    let (held, bytes) = held_by(at as u64, len as u64);
    match layout_of(held as usize, bytes as usize) {
        Layout::Run(..) => return 1,
        Layout::CrossesSections => return 2,
        Layout::NotContiguous => return 3,
        Layout::Holes => return 4,
        Layout::Unmapped => {}
    }
    let end = at + len;
    if known.iter().any(|&(from, to)| from <= at && end <= to) {
        return 0;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { mem::VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    if n == 0 {
        return 6;
    }
    let reach = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    if info.Type == mem::MEM_PRIVATE && info.State == mem::MEM_COMMIT && info.Protect == mem::PAGE_READWRITE {
        known.push((info.BaseAddress as usize, reach));
        return if reach >= end { 0 } else { 5 };
    }
    match info.Type {
        mem::MEM_PRIVATE => 5,
        mem::MEM_MAPPED => 4,
        _ => 6,
    }
}

/// The census lines for `spans` (start, bytes, whether a window outside
/// buffers).
fn census_of(spans: &[(u64, u64, bool)]) -> Vec<String> {
    let mut known = Vec::new();
    let (mut buffers, mut windows) = (Tally::default(), Tally::default());
    for &(start, len, window) in spans {
        let kind = kind_of(start as usize, len as usize, &mut known);
        let tally = if window { &mut windows } else { &mut buffers };
        tally.0[kind].0 += 1;
        tally.0[kind].1 += len;
    }
    let mut lines = Vec::new();
    for (name, tally) in [("title buffers", buffers), ("windows outside buffers", windows)] {
        let all = tally.0.iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        lines.push(format!("census, {name}: {} of {} MB", all.0, all.1 >> 20));
        for (kind, &(n, bytes)) in KINDS.iter().zip(&tally.0) {
            if n > 0 {
                lines.push(format!("census,   {kind}: {n} of {} MB", bytes >> 20));
            }
        }
    }
    let v = views();
    let (count, bytes) = (v.views.len(), v.views.values().map(|view| view.0 as u64).sum::<u64>());
    let pages = v.views.values().filter(|view| view.0 == K64).count();
    let big = v.views.values().map(|view| view.0).max().unwrap_or(0);
    lines.push(format!(
        "census, the title's views of physical pages: {count} of {} MB; {pages} of them one 64 KiB page; the longest {} MB",
        bytes >> 20,
        big >> 20
    ));
    for &(_, bytes, committed) in &v.sections {
        lines.push(format!(
            "census, a section of {} MB, {}",
            bytes >> 20,
            if committed { "made with SEC_COMMIT (never opened as a heap itself: see `From`)" } else { "reserved: pages committed as the title maps them; a view of ours of them is what is opened" }
        ));
    }
    lines
}

/// With [`probe_level`] 2: one part of the title's own private memory
/// (the start of the biggest such title buffer, 4 MiB at most) is opened
/// for a moment, a buffer placed, 64 KiB read by the GPU and compared
/// with what the CPU reads there (the title may be writing it meanwhile:
/// the count of equal bytes is given), and all of it released. While the
/// heap stands (milliseconds) a `VirtualFree` of the title's on those
/// pages would fail.
fn real_part(spans: &[(u64, u64, bool)]) -> Vec<String> {
    let Some(host) = crate::host::host() else {
        return Vec::new();
    };
    let mut known = Vec::new();
    let found = spans
        .iter()
        .filter(|s| !s.2 && s.1 >= 2 * K64 as u64)
        .filter(|s| kind_of(s.0 as usize, s.1 as usize, &mut known) == 0)
        .max_by_key(|s| s.1);
    let Some(&(start, len, _)) = found else {
        return vec!["the title's memory: no title buffer in private, committed memory to try".to_owned()];
    };
    let at = (start as usize).next_multiple_of(K64);
    let bytes = ((start + len) as usize).saturating_sub(at).min(4 << 20) & !(K64 - 1);
    if bytes == 0 || !private_whole(at, bytes) {
        return vec!["the title's memory: the buffer found holds no whole 64 KiB page that is still committed".to_owned()];
    }
    let mut lines = Vec::new();
    let (set, started) = (working_set_mb(), std::time::Instant::now());
    let opened = open(&host.device, From::Part(at, bytes));
    lines.push(format!(
        "the title's memory, {} KiB at {at:#x} (of the title buffer {start:#x}+{len:#x}): {}; in {:.1} ms; working set {set} -> {} MB",
        bytes >> 10,
        hr(&opened),
        started.elapsed().as_secs_f64() * 1000.0,
        working_set_mb()
    ));
    if let Ok(heap) = &opened {
        let placed = place(&host.device, heap, 0, bytes as u64);
        lines.push(format!("  a buffer placed over it: {}", hr(&placed)));
        if let (Ok(buffer), Ok(mut rig)) = (&placed, Rig::new(&host.device)) {
            let mut before = vec![0u8; K64];
            crate::host::copy_mapped(before.as_mut_ptr(), at as *const u8, K64, false);
            let got = rig.fetch(buffer, 0, K64);
            let mut after = vec![0u8; K64];
            crate::host::copy_mapped(after.as_mut_ptr(), at as *const u8, K64, false);
            match got {
                Ok(got) => {
                    let equal = (0..K64).filter(|&i| got[i] == before[i] || got[i] == after[i]).count();
                    let zeros = got.iter().filter(|&&b| b == 0).count();
                    lines.push(format!(
                        "  the GPU read 64 KiB of the title's own bytes: {equal} of {K64} equal to what the CPU read just before or just after ({zeros} of them zero)"
                    ));
                }
                Err(e) => lines.push(format!("  the GPU's read failed: {e}")),
            }
        }
    }
    lines
}

/// Called once a second by the thread that submits, before a submission
/// (`host::sweep`): with [`probe_level`], the probe at the first call, the
/// census (on a thread of its own: it asks Windows about every copy) 30
/// and 150 seconds later.
pub(crate) fn tick() {
    if view_level() > 0 {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| {
            tracing::info!(
                "VICTORY_INPLACE_VIEW={}: {} of the page pool's view memory that are one run of one section are placed over a view of ours of their pages (a host heap opened by address, \
                 no host copy); the pages are locked into the PC's memory while the heap stands, up to {} MB (VICTORY_INPLACE_MB); nothing is placed while submissions are in the air{}",
                view_level(),
                if view_level() > 1 { "windows outside buffers and title buffers" } else { "windows outside buffers" },
                most() >> 20,
                if crate::host::late() { " (they are: nothing will be placed with this setting)" } else { "" }
            );
        });
    }
    retry_unmaps();
    if level() > 0 || view_level() > 0 {
        say();
    }
    if probe_level() == 0 {
        return;
    }
    static STARTED: AtomicU64 = AtomicU64::new(0);
    static DONE: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms().max(1);
    let started = match STARTED.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => {
            let Some(host) = crate::host::host() else {
                return;
            };
            let mb = std::env::var("VICTORY_INPLACE_PROBE_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64usize);
            let took = std::time::Instant::now();
            let probe = probe(&host.device, &|| host.video_memory(), mb.min(1024));
            for line in &probe.lines {
                tracing::info!("in place probe: {line}");
            }
            tracing::info!("in place probe: took {:.0} ms", took.elapsed().as_secs_f64() * 1000.0);
            now
        }
        Err(started) => started,
    };
    let due = match DONE.load(Ordering::Relaxed) {
        0 => now >= started + 30_000,
        1 => now >= started + 150_000,
        _ => false,
    };
    if due {
        let which = DONE.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let spans = crate::shadow::spans();
            for line in census_of(&spans) {
                tracing::info!("in place {line}");
            }
            if which == 0 && probe_level() >= 2 {
                for line in real_part(&spans) {
                    tracing::info!("in place probe: {line}");
                }
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Views as the runtime tells them: a range inside one view, or over
    /// views that continue each other in one section, is one run; over
    /// views from elsewhere it is scattered; over a gap it has holes.
    #[test]
    fn the_views_say_how_much_of_a_range_is_there() {
        const K64: usize = 64 << 10;
        // Addresses nothing has: only the record is asked.
        let at = 0x7ff1_0000_0000_usize;
        for (block, blocks) in [(0, 1), (1, 1), (4, 2)] {
            super::title_memory_view(at + block * K64, blocks * K64, 7, 0);
        }
        let shown = |from: usize, len: usize| super::shown_bytes(at + from, len);
        assert_eq!(shown(0, 8 * K64), Some(4 * K64 as u64));
        assert_eq!(shown(100, K64), Some(K64 as u64));
        assert_eq!(shown(K64 + 100, 2 * K64), Some(K64 as u64 - 100));
        assert_eq!(shown(5 * K64 + 1, 10), Some(10));
        assert_eq!(shown(2 * K64, 2 * K64), None);
        assert_eq!(shown(6 * K64, 2 * K64), None);
        // The same as runs: views that touch are one, cut to the range.
        let runs = |from: usize, len: usize| super::shown_runs(at + from, len);
        assert_eq!(runs(0, 8 * K64), vec![(at, 2 * K64), (at + 4 * K64, 2 * K64)]);
        assert_eq!(runs(100, K64), vec![(at + 100, K64)]);
        assert_eq!(runs(5 * K64 + 1, 10), vec![(at + 5 * K64 + 1, 10)]);
        assert_eq!(runs(2 * K64, 2 * K64), vec![]);
        super::views_gone(at + K64, K64);
        assert_eq!(shown(0, 2 * K64), Some(K64 as u64));
        assert_eq!(runs(0, 2 * K64), vec![(at, K64)]);
        super::views_gone(at, 8 * K64);
        assert_eq!(shown(0, 8 * K64), None);
    }

    #[test]
    fn views_say_what_one_placed_buffer_could_show() {
        let mut views = BTreeMap::new();
        let at = 0x7_0000_0000usize;
        views.insert(at, (4 * K64, 9, 16 * K64 as u64));
        // Continues the first in the section.
        views.insert(at + 4 * K64, (2 * K64, 9, 20 * K64 as u64));
        // Follows in address, from elsewhere in the section.
        views.insert(at + 6 * K64, (K64, 9, 3 * K64 as u64));
        // After a gap of one page.
        views.insert(at + 8 * K64, (K64, 9, 4 * K64 as u64));
        assert_eq!(cover_in(&views, at + K64, 2 * K64), Cover::Run(9, 17 * K64 as u64));
        assert_eq!(cover_in(&views, at + K64, 5 * K64), Cover::Run(9, 17 * K64 as u64));
        assert_eq!(cover_in(&views, at, 7 * K64), Cover::Scattered);
        assert_eq!(cover_in(&views, at + 6 * K64, 3 * K64), Cover::Holes);
        assert_eq!(cover_in(&views, at + 7 * K64, K64), Cover::None);
        assert_eq!(cover_in(&views, at - K64, 2 * K64), Cover::None);
    }

    /// The stretch around a run: views on both sides that follow in memory
    /// and in the section, up to a view from elsewhere or a gap.
    #[test]
    fn a_stretch_is_the_views_around_a_run_that_follow_in_the_section() {
        let mut views = BTreeMap::new();
        let at = 0x7_2000_0000usize;
        // From elsewhere in the section, just below.
        views.insert(at - K64, (K64, 9, 40 * K64 as u64));
        for (k, n) in [(0usize, 2usize), (2, 3), (5, 1)] {
            views.insert(at + k * K64, (n * K64, 9, ((10 + k) * K64) as u64));
        }
        // Next in memory, of another section; then a gap.
        views.insert(at + 6 * K64, (K64, 8, 16 * K64 as u64));
        views.insert(at + 8 * K64, (K64, 9, 18 * K64 as u64));
        let whole = Some((at, 6 * K64, 9, 10 * K64 as u64));
        assert_eq!(stretch_in(&views, at + 3 * K64 + 5, 10), whole);
        assert_eq!(stretch_in(&views, at, 6 * K64), whole);
        assert_eq!(stretch_in(&views, at + 5 * K64, 2 * K64), None, "into the other section");
        assert_eq!(stretch_in(&views, at + 6 * K64, K64), Some((at + 6 * K64, K64, 8, 16 * K64 as u64)));
        assert_eq!(stretch_in(&views, at + 7 * K64, K64), None, "the gap");
    }

    /// What the runtime forgets when memory is mapped anew.
    #[test]
    fn remapped_memory_forgets_its_views() {
        let at = 0x7_4000_0000usize;
        title_memory_view(at, 4 * K64, 77, 0);
        title_memory_view(at + 4 * K64, K64, 77, 4 * K64 as u64);
        assert_eq!(cover(at, 5 * K64), Cover::Run(77, 0));
        // One page inside the first view goes: the whole view is forgotten
        // (the runtime maps and tells again what stays of it).
        views_gone(at + K64, K64);
        assert_eq!(cover(at, K64), Cover::None);
        assert_eq!(cover(at + 4 * K64, K64), Cover::Run(77, 4 * K64 as u64));
        views_gone(at + 4 * K64, K64);
        assert_eq!(cover(at + 4 * K64, K64), Cover::None);
    }

    /// What `crate::alias_rt` asks of the views: for each page of a range, the
    /// section, the page's number in it and how many addresses show it.
    #[test]
    fn the_pages_a_target_stands_on_are_told_with_where_else_they_are_shown() {
        let (one, two) = (0x7_6000_0000usize, 0x7_6100_0000usize);
        title_memory_section(9101, 64 * K64 as u64, true);
        // Four pages of the section (from page 8) at the first address; the first
        // two of them again at the second address.
        title_memory_view(one, 4 * K64, 9101, 8 * K64 as u64);
        title_memory_view(two, 2 * K64, 9101, 8 * K64 as u64);
        let facts = alias_pages(one, 4 * K64);
        let seen: Vec<Option<(usize, u32, usize)>> = facts.iter().map(|f| f.map(|f| (f.section, f.page, f.shown))).collect();
        assert_eq!(seen, vec![Some((9101, 8, 2)), Some((9101, 9, 2)), Some((9101, 10, 1)), Some((9101, 11, 1))]);
        assert_eq!(facts[0].map(|f| f.section_bytes), Some(64 * K64 as u64));
        // A part of a page is a page; an address nothing shows has no page.
        assert_eq!(alias_pages(one + K64 + 100, 10).len(), 1);
        assert_eq!(alias_pages(one + K64 + 100, 10)[0].map(|f| f.page), Some(9));
        let beyond = alias_pages(one + 3 * K64, 3 * K64);
        assert_eq!(beyond.iter().map(Option::is_some).collect::<Vec<_>>(), vec![true, false, false]);
        // Remapped memory shows nothing of what it showed.
        views_gone(two, 2 * K64);
        assert_eq!(alias_pages(one, 4 * K64)[0].map(|f| f.shown), Some(1));
        assert_eq!(alias_pages(two, K64), vec![None]);
        views_gone(one, 4 * K64);
    }

    /// Pages the title frees reach the chunks by section: nothing happens to
    /// sections no target stands on, with the switch off or on.
    #[test]
    fn freed_pages_and_gone_sections_are_noticed_without_targets() {
        title_memory_pages_freed(&[(9102, 3), (9102, 4), (9103, 0)]);
        title_memory_section_gone(9102);
        title_memory_section(9103, 8 * K64 as u64, true);
        title_memory_section_gone(9103);
    }

    /// Only private memory committed whole, read-write, is taken for a part.
    #[test]
    fn only_private_memory_committed_whole_is_a_part() {
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE, mem::PAGE_NOACCESS).cast::<u8>();
            assert!(!base.is_null());
            assert!(!private_whole(base as usize, K64), "reserved only");
            mem::VirtualAlloc(base.cast(), 4 * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE);
            assert!(private_whole(base as usize, 4 * K64));
            assert!(private_whole(base as usize + K64, 2 * K64));
            assert!(!private_whole(base as usize, 5 * K64), "reaches into the reserved half");
            let mut old = 0;
            mem::VirtualProtect(base.cast(), K64, mem::PAGE_READONLY, &mut old);
            assert!(!private_whole(base as usize, 2 * K64), "a guarded page");
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
    }

    pub(crate) fn warp() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::*;
        // SAFETY: plain DXGI queries and device creation on the software
        // adapter; a card is never opened.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter = factory.EnumWarpAdapter().ok()?;
            let desc = adapter.cast::<IDXGIAdapter1>().ok()?.GetDesc1().ok()?;
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                return None;
            }
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            device
        }
    }

    /// The probe, whole, on the software adapter: the same calls the card
    /// gets. The runtime's and the kernel's rules hold there; the card's
    /// driver is what a run with `VICTORY_INPLACE_PROBE=1` adds.
    #[test]
    fn warp_probe_opens_title_like_memory_and_the_gpu_sees_its_bytes() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = warp() else { return };
        if device.cast::<ID3D12Device13>().is_err() {
            eprintln!("no ID3D12Device13 here: parts of an allocation cannot be opened");
            return;
        }
        let probe = probe(&device, &|| None, 4);
        for line in &probe.lines {
            eprintln!("in place probe: {line}");
        }
        assert!(probe.part_reads, "the GPU reads private memory in place");
        assert!(probe.part_writes, "GPU writes land in private memory");
        assert!(probe.section_reserved_ok, "a view of ours of a reserved section's committed pages is opened");
        assert!(probe.section_reads && probe.section_writes, "the pool's pages in place");
        assert!(probe.section_outlives_views, "the heap does not depend on the title's views");
    }

    /// Stage 1's own call on the software adapter: a title buffer that
    /// begins and ends off the 64 KiB lines is placed over its pages, the
    /// GPU reads the buffer's bytes at the offset the views use, and its
    /// write lands at the title's address. Memory that is not committed
    /// whole is turned down without asking the host.
    #[test]
    fn warp_a_title_buffer_in_place_shows_its_bytes_at_its_offset() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = warp() else { return };
        if device.cast::<ID3D12Device13>().is_err() {
            return;
        }
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE | mem::MEM_COMMIT | MEM_WRITE_WATCH, mem::PAGE_READWRITE).cast::<u8>();
            let (start, len) = (base as u64 + K64 as u64 + 0x1230, 2 * K64 as u64 + 5);
            let placed = place_part(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x1230);
            assert_eq!(placed.gpu, placed.buffer.GetGPUVirtualAddress() + 0x1230);
            assert_eq!(placed.buffer.GetDesc().Width, 3 * K64 as u64, "the pages that hold the buffer");
            let mut rig = Rig::new(&device).unwrap();
            fill(start as *mut u8, len as usize, 7);
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(same(start as *const u8, &got), "the GPU reads the title buffer's bytes");
            rig.store(&placed.buffer, placed.bias + 16, &[0xa5; 64]).unwrap();
            assert!(same((start + 16) as *const u8, &[0xa5; 64]), "the GPU's write is at the title's address");
            drop(placed);
            // Half of it decommitted: turned down, the host not asked.
            // The heap lets go of the pages a moment after its last
            // reference, if the adapter is busy with other tests' work.
            let gone = (0..500).any(|_| {
                let done = mem::VirtualFree(base.add(2 * K64).cast(), K64, mem::MEM_DECOMMIT) != 0;
                if !done {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                done
            });
            assert!(gone, "the heap keeps the pages");
            assert!(matches!(place_part(&device, start, len), Err(None)));
            mem::VirtualFree(base.cast(), 0, mem::MEM_RELEASE);
        }
    }

    /// How a range lies in the sections, for a buffer placed in a section's
    /// heap: one run of one section, or why not.
    #[test]
    fn a_range_is_one_run_of_one_section_or_it_says_why_not() {
        let mut views = BTreeMap::new();
        let at = 0x7_1000_0000usize;
        // Pages 10..16 of section 9, in two views that follow each other.
        views.insert(at, (4 * K64, 9, 10 * K64 as u64));
        views.insert(at + 4 * K64, (2 * K64, 9, 14 * K64 as u64));
        // Next in memory, but from another section.
        views.insert(at + 6 * K64, (K64, 8, 16 * K64 as u64));
        // Next, the same section but not the page after.
        views.insert(at + 7 * K64, (K64, 8, 30 * K64 as u64));
        // A gap of one page, then pages that do follow.
        views.insert(at + 9 * K64, (K64, 8, 31 * K64 as u64));
        views.insert(at + 10 * K64, (K64, 8, 32 * K64 as u64));
        // Two views of one section a page apart in memory, out of order in it.
        views.insert(at + 20 * K64, (K64, 7, 5 * K64 as u64));
        views.insert(at + 21 * K64, (K64, 7, 3 * K64 as u64));
        let layout = |from: usize, len: usize| layout_in(&views, at + from, len);
        assert_eq!(layout(0, 6 * K64), Layout::Run(9, 10 * K64 as u64));
        assert_eq!(layout(K64, 100), Layout::Run(9, 11 * K64 as u64));
        assert_eq!(layout(K64 + 7, 100), Layout::Run(9, 11 * K64 as u64 + 7), "the offset of the first byte, not of its page");
        assert_eq!(layout(3 * K64, 2 * K64), Layout::Run(9, 13 * K64 as u64), "across the two views");
        assert_eq!(layout(5 * K64, 2 * K64), Layout::CrossesSections);
        assert_eq!(layout(6 * K64, 2 * K64), Layout::NotContiguous, "one section, the pages not in order");
        assert_eq!(layout(6 * K64, 3 * K64), Layout::Holes, "the gap decides before the pages do");
        assert_eq!(layout(9 * K64, 2 * K64), Layout::Run(8, 31 * K64 as u64));
        assert_eq!(layout(20 * K64, 2 * K64), Layout::NotContiguous);
        assert_eq!(layout(11 * K64, K64), Layout::Unmapped);
        assert_eq!(layout(0, 7 * K64 + 1), Layout::CrossesSections);
        assert_eq!(layout(0, 0), Layout::Run(9, 10 * K64 as u64), "an ask of nothing is one byte");
        // What a placement turns down, and what it gives to the section.
        assert_eq!(turned_down(Layout::Run(9, 5)), Ok((9, 5)));
        assert_eq!(turned_down(Layout::Holes), Err(Turned::Holes));
        assert_eq!(turned_down(Layout::CrossesSections), Err(Turned::Crosses));
        assert_eq!(turned_down(Layout::NotContiguous), Err(Turned::NotContiguous));
        assert_eq!(turned_down(Layout::Unmapped), Err(Turned::Unmapped));
    }

    /// What the switch asks for, and how a title buffer is cut to the pages
    /// that hold it.
    #[test]
    fn the_view_switch_levels_and_the_pages_that_hold_a_range() {
        assert!(!view_wanted(0, true) && !view_wanted(0, false));
        assert!(view_wanted(1, true) && !view_wanted(1, false));
        assert!(view_wanted(2, true) && view_wanted(2, false));
        assert_eq!(held_by(0x40_0000, 0x40_0000), (0x40_0000, 0x40_0000));
        assert_eq!(held_by(0x40_1230, 2 * K64 as u64 + 5), (0x40_0000, 3 * K64 as u64));
        assert_eq!(held_by(0x40_ffff, 1), (0x40_0000, K64 as u64));
        assert_eq!(held_by(0x40_ffff, 2), (0x40_0000, 2 * K64 as u64));
        assert_eq!(held_by(0x40_0000, 0), (0x40_0000, K64 as u64), "an ask of nothing is one byte");
    }

    /// Opening locks the pages of the placed range into the PC's memory (the
    /// card's driver does that, measured, whole and also for pages nothing
    /// wrote), so the cap counts the pages of what is placed.
    #[test]
    fn the_cap_counts_the_pages_a_placement_locks() {
        const MB: u64 = 1 << 20;
        assert!(within_cap(0, 4 * MB, 4096 * MB));
        assert!(within_cap(4000 * MB, 96 * MB, 4096 * MB), "exactly the cap");
        assert!(!within_cap(4000 * MB, 97 * MB, 4096 * MB));
        assert!(!within_cap(u64::MAX - 1, 5, u64::MAX), "no overflow");
    }

    /// The call that leaks the section's commit on the card is not one the
    /// code can make: a heap is opened on an address, nothing else.
    #[test]
    fn a_heap_is_opened_on_an_address_never_on_a_sections_handle() {
        let call = ["OpenExisting", "HeapFromFile", "Mapping("].concat();
        for (file, source) in [("inplace.rs", include_str!("inplace.rs")), ("port.rs", include_str!("port.rs")), ("host.rs", include_str!("host.rs"))] {
            assert_eq!(source.matches(&call).count(), 0, "{file} calls it (the comments say why in words)");
        }
    }

    /// Pages of a reserved section the title maps and commits as `xmem` does
    /// (views of one page, in the order of the title's GPU mappings), a heap
    /// opened on a view of ours of the pages a placement holds, a buffer placed
    /// in it: the card reads the title's bytes and its writes land there; pages
    /// that are not one run of one section, are missing, or are not committed
    /// are turned down; our views go once the heaps do. On the software adapter:
    /// the rules are the runtime's and the kernel's; the card's driver is what
    /// `examples/section_probe.rs` and a run measure.
    #[test]
    fn warp_a_buffer_is_placed_over_a_view_of_ours_of_the_pages_it_holds() {
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = warp() else { return };
        if device.cast::<ID3D12Device13>().is_err() {
            return;
        }
        // SAFETY (the whole test): the section, placeholder and views made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let invalid = windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
            let section = mem::CreateFileMappingW(invalid, std::ptr::null(), mem::PAGE_READWRITE | mem::SEC_RESERVE, 0, (16 * K64) as u32, std::ptr::null());
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K64, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // The title's views, one page each as its GPU mappings make them:
            // title pages 0..3 show the section's pages 3, 4, 5, page 3 its page
            // 12, pages 4 and 5 its pages 4 and 5 again, page 6 a page nobody
            // committed, and page 7 nothing.
            for k in 0..8 {
                mem::VirtualFree(hole.add(k * K64).cast(), K64, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            }
            title_memory_section(section as usize, (16 * K64) as u64, false);
            let map = |at: usize, page: usize, commit: bool| {
                let v = mem::MapViewOfFile3(section, process, hole.add(at * K64).cast(), (page * K64) as u64, K64, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!v.Value.is_null(), "{}", std::io::Error::last_os_error());
                if commit {
                    assert!(!mem::VirtualAlloc(v.Value, K64, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                }
                title_memory_view(v.Value as usize, K64, section as usize, (page * K64) as u64);
                v
            };
            let views = [map(0, 3, true), map(1, 4, true), map(2, 5, true), map(3, 12, true), map(4, 4, true), map(5, 5, true), map(6, 14, false)];
            let base = hole as u64;
            let (start, len) = (base + 0x40, 3 * K64 as u64 - 0x80);
            let placed = place_view_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert!(placed.keep.is_some());
            assert_eq!(placed.bias, 0x40);
            assert_eq!(placed.buffer.GetDesc().Width, 3 * K64 as u64, "the pages that hold it");
            assert_eq!(placed.heap.GetDesc().SizeInBytes, 3 * K64 as u64, "the heap is those pages, not the section");
            let mut rig = Rig::new(&device).unwrap();
            fill(start as *mut u8, len as usize, 5);
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(same(start as *const u8, &got), "the card reads the title's bytes");
            rig.store(&placed.buffer, placed.bias + K64 as u64 + 100, &[0x6b; 300]).unwrap();
            assert!(same((start + K64 as u64 + 100) as *const u8, &[0x6b; 300]), "the card's write is at the title's address");
            // The section's page 4 is title pages 1 and 4: the same bytes.
            assert!(same((base + 4 * K64 as u64 + 0x40 + 100) as *const u8, &[0x6b; 300]), "and at its other address");
            // Pages 4 and 5 of the title, the section's 4 and 5: a second buffer, a heap of its own.
            let second = place_view_in(&device, base + 4 * K64 as u64, K64 as u64 + 7).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(second.buffer.GetDesc().Width, 2 * K64 as u64);
            // Pages that do not follow each other in the section, a missing page,
            // an uncommitted one, and nothing.
            assert!(matches!(place_view_in(&device, base + 2 * K64 as u64, 2 * K64 as u64), Err(Turned::NotContiguous)));
            assert!(matches!(place_view_in(&device, base + 6 * K64 as u64, 2 * K64 as u64), Err(Turned::Holes)));
            assert!(matches!(place_view_in(&device, base + 6 * K64 as u64, K64 as u64), Err(Turned::Uncommitted)));
            assert!(matches!(place_view_in(&device, base + 7 * K64 as u64, K64 as u64), Err(Turned::Unmapped)));
            // The title unmaps a page and maps another there: the registry
            // forgets the view (the runtime lets go what is placed over it,
            // `title_memory_freeing`); ours goes on showing the old pages.
            views_gone(base as usize, K64);
            assert!(matches!(place_view_in(&device, base, K64 as u64), Err(Turned::Unmapped)));
            drop((placed, second));
            // The host lets the heaps go a moment after the last reference;
            // our views go with them.
            let waited = (0..500).any(|_| {
                retry_unmaps();
                let done = VIEW[V_WAITING].load(Ordering::Relaxed) == 0;
                if !done {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                done
            });
            assert!(waited, "our views of the pages are unmapped once the heaps are gone");
            title_memory_section_gone(section as usize);
            views_gone(base as usize, 8 * K64);
            for v in views {
                mem::UnmapViewOfFile2(process, v, mem::MEM_PRESERVE_PLACEHOLDER);
            }
            for k in 0..8 {
                mem::VirtualFree(hole.add(k * K64).cast(), 0, mem::MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// The census names each kind of memory.
    #[test]
    fn census_tells_private_memory_from_views() {
        // SAFETY: an allocation of the test's own.
        unsafe {
            let base = mem::VirtualAlloc(std::ptr::null(), 8 * K64, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as u64;
            let view = 0x7_8000_0000u64;
            title_memory_view(view as usize, 2 * K64, 5, 0);
            title_memory_view(view as usize + 2 * K64, K64, 5, 9 * K64 as u64);
            let lines = census_of(&[(base, 2 * K64 as u64, false), (base + 4 * K64 as u64, K64 as u64, true), (view, K64 as u64, true), (view, 3 * K64 as u64, false)]);
            let text = lines.join("\n");
            assert!(text.contains("census, title buffers: 2 of"), "{text}");
            assert!(text.contains("census,   private, committed whole (a part can be opened): 1 of"), "{text}");
            assert!(text.contains("census,   view memory, one section, its pages not in the order of the addresses: 1 of"), "{text}");
            assert!(text.contains("census,   view memory, one run of a section (one placed buffer: VICTORY_INPLACE_VIEW): 1 of"), "{text}");
            views_gone(view as usize, 3 * K64);
            mem::VirtualFree(base as *mut c_void, 0, mem::MEM_RELEASE);
        }
    }
}
