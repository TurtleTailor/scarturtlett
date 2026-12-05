//! What holds the process's memory, said in the log every five seconds, in
//! every build.
//!
//! Ported from the NVIDIA fork's `procmem.rs` (see `PORTS.md`), with the
//! parts this tree can say that the fork's line lacks.
//!
//! `copystat`'s memory lines (diagnostics builds) sort the process's memory
//! by what the layer's own counters say. This looks at the address space
//! itself (a walk with `VirtualQuery`) and splits the committed pages by
//! what they are:
//!
//! - private pages and pages of sections at console addresses (below 1 TiB:
//!   the title's own heaps and its page views, as `copystat`'s memory map
//!   takes them);
//! - private and mapped pages at host addresses (the layer's heap, thread
//!   stacks, the card's driver, our mapped files, DirectStorage's views);
//! - images (the title's executable, its libraries, the system's).
//!
//! Beside them the counters of what the layer holds in its own memory that
//! need no lock to read (translated shaders, shader containers, the pipeline
//! library's file, host copies of title memory, texture staging, upload
//! buffers held by lists, `XMemAlloc` blocks), which only the code that makes
//! them can say.
//!
//! The line is `process memory:`. What the system counts as private and the
//! census does not find as private pages at console addresses or in our
//! counters (shaders, host copies of title memory, `XMem` blocks, the window
//! mirror's heaps, upload buffers) is "unnamed" there; the title's mapped
//! views are not private bytes and are not counted against them. It also says
//! how many host lists are alive, in every build. The process heaps' retained
//! free blocks can be asked for with
//! `VICTORY_PROCESS_HEAPS=1` (it walks the process heaps, which takes their
//! locks: off by default). The walk runs on a thread of its own, started by
//! the frame-rate line's five-second part, so a slow one holds up no frame
//! and is not doubled; `VICTORY_PROCESS_MEMORY=0` leaves the lines out (and
//! the tracking they need).
//!
//! The second line, `shared memory:`, is this tree's own. It gives the
//! system's account of the card's own memory and of the PC's memory shared
//! with the card (`QueryVideoMemoryInfo`, local and non-local groups), and
//! against the second what the layer knows it put there, alive, by kind:
//! upload buffers, read-back buffers, buffers in system memory the card
//! reads and writes (custom heap in the pool of the PC's memory), the card
//! copies of title buffers that lie in the PC's memory, and textures placed
//! in the PC's memory (`VICTORY_TEXTURES_IN_PC=1`). Buffers are counted by a
//! small object each carries as private data, which counts it down when the
//! system lets the buffer go ([`tracked`]); nothing is walked or locked to
//! read the counts. It also says how many render-target, depth and
//! unordered-access textures are committed and their bytes (what a port of
//! render-target aliasing would have to gain from).
//!
//! `host: memory now:` ([`memory_now`]) is the fork's short line, once a
//! second, from the sweep.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Console addresses lie below this; everything the host allocates, above.
const HOST: usize = 1 << 40;
/// The regions at host addresses named in the line, largest first.
const BIGGEST: usize = 4;

/// Blocks of the title's general allocator that are alive (`XMemAlloc`
/// without a hook of the title's own: the layer's heap), and their bytes.
static HEAP_BLOCKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Physical-memory sections made (`XMemAllocatePhysicalPages`), and the
/// bytes they reserve; their committed part is in the census.
static SECTIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An `XMemAlloc` block of `size` bytes was made (`made`) or freed.
pub fn heap_block(size: usize, made: bool) {
    if made {
        HEAP_BLOCKS[0].fetch_add(1, Relaxed);
        HEAP_BLOCKS[1].fetch_add(size as u64, Relaxed);
    } else {
        HEAP_BLOCKS[0].fetch_sub(1, Relaxed);
        HEAP_BLOCKS[1].fetch_sub(size as u64, Relaxed);
    }
}

/// A section of physical pages of `bytes` bytes was made.
pub fn section_made(bytes: u64) {
    SECTIONS[0].fetch_add(1, Relaxed);
    SECTIONS[1].fetch_add(bytes, Relaxed);
}

/// What a committed region of the address space is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Private,
    Mapped,
    Image,
}

/// A committed region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) base: usize,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
}

/// The committed bytes of the address space by owner.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    pub(crate) regions: u64,
    /// Private pages at console addresses, and at host addresses.
    pub(crate) private: [u64; 2],
    /// Pages of sections (or files) at console addresses, and at host ones.
    pub(crate) mapped: [u64; 2],
    pub(crate) image: u64,
    /// The largest regions at host addresses: address, bytes, kind.
    pub(crate) biggest: Vec<(usize, u64, Kind)>,
}

/// Sorts committed `regions` by owner; `in_title` says whether an address
/// is the title's (a console address).
pub(crate) fn tally(regions: impl IntoIterator<Item = Region>, in_title: impl Fn(usize) -> bool) -> Census {
    let mut c = Census::default();
    for r in regions {
        c.regions += 1;
        let title = r.kind != Kind::Image && in_title(r.base);
        match (r.kind, title) {
            (Kind::Private, true) => c.private[0] += r.size,
            (Kind::Private, false) => c.private[1] += r.size,
            (Kind::Mapped, true) => c.mapped[0] += r.size,
            (Kind::Mapped, false) => c.mapped[1] += r.size,
            (Kind::Image, _) => c.image += r.size,
        }
        if !title && r.kind != Kind::Image {
            let at = c.biggest.partition_point(|&(_, b, _)| b >= r.size);
            if at < BIGGEST {
                c.biggest.insert(at, (r.base, r.size, r.kind));
                c.biggest.truncate(BIGGEST);
            }
        }
    }
    c
}

/// The committed regions of this process, by a walk over the address space.
fn committed_regions() -> Vec<Region> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        // SAFETY: plain data the call fills in; it reads the address space's
        // bookkeeping, not the memory at `at`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let read = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if read == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State == MEM_COMMIT {
            let kind = match info.Type {
                MEM_PRIVATE => Some(Kind::Private),
                MEM_MAPPED => Some(Kind::Mapped),
                MEM_IMAGE => Some(Kind::Image),
                _ => None,
            };
            if let Some(kind) = kind {
                out.push(Region { base: info.BaseAddress as usize, size: info.RegionSize as u64, kind });
            }
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
pub(crate) fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The PC's memory in bytes: physical memory free, and what is left to
/// commit.
pub(crate) fn system_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullAvailPageFile)
}

/// What the process heaps hold: bytes allocated and bytes committed
/// (the difference is free but kept), and how many heaps.
fn heaps() -> (u64, u64, usize) {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HEAP_SUMMARY, HeapSummary};
    // SAFETY: plain queries; the handle array is sized by the first call
    // (and some room for heaps made since).
    unsafe {
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        let (mut allocated, mut committed) = (0u64, 0u64);
        for &h in &handles[..n] {
            let mut s: HEAP_SUMMARY = std::mem::zeroed();
            s.cb = size_of::<HEAP_SUMMARY>() as u32;
            if HeapSummary(h, 0, &mut s) != 0 {
                allocated += s.cbAllocated as u64;
                committed += s.cbCommitted as u64;
            }
        }
        (allocated, committed, n)
    }
}

/// Whether the lines are made (`VICTORY_PROCESS_MEMORY=0`: not).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PROCESS_MEMORY").is_none_or(|v| v != "0"))
}

fn mb(bytes: u64) -> u64 {
    bytes >> 20
}

// What the layer holds, by the layer's own counters, and the line that says it.

/// Everything the `process memory:` line says, taken at one moment.
#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    /// What the system counts as private, and as in physical memory.
    pub(crate) private: u64,
    pub(crate) working: u64,
    pub(crate) census: Census,
    /// How long the walk took.
    pub(crate) walked_ms: u128,
    /// The PC's physical memory free.
    pub(crate) free: u64,
    /// `crate::pipeline::kept()`: shader containers and their bytes,
    /// translations and their bytes, the pipeline library's file, its last
    /// save and the bytes let go from memory.
    pub(crate) kept: [u64; 7],
    /// Host copies of title memory alive, and the bytes they copy.
    pub(crate) copies: [u64; 2],
    /// Bytes of texture staging alive.
    pub(crate) staging: u64,
    /// Upload buffers held by lists: count and bytes.
    pub(crate) lists_held: [u64; 2],
    /// `XMemAlloc` blocks of the layer's heap: count and bytes.
    pub(crate) heap: [u64; 2],
    /// Sections of physical pages made and the bytes they reserve.
    pub(crate) sections: [u64; 2],
    /// The bytes of the window mirror's heaps (`crate::window_mirror`): in the
    /// process's commit as the host copies they replace are.
    pub(crate) mirror: u64,
    /// The bytes of all upload buffers alive (list scratch, the lists' other
    /// buffers, texture staging): the upload heap is in the process's private
    /// bytes (`an_upload_buffer_is_in_the_private_bytes`).
    pub(crate) upload: u64,
    /// Host lists alive (`crate::host::ALIVE`).
    pub(crate) host_lists: u64,
    /// What the process heaps hold, if asked for: bytes in blocks, bytes
    /// committed, how many heaps.
    pub(crate) heaps: Option<(u64, u64, usize)>,
}

/// The `process memory:` line's text.
pub(crate) fn process_line(s: &Snapshot) -> String {
    let c = &s.census;
    let [shaders, shader_bytes, translated, translated_bytes, library, saved, trimmed] = s.kept;
    // The pipeline library's file is mapped: file pages, not commit.
    let mapped_other = c.mapped[1].saturating_sub(library);
    // Ours, in the process's own commit: the host copies of title memory, the
    // window mirror's heaps and the upload buffers (texture staging and the
    // lists' scratch are among them) are system memory the card's driver
    // gives the process, and it is in the private bytes (an upload buffer of
    // 128 MB grew them by 128 MB: `an_upload_buffer_is_in_the_private_bytes`).
    let ours = shader_bytes + translated_bytes + s.copies[1] + s.heap[1] + s.mirror + s.upload;
    // What explains the private bytes: private pages at console addresses and
    // what is ours. The title's mapped views (sections of physical pages) are
    // not private bytes, and explain none of them.
    let found = c.private[0] + ours;
    let seen = c.private[0] + c.private[1] + c.mapped[0] + mapped_other;
    let heaps = match s.heaps {
        Some((allocated, committed, n)) => format!(
            "; the process's {n} heaps hold {} MB in blocks and {} MB committed ({} MB free but kept)",
            mb(allocated),
            mb(committed),
            mb(committed.saturating_sub(allocated))
        ),
        None => String::new(),
    };
    let biggest: Vec<String> = c
        .biggest
        .iter()
        .map(|&(at, b, k)| format!("{at:#x} {} MB {}", mb(b), if k == Kind::Private { "private" } else { "mapped" }))
        .collect();
    format!(
        "process memory: {} MB private by the system ({} MB in memory), {} MB committed found by address in {} regions \
         ({} ms): at console addresses (the title's own) {} MB private and {} MB mapped ({} sections made, {} MB \
         reserved), at host addresses {} MB private (the layer's heap, stacks, the driver) and {} MB mapped (without the \
         pipeline library's file, {} MB), images {} MB; the PC has {} MB free | held by us, in the process: shader \
         containers {} ({} MB), translated shaders {} ({} MB host code), host copies of title memory {} ({} MB), XMem \
         heap blocks {} ({} MB), window mirror heaps {} MB, host lists alive {}; the pipeline library file {} MB, last \
         save {} MB, {} MB let go from memory | in the PC's memory shared with the card: staging of textures {} MB, \
         upload buffers held by lists {} ({} MB), all upload buffers {} MB | named {} MB (private pages at console \
         addresses, shaders, host copies of title memory, XMem blocks, window mirror heaps, upload buffers), unnamed \
         {} MB of the private bytes ({} MB if upload buffers were not in them); largest at host addresses: \
         {}{heaps}",
        mb(s.private),
        mb(s.working),
        mb(seen),
        c.regions,
        s.walked_ms,
        mb(c.private[0]),
        mb(c.mapped[0]),
        s.sections[0],
        mb(s.sections[1]),
        mb(c.private[1]),
        mb(mapped_other),
        mb(library),
        mb(c.image),
        mb(s.free),
        shaders,
        mb(shader_bytes),
        translated,
        mb(translated_bytes),
        s.copies[0],
        mb(s.copies[1]),
        s.heap[0],
        mb(s.heap[1]),
        mb(s.mirror),
        s.host_lists,
        mb(library),
        mb(saved),
        mb(trimmed),
        mb(s.staging),
        s.lists_held[0],
        mb(s.lists_held[1]),
        mb(s.upload),
        mb(found),
        mb(s.private.saturating_sub(found)),
        mb(s.private.saturating_sub(found - s.upload)),
        if biggest.is_empty() { "none".to_owned() } else { biggest.join(", ") },
    )
}

// What the layer put in the PC's memory shared with the card.

/// Counts of things alive by kind: how many and their bytes.
pub(crate) struct Ledger<const N: usize> {
    alive: [[AtomicU64; 2]; N],
}

impl<const N: usize> Ledger<N> {
    pub(crate) const fn new() -> Self {
        Self { alive: [const { [const { AtomicU64::new(0) }; 2] }; N] }
    }

    /// A thing of `bytes` bytes of kind `slot` was made.
    pub(crate) fn made(&self, slot: usize, bytes: u64) {
        self.alive[slot][0].fetch_add(1, Relaxed);
        self.alive[slot][1].fetch_add(bytes, Relaxed);
    }

    /// A thing of `bytes` bytes of kind `slot` went. Counted down to zero and
    /// no further: a count that went before it was made is not a wrapped one.
    pub(crate) fn gone(&self, slot: usize, bytes: u64) {
        let down = |count: &AtomicU64, by: u64| {
            let _ = count.fetch_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(by)));
        };
        down(&self.alive[slot][0], 1);
        down(&self.alive[slot][1], bytes);
    }

    /// Count and bytes alive of each kind.
    pub(crate) fn alive(&self) -> [[u64; 2]; N] {
        self.alive.each_ref().map(|s| [s[0].load(Relaxed), s[1].load(Relaxed)])
    }
}

/// The kinds of buffer the layer makes in the PC's memory shared with the
/// card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// The upload heap: the card reads what the CPU writes.
    Upload,
    /// The read-back heap: the CPU reads what the card wrote.
    ReadBack,
    /// A buffer in system memory (custom heap, the PC's memory pool, CPU
    /// write-back) that shaders read and write: host copies of title memory
    /// and the like.
    Shared,
    /// Of the shared buffers, a card copy of a title buffer or window whose
    /// card side could not be in the card's own memory.
    CardCopy,
    /// A heap of the window mirror (`crate::window_mirror`): the buffer placed
    /// over it, 16 MiB of the PC's memory that holds each title page of the
    /// windows once. Not among the host copies of title memory, which it
    /// replaces.
    Mirror,
}

const HELD_KINDS: usize = 5;

/// What is alive of each kind of [`Held`].
static HELD: Ledger<HELD_KINDS> = Ledger::new();

/// The object a counted buffer carries as private data: when the system lets
/// the buffer go it lets this go too, and its last release counts the buffer
/// down.
#[repr(C)]
struct Notice {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    ledger: &'static Ledger<HELD_KINDS>,
    held: Held,
    bytes: u64,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}
static NOTICE: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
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
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Notice>()).references.fetch_add(1, Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Notice>()).references.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Notice>());
            gone.ledger.gone(gone.held as usize, gone.bytes);
        }
        left
    }
}

/// A new notice of a thing of kind `held` and `bytes` bytes, counted in
/// `ledger` until its last reference is released.
fn notice(ledger: &'static Ledger<HELD_KINDS>, held: Held, bytes: u64) -> IUnknown {
    ledger.made(held as usize, bytes);
    let notice = Box::into_raw(Box::new(Notice {
        methods: &NOTICE.0,
        references: AtomicU32::new(1),
        ledger,
        held,
        bytes,
    }));
    // SAFETY: a COM object of ours with one reference, which the interface
    // returned owns.
    unsafe { IUnknown::from_raw(notice.cast()) }
}

/// Counts `buffer` (`bytes` bytes of kind `held`) until the system lets it
/// go. Does nothing with `VICTORY_PROCESS_MEMORY=0`, and for `None`, so that
/// a call can go before the match on whether the buffer was made.
pub(crate) fn tracked(buffer: Option<&ID3D12Resource>, held: Held, bytes: u64) {
    const KEYS: [GUID; HELD_KINDS] = [
        GUID::from_u128(0x5b1f6c2e_4d37_4a0b_93e8_21c7a60d4e11),
        GUID::from_u128(0x7a93d0f4_88c1_45e6_a2b7_3f5e9c1b8d22),
        GUID::from_u128(0x1e84b7a9_c25d_4f13_86a0_d94f7e3b0c33),
        GUID::from_u128(0x93c05e17_2b6a_49d8_b1f4_0a7d5c8e6f44),
        GUID::from_u128(0x2d6e8b41_a0f3_4c57_9e12_b83c4f1d7a55),
    ];
    let Some(buffer) = buffer.filter(|_| on()) else {
        return;
    };
    let notice = notice(&HELD, held, bytes);
    // SAFETY: a live resource and a COM object of ours; the resource takes
    // its own reference and ours goes with this call, so a resource that
    // refuses is counted down at once.
    unsafe {
        let _ = buffer.SetPrivateDataInterface(&KEYS[held as usize], &notice);
    }
}

/// The kinds of texture a port of render-target aliasing would place: by
/// what they are asked to be, depth before render target before
/// unordered access (a texture counts once).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Depth,
    Colour,
    Unordered,
}

/// Which [`Target`] host resource flags (`D3D12_RESOURCE_FLAGS`) ask for.
pub(crate) fn target_of(flags: u32) -> Option<Target> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let asks = |flag: i32| flags & flag as u32 != 0;
    if asks(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0) {
        Some(Target::Depth)
    } else if asks(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0) {
        Some(Target::Colour)
    } else if asks(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) {
        Some(Target::Unordered)
    } else {
        None
    }
}

/// Committed render-target, depth and unordered-access textures alive.
static TARGETS: Ledger<3> = Ledger::new();

/// A committed host texture of `flags` and `bytes` bytes of the card's memory
/// was made. (Those of no bytes are not committed: reserved and aliased ones.)
pub(crate) fn target_made(flags: u32, bytes: u64) {
    if bytes > 0
        && let Some(target) = target_of(flags)
    {
        TARGETS.made(target as usize, bytes);
    }
}

/// A host texture counted by [`target_made`] went.
pub(crate) fn target_gone(flags: u32, bytes: u64) {
    if bytes > 0
        && let Some(target) = target_of(flags)
    {
        TARGETS.gone(target as usize, bytes);
    }
}

/// Everything the `shared memory:` line says, taken at one moment.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The system's account of the card's own memory and of the PC's memory
    /// shared with the card: budget, use, what could still be reserved and
    /// what is reserved. `None`: no adapter to ask.
    pub(crate) groups: Option<[[u64; 4]; 2]>,
    /// What the layer made in the PC's memory, alive, by [`Held`]: count and
    /// bytes.
    pub(crate) held: [[u64; 2]; HELD_KINDS],
    /// Of the upload buffers: the lists' scratch chunks (count, bytes), of
    /// them the spare ones, the lists' other upload buffers, and the bytes of
    /// texture staging.
    pub(crate) scratch: [u64; 2],
    pub(crate) spare: [u64; 2],
    pub(crate) lists_held: [u64; 2],
    pub(crate) staging: u64,
    /// Host copies of title memory alive and the bytes they copy.
    pub(crate) copies: [u64; 2],
    /// Copies in the card's memory (`crate::card_lean`): the CPU sides alive
    /// (they are among the host copies and the buffers in system memory), and
    /// the lean copies, which have none and are in neither.
    pub(crate) lean: crate::card_lean::Census,
    /// Textures placed in the PC's memory: count and bytes.
    pub(crate) in_pc: [u64; 2],
    /// Host textures alive in the card's memory: count and bytes.
    pub(crate) textures: [u64; 2],
    /// Committed render-target, depth and unordered-access textures, by
    /// [`Target`]: count and bytes.
    pub(crate) targets: [[u64; 2]; 3],
    /// The window mirror (`VICTORY_WINDOW_MIRROR=1`): its heaps are among
    /// `held` (the mirror kind), its pages, tiles and windows here.
    pub(crate) mirror: crate::window_mirror::Census,
    /// What frame generation holds of the card's memory
    /// (`VICTORY_FSR_FRAMEGEN=1`): measured where its swap chain and context
    /// are made, and the copies of its inputs. Nothing unless it runs.
    pub(crate) framegen: crate::streamline::fsr::Held,
}

/// The frame generation part of the `shared memory:` line: what FSR 3 holds
/// of the card's own memory and of the PC's shared memory, by what it is.
/// Empty while it holds nothing.
fn framegen_part(held: &crate::streamline::fsr::Held) -> String {
    if *held == crate::streamline::fsr::Held::default() {
        return String::new();
    }
    format!(" | frame generation (FSR 3, VICTORY_FSR_FRAMEGEN=1): {}", crate::streamline::fsr::held_text(held))
}

/// The `shared memory:` line's text.
pub(crate) fn shared_line(s: &Shared) -> String {
    let [upload, read_back, system, card_copies, mirror_heaps] = s.held;
    // What the layer names there. The card copies are among the buffers in
    // system memory, and the lists' scratch, the lists' other buffers and
    // the staging are among the upload buffers: not added again. The mirror's
    // heaps are their own kind: the windows over them are not host copies.
    let named = upload[1] + read_back[1] + system[1] + s.in_pc[1] + mirror_heaps[1];
    let (account, rest) = match s.groups {
        Some([own, pc]) => {
            let rest = if pc[1] >= named {
                format!(
                    "{} MB of what the system counts there is not named here (the driver's own, command memory, \
                     card memory the system moved)",
                    mb(pc[1] - named)
                )
            } else {
                format!("{} MB more than the system counts there (it counts what is resident)", mb(named - pc[1]))
            };
            let account = format!(
                "by the system, the card's own {} MB in use of a budget of {} MB, the PC's shared with the card {} MB \
                 in use of a budget of {} MB",
                mb(own[1]),
                mb(own[0]),
                mb(pc[1]),
                mb(pc[0])
            );
            (account, rest)
        }
        None => (
            "the system's account of the card's memory is not known".to_owned(),
            "the system's count there is not known".to_owned(),
        ),
    };
    let [depth, colour, unordered] = s.targets;
    let targets = [depth, colour, unordered].iter().fold([0u64; 2], |all, t| [all[0] + t[0], all[1] + t[1]]);
    let m = &s.mirror;
    format!(
        "shared memory: {account} | put there by this layer, alive: upload buffers {} ({} MB: list scratch chunks {} \
         ({} MB, {} MB of them spare), buffers held by lists {} ({} MB), staging of textures {} MB), read-back buffers \
         {} ({} MB), buffers in system memory {} ({} MB: host copies of title memory {} ({} MB), card copies in the \
         PC's memory {} ({} MB); of the host copies, CPU sides of copies in the card's memory {} ({} MB), and {} lean \
         copies without one (VICTORY_CARD_LEAN=1: {} MB not made)), textures placed in the PC's memory \
         (VICTORY_TEXTURES_IN_PC=1) {} ({} MB) | named \
         {} MB, {rest} | in the card's own memory: host textures {} ({} MB), of them committed render-target, depth \
         and unordered-access textures {} ({} MB): depth {} ({} MB), render targets {} ({} MB), unordered access \
         only {} ({} MB) | window mirror (VICTORY_WINDOW_MIRROR=1; its windows are not host copies of title memory): \
         heaps {} ({} MB, {} MB of them unused: {:.1} %), {} windows alive of {} made, {} pages of title memory mapped \
         ({} MB), of them {} shared by more than one window ({} MB) and {} held by none ({} MB), {} MB of copies of \
         their own avoided, {} tiles mapped and {} unmapped since the start, {} moved by compaction in {} ms, {} \
         heaps given back; windows made as copies of their own instead, since the start: tiled resources below \
         tier 2 {}, across a 4 GiB line {}, no reserved buffer {}, no heap {}, no host {}, in a region's last tile {}",
        upload[0],
        mb(upload[1]),
        s.scratch[0],
        mb(s.scratch[1]),
        mb(s.spare[1]),
        s.lists_held[0],
        mb(s.lists_held[1]),
        mb(s.staging),
        read_back[0],
        mb(read_back[1]),
        system[0],
        mb(system[1]),
        s.copies[0],
        mb(s.copies[1]),
        card_copies[0],
        mb(card_copies[1]),
        s.lean.sides[0],
        mb(s.lean.sides[1]),
        s.lean.lean[0],
        mb(s.lean.lean[1]),
        s.in_pc[0],
        mb(s.in_pc[1]),
        mb(named),
        s.textures[0],
        mb(s.textures[1]),
        targets[0],
        mb(targets[1]),
        depth[0],
        mb(depth[1]),
        colour[0],
        mb(colour[1]),
        unordered[0],
        mb(unordered[1]),
        mirror_heaps[0],
        mb(mirror_heaps[1]),
        mb(m.unused * crate::window_mirror::PAGE),
        m.unused_percent(),
        m.windows,
        m.windows_made,
        m.pages,
        mb(m.pages * crate::window_mirror::PAGE),
        m.shared,
        mb(m.shared * crate::window_mirror::PAGE),
        m.idle,
        mb(m.idle * crate::window_mirror::PAGE),
        mb(m.saved()),
        m.tiles_mapped,
        m.tiles_unmapped,
        m.tiles_moved,
        m.move_micros / 1000,
        m.given_back,
        m.fallbacks[0],
        m.fallbacks[1],
        m.fallbacks[2],
        m.fallbacks[3],
        m.fallbacks[4],
        m.fallbacks[5],
    ) + &framegen_part(&s.framegen)
}

/// `host: memory now:`'s text: the process's committed memory and the
/// system's account of the card's memory (`video` as
/// `Host::video_memory` gives it), and what else `extra` says.
pub(crate) fn memory_now_line(committed: u64, video: Option<[u64; 4]>, extra: &str) -> String {
    match video {
        Some([budget, used, _, shared]) => format!(
            "memory now: committed {} MB, the card's own {} MB in use of a budget of {} MB, the PC's shared with the \
             card {} MB in use{extra}",
            mb(committed),
            mb(used),
            mb(budget),
            mb(shared)
        ),
        None => format!("memory now: committed {} MB, the card's memory is not known{extra}", mb(committed)),
    }
}

/// Starts the lines on a thread of its own; called with the frame-rate
/// line's five-second part. A walk still running when the next is due is
/// not doubled.
pub(crate) fn line() {
    static WALKING: AtomicBool = AtomicBool::new(false);
    /// Lets the next walk start when this one ends, however it ends.
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            WALKING.store(false, Relaxed);
        }
    }
    if !on() || WALKING.swap(true, Relaxed) {
        return;
    }
    let started = std::thread::Builder::new().name("scarturtlett-process-memory".into()).spawn(|| {
        let _done = Done;
        log();
    });
    if started.is_err() {
        WALKING.store(false, Relaxed);
    }
}

fn log() {
    static N: AtomicU64 = AtomicU64::new(0);
    let started = std::time::Instant::now();
    let (working, private) = process_memory();
    let census = tally(committed_regions(), |at| at < HOST);
    let walked_ms = started.elapsed().as_millis();
    let (free, _) = system_memory();
    let snapshot = Snapshot {
        private,
        working,
        census,
        walked_ms,
        free,
        kept: crate::pipeline::kept(),
        copies: crate::shadow::live_copies(),
        staging: crate::texture::live_staging_bytes(),
        lists_held: [crate::host::ALIVE[6].load(Relaxed), crate::host::ALIVE[7].load(Relaxed)],
        heap: [HEAP_BLOCKS[0].load(Relaxed), HEAP_BLOCKS[1].load(Relaxed)],
        sections: [SECTIONS[0].load(Relaxed), SECTIONS[1].load(Relaxed)],
        mirror: HELD.alive()[Held::Mirror as usize][1],
        upload: HELD.alive()[Held::Upload as usize][1],
        host_lists: crate::host::ALIVE[0].load(Relaxed),
        heaps: std::env::var_os("VICTORY_PROCESS_HEAPS").is_some_and(|v| v != "0").then(heaps),
    };
    let n = N.fetch_add(1, Relaxed) + 1;
    tracing::info!(n, "{}", process_line(&snapshot));
    tracing::info!(n, "{}", shared_line(&shared()));
}

/// The textures in the PC's memory as the `shared memory:` line counts them:
/// their number, and the bytes the system has of them. Those cut from blocks
/// (`crate::pool::pc`) lie in blocks the system counts whole, held or not, so
/// their own bytes (`blocks[1]`, as `alive[1]` has them) give way to the
/// blocks' (`blocks[0]`); the committed ones count their own.
fn named_in_pc(alive: [u64; 2], blocks: [u64; 2]) -> [u64; 2] {
    [alive[0], alive[1].saturating_sub(blocks[1]).saturating_add(blocks[0])]
}

/// [`named_in_pc`] of the textures alive now.
fn in_pc_named() -> [u64; 2] {
    named_in_pc(crate::resource::IN_PC_COUNT.alive(), crate::pool::pc::bytes())
}

/// What the `shared memory:` line says, now.
fn shared() -> Shared {
    use crate::host::ALIVE;
    let alive = |i: usize| ALIVE[i].load(Relaxed);
    Shared {
        groups: crate::host::host().and_then(|h| h.video_memory_groups()),
        held: HELD.alive(),
        scratch: [alive(1), alive(2)],
        spare: [alive(3), alive(4)],
        lists_held: [alive(6), alive(7)],
        staging: crate::texture::live_staging_bytes(),
        copies: crate::shadow::live_copies(),
        lean: crate::card_lean::census(),
        in_pc: in_pc_named(),
        textures: [0, 1].map(|i| crate::resource::HOST_TEXTURES[i].load(Relaxed)),
        targets: TARGETS.alive(),
        mirror: crate::window_mirror::census(),
        framegen: crate::streamline::fsr::held(),
    }
}

/// Once a second, from the sweep: the process's committed memory and the
/// card's memory in use, as the system counts them. Cheap: a few queries.
/// `VICTORY_CARD_BREAKDOWN=1` adds what the layer's own host textures hold.
pub(crate) fn memory_now() {
    static BREAKDOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (_, committed) = process_memory();
    let video = crate::host::host().and_then(|h| h.video_memory());
    let extra = if *BREAKDOWN.get_or_init(|| std::env::var_os("VICTORY_CARD_BREAKDOWN").is_some()) {
        format!("; {}", breakdown())
    } else {
        String::new()
    };
    // What FSR 3 frame generation holds of the card's memory, while it holds any (it is among
    // the use said above, not on top of it).
    let held = crate::streamline::fsr::held();
    let extra = if held == crate::streamline::fsr::Held::default() {
        extra
    } else {
        let [own, shared] = held.total();
        format!("{extra}; of that frame generation (FSR 3) holds {} MB of the card's own and {} MB of the PC's shared", mb(own), mb(shared))
    };
    // (Said as the host's: the line is the host's, as the fork has it.)
    tracing::info!(target: "scarturtlett_gpu::host", "{}", memory_now_line(committed, video, &extra));
}

/// What the layer's own host copies hold in the card's memory, for
/// `VICTORY_CARD_BREAKDOWN=1`. (The fork's also names the aliased targets:
/// this tree has no aliasing yet.)
fn breakdown() -> String {
    format!(
        "host textures {} ({} MB), free texture blocks {} MB",
        crate::resource::HOST_TEXTURES[0].load(Relaxed),
        mb(crate::resource::HOST_TEXTURES[1].load(Relaxed)),
        mb(crate::pool::texture_room())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(base: usize, size: u64, kind: Kind) -> Region {
        Region { base, size, kind }
    }

    const M: u64 = 1 << 20;

    #[test]
    fn regions_are_sorted_by_owner() {
        let title = |at: usize| (0x1000..0x9000).contains(&at);
        let c = tally(
            [
                region(0x1000, 10, Kind::Private),
                region(0x2000, 20, Kind::Mapped),
                region(0x10000, 30, Kind::Private),
                region(0x20000, 40, Kind::Mapped),
                region(0x30000, 50, Kind::Image),
                region(0x4000, 60, Kind::Image),
            ],
            title,
        );
        assert_eq!(c.private, [10, 30]);
        assert_eq!(c.mapped, [20, 40]);
        assert_eq!(c.image, 110, "an image is an image wherever it lies");
        assert_eq!(c.regions, 6);
    }

    #[test]
    fn console_addresses_end_at_one_tebibyte() {
        let c = tally(
            [
                region(HOST - 0x1000, 1, Kind::Private),
                region(HOST, 2, Kind::Private),
                region(HOST - 0x1000, 4, Kind::Mapped),
                region(HOST, 8, Kind::Mapped),
            ],
            |at| at < HOST,
        );
        assert_eq!(c.private, [1, 2]);
        assert_eq!(c.mapped, [4, 8]);
    }

    #[test]
    fn the_largest_regions_at_host_addresses_are_named_in_order() {
        let c = tally((0..10).map(|i| region(0x10_0000 + i * 0x1000, (i as u64 % 5) * 7 + 1, Kind::Private)), |_| false);
        let sizes: Vec<u64> = c.biggest.iter().map(|b| b.1).collect();
        assert_eq!(sizes.len(), BIGGEST);
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        assert_eq!(sizes[0], 29);
        let inside = tally([region(0x10, 1 << 30, Kind::Private)], |_| true);
        assert!(inside.biggest.is_empty(), "the title's own are not asked about");
    }

    #[test]
    fn a_walk_of_this_process_finds_what_it_holds() {
        let big = vec![1u8; 64 << 20];
        let c = tally(committed_regions(), |_| false);
        assert!(c.private[1] >= 64 << 20, "{} MB private", c.private[1] >> 20);
        assert!(c.image > 0);
        assert!(c.regions > 10);
        drop(big);
    }

    /// A process like the one the fork's line was written for (run of
    /// 2026-11): every number a whole number of megabytes.
    fn snapshot() -> Snapshot {
        Snapshot {
            private: 26270 * M,
            working: 24659 * M,
            census: Census {
                regions: 85639,
                private: [3246 * M, 22901 * M],
                mapped: [7559 * M, (11577 + 120) * M],
                image: 604 * M,
                biggest: vec![(0x1f4_0000_0000, 3000 * M, Kind::Private), (0x2a0_0000_0000, 900 * M, Kind::Mapped)],
            },
            walked_ms: 670,
            free: 342 * M,
            kept: [19098, 188 * M, 2380, 91 * M, 120 * M, 17 * M, 40 * M],
            copies: [4681, 5821 * M],
            staging: 56 * M,
            lists_held: [0, 0],
            heap: [0, 0],
            sections: [4, 4679 * M],
            mirror: 0,
            upload: 1200 * M,
            host_lists: 1513,
            heaps: None,
        }
    }

    #[test]
    fn the_process_line_says_what_the_fork_says() {
        assert_eq!(
            process_line(&snapshot()),
            "process memory: 26270 MB private by the system (24659 MB in memory), 45283 MB committed found by \
             address in 85639 regions (670 ms): at console addresses (the title's own) 3246 MB private and 7559 MB \
             mapped (4 sections made, 4679 MB reserved), at host addresses 22901 MB private (the layer's heap, \
             stacks, the driver) and 11577 MB mapped (without the pipeline library's file, 120 MB), images 604 MB; \
             the PC has 342 MB free | held by us, in the process: shader containers 19098 (188 MB), translated \
             shaders 2380 (91 MB host code), host copies of title memory 4681 (5821 MB), XMem heap blocks 0 (0 MB), \
             window mirror heaps 0 MB, host lists alive 1513; the pipeline library file 120 MB, last save 17 MB, \
             40 MB let go from memory | in the PC's memory shared with the card: staging of textures 56 MB, upload \
             buffers held by lists 0 (0 MB), all upload buffers 1200 MB | named 10546 MB (private pages at console \
             addresses, shaders, host copies of title memory, XMem blocks, window mirror heaps, upload buffers), \
             unnamed 15724 MB of the private bytes (16924 MB if upload buffers were not in them); largest at host \
             addresses: 0x1f400000000 3000 MB private, 0x2a000000000 900 MB mapped"
        );
    }

    /// The title's mapped views are not private bytes: they explain none of
    /// them, and what is named is not raised by them.
    #[test]
    fn the_titles_mapped_views_do_not_explain_private_bytes() {
        let with = process_line(&snapshot());
        let mut s = snapshot();
        s.census.mapped[0] = 0;
        let without = process_line(&s);
        let named = |line: &str| line.split(" | named ").nth(1).and_then(|t| t.split(" MB").next()).map(str::to_owned);
        assert_eq!(named(&with), named(&without), "{with}");
        assert_eq!(named(&with).as_deref(), Some("10546"));
        let unnamed = |line: &str| line.split(", unnamed ").nth(1).and_then(|t| t.split(" MB").next()).map(str::to_owned);
        assert_eq!(unnamed(&with), unnamed(&without));
    }

    /// The window mirror's heaps and the upload buffers are private commit
    /// (measured: an upload buffer of 128 MB grew the private bytes by 128 MB,
    /// `an_upload_buffer_is_in_the_private_bytes`): named, not unnamed.
    #[test]
    fn the_mirrors_heaps_and_the_upload_buffers_are_named() {
        let mut s = snapshot();
        let unnamed = |s: &Snapshot| process_line(s).split(", unnamed ").nth(1).and_then(|t| t.split(" MB").next().map(str::to_owned));
        let before = unnamed(&s).expect("a figure").parse::<u64>().unwrap();
        s.mirror = 1280 * M;
        s.upload += 500 * M;
        let after = unnamed(&s).expect("a figure").parse::<u64>().unwrap();
        assert_eq!(before - after, 1280 + 500);
    }

    #[test]
    fn the_process_line_says_how_many_host_lists_are_alive() {
        let mut s = snapshot();
        s.host_lists = 42;
        let line = process_line(&s);
        assert!(line.contains(", host lists alive 42; "), "{line}");
    }

    #[test]
    fn the_process_line_names_the_heaps_when_asked_and_no_regions_when_none() {
        let mut s = snapshot();
        s.heaps = Some((300 * M, 500 * M, 7));
        s.census.biggest.clear();
        let line = process_line(&s);
        assert!(
            line.ends_with(
                "largest at host addresses: none; the process's 7 heaps hold 300 MB in blocks and 500 MB \
                 committed (200 MB free but kept)"
            ),
            "{line}"
        );
    }

    #[test]
    fn what_the_counters_name_is_not_more_than_the_private_bytes() {
        // Counters that name more than the system counts private (a copy
        // that is not in the process's commit after all): nothing unnamed,
        // not a number that wrapped.
        let mut s = snapshot();
        s.private = 1000 * M;
        let line = process_line(&s);
        assert!(line.contains(", unnamed 0 MB of the private bytes"), "{line}");
    }

    fn shared() -> Shared {
        Shared {
            groups: Some([[5111 * M, 5511 * M, 0, 0], [24000 * M, 7543 * M, 0, 0]]),
            // Upload, read-back, shared, card copies (of the shared).
            held: [[900, 1200 * M], [12, 3 * M], [4700, 5900 * M], [3, 600 * M], [0, 0]],
            scratch: [800, 700 * M],
            spare: [100, 90 * M],
            lists_held: [40, 25 * M],
            staging: 56 * M,
            copies: [4681, 5821 * M],
            // 120 copies in the card's memory with a CPU side among the host
            // copies; 93 lean ones without (their 700 MB are in neither).
            lean: crate::card_lean::Census { sides: [120, 1500 * M], lean: [93, 700 * M], ..Default::default() },
            in_pc: [20, 300 * M],
            textures: [16000, 3900 * M],
            targets: [[30, 800 * M], [140, 1500 * M], [9, 60 * M]],
            mirror: Default::default(),
            framegen: Default::default(),
        }
    }

    /// Textures cut from blocks of the PC's memory (`crate::pool::pc`) are
    /// named by their blocks' bytes, not their own; the others by their own.
    #[test]
    fn textures_cut_from_blocks_are_named_by_the_bytes_of_the_blocks() {
        // 100 textures of 700 MB, 90 of them (600 MB) in 10 blocks of 64 MiB.
        let blocks = [10 * (64 << 20), 600 * M];
        assert_eq!(named_in_pc([100, 700 * M], blocks), [100, 100 * M + 10 * (64 << 20)]);
        // None cut from blocks: as counted.
        assert_eq!(named_in_pc([100, 700 * M], [0, 0]), [100, 700 * M]);
        // (Pieces of textures that were let go rest and are held no more: the blocks still count.)
        assert_eq!(named_in_pc([0, 0], [2 * (64 << 20), 0]), [0, 2 * (64 << 20)]);
        assert_eq!(named_in_pc([1, 5], [0, 9]), [1, 0]);
    }

    #[test]
    fn the_shared_line_says_what_frame_generation_holds_only_while_it_holds_something() {
        let mut s = shared();
        assert!(!shared_line(&s).contains("frame generation"));
        s.framegen = crate::streamline::fsr::Held { swap_chain: [40 * M, M], context: [200 * M, 0], snapshots: 26 * M };
        let line = shared_line(&s);
        assert!(
            line.ends_with(
                " | frame generation (FSR 3, VICTORY_FSR_FRAMEGEN=1): holding 266 MB of the card's own memory and 1 MB \
                 of the PC's shared memory (swap chain 40 + 1 MB, context 200 + 0 MB, copies of its inputs 26 MB; the \
                 use of the whole process before and after each step, about)"
            ),
            "{line}"
        );
    }

    #[test]
    fn the_shared_line_splits_the_pcs_memory_by_kind() {
        assert_eq!(
            shared_line(&shared()),
            "shared memory: by the system, the card's own 5511 MB in use of a budget of 5111 MB, the PC's shared \
             with the card 7543 MB in use of a budget of 24000 MB | put there by this layer, alive: upload buffers \
             900 (1200 MB: list scratch chunks 800 (700 MB, 90 MB of them spare), buffers held by lists 40 (25 MB), \
             staging of textures 56 MB), read-back buffers 12 (3 MB), buffers in system memory 4700 (5900 MB: host \
             copies of title memory 4681 (5821 MB), card copies in the PC's memory 3 (600 MB); of the host copies, CPU \
             sides of copies in the card's memory 120 (1500 MB), and 93 lean copies without one (VICTORY_CARD_LEAN=1: \
             700 MB not made)), textures placed in the PC's memory (VICTORY_TEXTURES_IN_PC=1) 20 (300 MB) | named \
             7403 MB, 140 MB of what the system \
             counts there is not named here (the driver's own, command memory, card memory the system moved) | in \
             the card's own memory: host textures 16000 (3900 MB), of them committed render-target, depth and \
             unordered-access textures 179 (2360 MB): depth 30 (800 MB), render targets 140 (1500 MB), unordered \
             access only 9 (60 MB) | window mirror (VICTORY_WINDOW_MIRROR=1; its windows are not host copies of title \
             memory): heaps 0 (0 MB, 0 MB of them unused: 0.0 %), 0 windows alive of 0 made, 0 pages of title memory \
             mapped (0 MB), of them 0 shared by more than one window (0 MB) and 0 held by none (0 MB), 0 MB of copies \
             of their own avoided, 0 tiles mapped and 0 unmapped since the start, 0 moved by compaction in 0 ms, 0 \
             heaps given back; windows made as copies of their own instead, since the start: tiled resources below \
             tier 2 0, across a 4 GiB line 0, no reserved buffer 0, no heap 0, no host 0, in a region's last tile 0"
        );
    }

    /// With the mirror on: its heaps are named (and so are not unnamed), its
    /// windows are not host copies, and the line says what sharing saved.
    #[test]
    fn the_shared_line_counts_the_mirrors_backing_once() {
        use crate::window_mirror::{Census, PAGE};
        let mut s = shared();
        // Half the windows' 4,681 copies are views now: the copies the layer
        // holds fell, the mirror's heaps (16 MiB each) are named once.
        s.copies = [2000, 2400 * M];
        s.held[Held::Mirror as usize] = [80, 80 * 16 * M];
        s.mirror = Census {
            heaps: 80,
            heap_bytes: 80 * 16 * M,
            windows: 2681,
            windows_made: 9000,
            pages: 20000,
            idle: 1200,
            shared: 7000,
            covered: 52000,
            tiles_mapped: 31000,
            tiles_unmapped: 6000,
            // 80 heaps of 256 pages hold 20,000 pages: 480 are unused.
            unused: 480,
            tiles_moved: 2500,
            move_micros: 31_000,
            given_back: 7,
            fallbacks: [0, 12, 0, 3, 1, 2],
            ..Default::default()
        };
        let line = shared_line(&s);
        assert!(line.contains("host copies of title memory 2000 (2400 MB)"), "{line}");
        // The mirror's 1280 MB are named: 7403 + 1280.
        assert!(line.contains("| named 8683 MB, "), "{line}");
        assert!(
            line.ends_with(
                "| window mirror (VICTORY_WINDOW_MIRROR=1; its windows are not host copies of title memory): heaps 80 (1280 MB, \
                 30 MB of them unused: 2.3 %), 2681 windows alive of 9000 made, 20000 pages of title memory mapped (1250 MB), \
                 of them 7000 shared by more than one window (437 MB) and 1200 held by none (75 MB), 2000 MB of copies of \
                 their own avoided, 31000 tiles mapped and 6000 unmapped since the start, 2500 moved by compaction in 31 ms, \
                 7 heaps given back; windows made as copies of their own instead, since the start: tiled resources below \
                 tier 2 0, across a 4 GiB line 12, no reserved buffer 0, no heap 3, no host 1, in a region's last tile 2"
            ),
            "{line}"
        );
        assert_eq!(s.mirror.saved(), (52000 - 20000) * PAGE);
    }

    #[test]
    fn the_shared_line_says_when_the_system_counts_less_than_is_named() {
        let mut s = shared();
        s.groups = Some([[5111 * M, 5511 * M, 0, 0], [24000 * M, 7000 * M, 0, 0]]);
        let line = shared_line(&s);
        assert!(
            line.contains("named 7403 MB, 403 MB more than the system counts there (it counts what is resident)"),
            "{line}"
        );
    }

    #[test]
    fn the_shared_line_prints_no_system_numbers_it_does_not_have() {
        let mut s = shared();
        s.groups = None;
        let line = shared_line(&s);
        assert!(line.starts_with("shared memory: the system's account of the card's memory is not known | put there"), "{line}");
        assert!(line.contains("named 7403 MB, the system's count there is not known | in the card's own memory"), "{line}");
        assert!(!line.contains("budget"), "{line}");
    }

    #[test]
    fn memory_now_says_what_the_fork_says() {
        assert_eq!(
            memory_now_line(26388 * M, Some([5111 * M, 5511 * M, 24000 * M, 7543 * M]), ""),
            "memory now: committed 26388 MB, the card's own 5511 MB in use of a budget of 5111 MB, the PC's shared \
             with the card 7543 MB in use"
        );
        assert_eq!(
            memory_now_line(1 << 30, None, "; host textures 3 (4 MB)"),
            "memory now: committed 1024 MB, the card's memory is not known; host textures 3 (4 MB)"
        );
    }

    #[test]
    fn a_ledger_counts_up_and_down_by_kind() {
        let ledger = Ledger::<3>::new();
        ledger.made(0, 10);
        ledger.made(0, 5);
        ledger.made(2, 7);
        assert_eq!(ledger.alive(), [[2, 15], [0, 0], [1, 7]]);
        ledger.gone(0, 10);
        assert_eq!(ledger.alive(), [[1, 5], [0, 0], [1, 7]]);
        // A thing counted down that was never counted up does not wrap.
        ledger.gone(1, 99);
        assert_eq!(ledger.alive()[1], [0, 0]);
    }

    #[test]
    fn a_notice_counts_its_buffer_until_the_last_reference_goes() {
        static LEDGER: Ledger<HELD_KINDS> = Ledger::new();
        let held = notice(&LEDGER, Held::ReadBack, 4096);
        assert_eq!(LEDGER.alive()[Held::ReadBack as usize], [1, 4096]);
        assert_eq!(LEDGER.alive()[Held::Upload as usize], [0, 0]);
        // The system takes its own reference, as `SetPrivateDataInterface` does.
        let systems = held.clone();
        drop(held);
        assert_eq!(LEDGER.alive()[Held::ReadBack as usize], [1, 4096], "still held by the system");
        // A query for IUnknown gives a reference of its own; another interface is refused.
        let again: IUnknown = systems.cast().expect("IUnknown");
        assert!(systems.cast::<ID3D12Resource>().is_err());
        drop(systems);
        assert_eq!(LEDGER.alive()[Held::ReadBack as usize], [1, 4096]);
        drop(again);
        assert_eq!(LEDGER.alive()[Held::ReadBack as usize], [0, 0]);
    }

    /// With a real device: the object a buffer carries is let go when the
    /// system frees the buffer, and not before (the kind of card copy is used
    /// as nothing else makes one unless switches are on, so the count is ours).
    #[test]
    fn a_real_buffer_is_counted_until_the_system_lets_it_go() {
        let Some(host) = crate::host::host() else {
            return; // no host GPU
        };
        if !on() {
            return;
        }
        let alive = || HELD.alive()[Held::CardCopy as usize];
        let before = alive();
        let (buffer, _) = host.upload_buffer(1 << 16).expect("an upload buffer");
        tracked(Some(&buffer), Held::CardCopy, 1 << 16);
        assert_eq!(alive(), [before[0] + 1, before[1] + (1 << 16)]);
        // The same kind asked again replaces what the buffer carries: it is counted once.
        tracked(Some(&buffer), Held::CardCopy, 1 << 16);
        assert_eq!(alive(), [before[0] + 1, before[1] + (1 << 16)]);
        drop(buffer);
        for _ in 0..100 {
            if alive() == before {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(alive(), before);
        eprintln!("checked against a real device");
    }

    /// With a real device: whether a buffer in the upload heap is in the
    /// process's private bytes (what `K32GetProcessMemoryInfo` calls the
    /// pagefile use), which the `process memory:` line's "named" count takes it
    /// to be. 128 MiB, made, written to and let go.
    #[test]
    fn an_upload_buffer_is_in_the_private_bytes() {
        let Some(host) = crate::host::host() else {
            return; // no host GPU
        };
        const BYTES: u64 = 128 << 20;
        let (_, before) = process_memory();
        let (buffer, data) = host.upload_buffer(BYTES).expect("an upload buffer");
        // SAFETY: the mapping of a buffer of BYTES bytes; written once.
        unsafe { std::ptr::write_bytes(data, 0x5a, BYTES as usize) };
        let (_, during) = process_memory();
        drop(buffer);
        let grew = during.saturating_sub(before);
        eprintln!("an upload buffer of {} MB grew the process's private bytes by {} MB", BYTES >> 20, grew >> 20);
        // (Other tests allocate beside this one: a wide margin.)
        assert!(grew >= BYTES / 2, "the upload heap is not in the private bytes: {} MB", grew >> 20);
    }

    #[test]
    fn a_texture_is_a_target_by_what_it_is_asked_to_be() {
        const COLOUR: u32 = 0x1;
        const DEPTH: u32 = 0x2;
        const UNORDERED: u32 = 0x4;
        const DENY_SHADER_RESOURCE: u32 = 0x8;
        assert_eq!(target_of(0), None);
        assert_eq!(target_of(DENY_SHADER_RESOURCE), None);
        assert_eq!(target_of(COLOUR), Some(Target::Colour));
        assert_eq!(target_of(COLOUR | UNORDERED), Some(Target::Colour));
        assert_eq!(target_of(UNORDERED | DENY_SHADER_RESOURCE), Some(Target::Unordered));
        assert_eq!(target_of(DEPTH | DENY_SHADER_RESOURCE), Some(Target::Depth));
        assert_eq!(target_of(DEPTH | COLOUR | UNORDERED), Some(Target::Depth), "counted once");
    }

    #[test]
    fn only_committed_targets_are_counted_and_each_goes_with_its_own_numbers() {
        let before = TARGETS.alive();
        target_made(0x2, 100); // depth
        target_made(0x1, 40); // render target
        target_made(0x1, 0); // aliased or reserved: no bytes of its own
        target_made(0x8, 50); // neither
        let now = TARGETS.alive();
        let grew = |i: usize| [now[i][0] - before[i][0], now[i][1] - before[i][1]];
        assert_eq!(grew(Target::Depth as usize), [1, 100]);
        assert_eq!(grew(Target::Colour as usize), [1, 40]);
        assert_eq!(grew(Target::Unordered as usize), [0, 0]);
        target_gone(0x2, 100);
        target_gone(0x1, 40);
        target_gone(0x1, 0);
        target_gone(0x8, 50);
        // Other tests may be counting too: what these added is gone.
        let gone = TARGETS.alive();
        assert!(gone[0][0] <= now[0][0] && gone[1][0] <= now[1][0]);
    }
}
