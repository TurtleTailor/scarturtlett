//! AMD FSR 3 frame generation (the FidelityFX API's frame generation and its
//! frame interpolation swap chain), for cards DLSS Frame Generation does not
//! run on, with DLSS doing the upscaling. Off by default; AMD's libraries are
//! loaded at run time from a folder of the user's and are never part of this
//! repository.
//!
//! - `VICTORY_FSR_FRAMEGEN=1`: our swap chain is FidelityFX's frame
//!   interpolation swap chain, and every present is told the depth and motion
//!   vectors of the last upscaling submitted before it (the same inputs DLSS
//!   Frame Generation is given), so that one frame is generated between each
//!   two the title renders. With `VICTORY_FRAMEGEN=1` as well, DLSS Frame
//!   Generation is used where it runs, this where it does not; never both
//!   ([`backend`]).
//! - `VICTORY_FIDELITYFX_DIR`: the folder of `amd_fidelityfx_loader_dx12.dll`
//!   and `amd_fidelityfx_framegeneration_dx12.dll` (AMD's signed DLLs of the
//!   FidelityFX SDK's `bin`; default: a `fidelityfx` folder beside our exe).
//!
//! Anything missing (the folder, a signature, the swap chain, a call) leaves
//! our plain present as it was, with a warning in the log; nothing here
//! stops the title. Like DLSS Frame Generation it needs the line of
//! submissions (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`), and the title's
//! upscaling has to run through DLSS (not DLAA): the title's own FidelityFX
//! beside AMD's libraries stopped the title in the sibling fork's runs.
//!
//! What it holds of the card's memory is measured where it is made (the swap
//! chain, the context) as the system counts it ([`held`]) and said in the
//! frame-rate line and in `procmem`'s `shared memory:` line.
//!
//! Ported from the NVIDIA fork's `streamline/fsr.rs` (see `PORTS.md`), without
//! its FSR 4 provider, its generation rectangle and its movie handling.

use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use super::{Library, plan};

const LOADER: &str = "amd_fidelityfx_loader_dx12.dll";
const FRAMEGEN: &str = "amd_fidelityfx_framegeneration_dx12.dll";

// Structure types (ffx_api.h, ffx_framegeneration.h, ffx_api_dx12.h,
// ffx_api_framegeneration_dx12.h of FidelityFX SDK 2.x).
const CREATE_BACKEND_DX12: u64 = 0x0000_0002;
const CREATE_FRAMEGENERATION: u64 = 0x0002_0001;
const CONFIGURE_FRAMEGENERATION: u64 = 0x0002_0002;
const DISPATCH_PREPARE_V2: u64 = 0x0002_000c;
const CREATE_FRAMEGENERATION_VERSION: u64 = 0x0002_000e;
/// `ffxCreateContextDescFrameGenerationHudless` (a header and one format, laid
/// out as [`Version`]).
const CREATE_FRAMEGENERATION_HUDLESS: u64 = 0x0002_0009;
const CREATE_SWAPCHAIN_FOR_HWND_DX12: u64 = 0x0003_0006;
const CREATE_SWAPCHAIN_VERSION_DX12: u64 = 0x0003_000b;
const DISPATCH_WAIT_FOR_PRESENTS_DX12: u64 = 0x0003_0007;
/// The versions our structures are those of.
const FRAMEGENERATION_VERSION: u32 = (4 << 22) | 2;
const SWAPCHAIN_VERSION: u32 = 4 << 22;

// Frame generation context creation flags.
const FG_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FG_MV_JITTER_CANCELLATION: u32 = 1 << 2;
const FG_DEPTH_INVERTED: u32 = 1 << 3;
const FG_DEPTH_INFINITE: u32 = 1 << 4;
const FG_HIGH_DYNAMIC_RANGE: u32 = 1 << 5;
/// Dispatch flag: draws the tear and pacing lines (`VICTORY_FSR_FRAMEGEN_DEBUG=1`).
const FG_DRAW_DEBUG_TEAR_LINES: u32 = 1 << 0;
const FG_DRAW_DEBUG_PACING_LINES: u32 = 1 << 4;

// Resource states and types.
const STATE_COMMON: u32 = 1 << 0;
const STATE_UNORDERED_ACCESS: u32 = 1 << 1;
const STATE_COMPUTE_READ: u32 = 1 << 2;
const STATE_PIXEL_READ: u32 = 1 << 3;
const STATE_COPY_SRC: u32 = 1 << 4;
const STATE_COPY_DEST: u32 = 1 << 5;
const STATE_RENDER_TARGET: u32 = 1 << 8;
const STATE_DEPTH_ATTACHMENT: u32 = 1 << 9;
const TYPE_TEXTURE2D: u32 = 2;
const USAGE_UAV: u32 = 1 << 1;
const USAGE_DEPTHTARGET: u32 = 1 << 2;
const USAGE_STENCILTARGET: u32 = 1 << 5;

const OK: u32 = 0;

/// Which frame generation shows the presents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    /// Plain presents.
    None,
    /// DLSS Frame Generation through Streamline's swap chain.
    Dlss,
    /// FSR 3 through FidelityFX's frame interpolation swap chain.
    Fsr,
}

/// The one that shows the presents: DLSS Frame Generation where Streamline
/// has it ready, else FSR 3 where AMD's libraries are in, else neither.
/// Never both.
pub(crate) fn backend(dlss_frame_generation_ready: bool, fsr_loaded: bool) -> Backend {
    if dlss_frame_generation_ready {
        Backend::Dlss
    } else if fsr_loaded {
        Backend::Fsr
    } else {
        Backend::None
    }
}

/// Why AMD's libraries are not to be loaded for a start that asked for FSR 3
/// frame generation (`None`: they are). `dlss_upscaling`: DLSS is ready and
/// its mode upscales (DLAA runs at the output's size and leaves the title on
/// its own FidelityFX path, which stopped it with AMD's libraries loaded);
/// `dlss_frame_generation`: Streamline has DLSS Frame Generation ready, which
/// then has the presents; `line`: the line of submissions is on.
pub(crate) fn refusal(dlss_upscaling: bool, dlss_frame_generation: bool, line: bool) -> Option<&'static str> {
    if !dlss_upscaling {
        Some("it needs DLSS upscaling (not DLAA), which is off, or this card or these files do not give; without it the title stops at the start")
    } else if dlss_frame_generation {
        Some("DLSS Frame Generation runs on this card and has the presents")
    } else if !line {
        Some("it needs the line of submissions (VICTORY_THIN=1 or VICTORY_ASYNC_SUBMIT=1)")
    } else {
        None
    }
}

/// `VICTORY_FIDELITYFX_DIR` (`named`), else a `fidelityfx` folder beside our
/// exe (`exe`), else one in the current folder.
pub(crate) fn dir_in(named: Option<std::ffi::OsString>, exe: Option<&Path>) -> PathBuf {
    match named.filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => exe.and_then(Path::parent).map_or_else(|| PathBuf::from("fidelityfx"), |d| d.join("fidelityfx")),
    }
}

/// The bytes a step took of the card's own memory and of the PC's memory
/// shared with the card, as the system counts them: the use after less the
/// use before (what else the process made meanwhile is in it too).
pub(crate) fn took(before: [u64; 2], after: [u64; 2]) -> [u64; 2] {
    [after[0].saturating_sub(before[0]), after[1].saturating_sub(before[1])]
}

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

impl Header {
    fn new(kind: u64) -> Self {
        Header { kind, next: std::ptr::null_mut() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Dims {
    width: u32,
    height: u32,
}

impl From<[u32; 2]> for Dims {
    fn from([width, height]: [u32; 2]) -> Self {
        Dims { width, height }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Floats {
    x: f32,
    y: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ResourceDescription {
    kind: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mip_count: u32,
    flags: u32,
    usage: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: ResourceDescription,
    state: u32,
}

impl Resource {
    const NONE: Resource = Resource {
        resource: std::ptr::null_mut(),
        description: ResourceDescription { kind: 0, format: 0, width: 0, height: 0, depth: 0, mip_count: 0, flags: 0, usage: 0 },
        state: STATE_COMMON,
    };

    /// `ffxApiGetResourceDX12` of a 2D texture in D3D12 state `state`.
    fn texture(texture: &ID3D12Resource, state: u32) -> Resource {
        // SAFETY: a live resource.
        let desc = unsafe { texture.GetDesc() };
        let usage = match desc.Format {
            DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_D32_FLOAT => USAGE_DEPTHTARGET,
            DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => USAGE_DEPTHTARGET | USAGE_STENCILTARGET,
            _ => 0,
        } | if desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) { USAGE_UAV } else { 0 };
        Resource {
            resource: texture.as_raw(),
            description: ResourceDescription {
                kind: TYPE_TEXTURE2D,
                format: surface_format(desc.Format),
                width: desc.Width as u32,
                height: desc.Height,
                depth: u32::from(desc.DepthOrArraySize),
                mip_count: u32::from(desc.MipLevels),
                flags: 0,
                usage,
            },
            state: ffx_state(state),
        }
    }
}

#[repr(C)]
struct CreateSwapChainForHwnd {
    header: Header,
    swap_chain: *mut *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen: *const c_void,
    factory: *mut c_void,
    queue: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct CreateFrameGeneration {
    header: Header,
    flags: u32,
    display_size: Dims,
    max_render_size: Dims,
    back_buffer_format: u32,
}

#[repr(C)]
struct CreateBackend {
    header: Header,
    device: *mut c_void,
}

type FrameGenerationCallback = unsafe extern "C" fn(params: *mut Header, user: *mut c_void) -> u32;

#[repr(C)]
struct ConfigureFrameGeneration {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_user: *mut c_void,
    frame_generation_callback: Option<FrameGenerationCallback>,
    frame_generation_callback_user: *mut c_void,
    frame_generation_enabled: bool,
    allow_async_workloads: bool,
    hudless_color: Resource,
    flags: u32,
    only_present_generated: bool,
    generation_rect: Rect,
    frame_id: u64,
}

#[repr(C)]
struct PrepareV2 {
    header: Header,
    frame_id: u64,
    flags: u32,
    command_list: *mut c_void,
    render_size: Dims,
    jitter_offset: Floats,
    motion_vector_scale: Floats,
    frame_time_delta: f32,
    reset: bool,
    camera_near: f32,
    camera_far: f32,
    camera_fov_angle_vertical: f32,
    view_space_to_meters_factor: f32,
    depth: Resource,
    motion_vectors: Resource,
    camera_position: [f32; 3],
    camera_up: [f32; 3],
    camera_right: [f32; 3],
    camera_forward: [f32; 3],
}

type Context = *mut c_void;
type Create = unsafe extern "C" fn(context: *mut Context, desc: *mut Header, memory: *const c_void) -> u32;
type Destroy = unsafe extern "C" fn(context: *mut Context, memory: *const c_void) -> u32;
type Configure = unsafe extern "C" fn(context: *mut Context, desc: *const Header) -> u32;
type Dispatch = unsafe extern "C" fn(context: *mut Context, desc: *const Header) -> u32;

/// The loader's exports.
struct Ffx {
    _framegen: Library,
    _loader: Library,
    create: Create,
    destroy: Destroy,
    configure: Configure,
    dispatch: Dispatch,
}

static FFX: OnceLock<Ffx> = OnceLock::new();
/// Our swap chain is FidelityFX's frame interpolation swap chain.
static SWAP_CHAIN: AtomicBool = AtomicBool::new(false);
/// Frame generation ran on the last present.
static ON: AtomicBool = AtomicBool::new(false);
// Since the last frame-rate line about it: presents with frame generation on,
// off, and prepare dispatches that failed; presents with it on given the
// colour without the interface.
static PRESENTS_ON: AtomicU64 = AtomicU64::new(0);
static PRESENTS_OFF: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static HUDLESS_GIVEN: AtomicU64 = AtomicU64::new(0);
/// The same three, in all since the start (`scarturtlett upscaler-check`).
static TOTALS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn count_on() {
    PRESENTS_ON.fetch_add(1, Relaxed);
    TOTALS[0].fetch_add(1, Relaxed);
}

fn count_off() {
    PRESENTS_OFF.fetch_add(1, Relaxed);
    TOTALS[1].fetch_add(1, Relaxed);
}

fn count_failed() {
    FAILED.fetch_add(1, Relaxed);
    TOTALS[2].fetch_add(1, Relaxed);
}

/// Presents with frame generation on and off, prepare dispatches that
/// failed, and presents on given the colour without the interface, in all
/// since the start.
pub(crate) fn totals() -> (u64, u64, u64, u64) {
    (TOTALS[0].load(Relaxed), TOTALS[1].load(Relaxed), TOTALS[2].load(Relaxed), TOTALS[3].load(Relaxed))
}

/// What frame generation held of the card's memory when it was made, as the
/// system counts it: [swap chain, context] by [the card's own, the PC's shared
/// with the card], bytes. The use of the whole process before and after the
/// step, so what else was made meanwhile is in it too: about, not exact.
static HELD: [[AtomicU64; 2]; 2] = [const { [const { AtomicU64::new(0) }; 2] }; 2];
const HELD_SWAP_CHAIN: usize = 0;
const HELD_CONTEXT: usize = 1;

/// The memory frame generation holds, in bytes, from what its swap chain and
/// context took when they were made ([`took`]): `[the card's own, the PC's
/// shared with the card]` for each of the two, and the snapshots of its inputs
/// (`super::snapshot_bytes`) added to the card's own.
pub(crate) fn held() -> Held {
    let get = |i: usize| [HELD[i][0].load(Relaxed), HELD[i][1].load(Relaxed)];
    Held { swap_chain: get(HELD_SWAP_CHAIN), context: get(HELD_CONTEXT), snapshots: super::snapshot_bytes() }
}

/// See [`held`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) swap_chain: [u64; 2],
    pub(crate) context: [u64; 2],
    pub(crate) snapshots: u64,
}

impl Held {
    /// The card's own memory and the PC's shared memory it holds, bytes.
    pub(crate) fn total(&self) -> [u64; 2] {
        [self.swap_chain[0] + self.context[0] + self.snapshots, self.swap_chain[1] + self.context[1]]
    }
}

/// What the texture line (`crate::resource::room_line`) leaves for frame
/// generation that is to run and holds nothing yet: the swap chain's buffers
/// and the context's targets at the display size. Counted once its context is
/// made: the card's use then has it. Measured on an RTX 3050 6 GB with
/// `scarturtlett upscaler-check --present` (2026-12-02): 199 MB of the card's own
/// memory at 2560x1440 with the scene at 1706x960 (swap chain 51, context 148),
/// 107 MB at 1280x720; 256 MiB leaves the copies of its inputs (about 13 MB a
/// pair) and some slack.
const RESERVE_BYTES: u64 = 256 << 20;

/// The context was made (at the first present with an upscaling).
static CONTEXT_MADE: AtomicBool = AtomicBool::new(false);

/// What the texture line leaves for FSR 3 frame generation now.
pub(crate) fn reserve() -> u64 {
    reserve_for(loaded() && noting(), super::framegen_wanted() != 0, CONTEXT_MADE.load(Relaxed))
}

/// [`RESERVE_BYTES`] while frame generation is to run (`runs`: AMD's libraries
/// are in and DLSS Frame Generation does not have the presents; `wanted`: it is
/// not switched off) and its context is not made; else nothing.
fn reserve_for(runs: bool, wanted: bool, context_made: bool) -> u64 {
    if runs && wanted && !context_made { RESERVE_BYTES } else { 0 }
}

fn card_use() -> Option<[u64; 2]> {
    let memory = crate::host::host()?.video_memory()?;
    Some([memory[1], memory[3]])
}

fn add_held(slot: usize, took: [u64; 2]) {
    HELD[slot][0].fetch_add(took[0], Relaxed);
    HELD[slot][1].fetch_add(took[1], Relaxed);
}

fn mb(bytes: u64) -> u64 {
    bytes >> 20
}

/// What the start's log says of the memory frame generation holds.
pub(crate) fn held_text(held: &Held) -> String {
    let [own, shared] = held.total();
    format!(
        "holding {} MB of the card's own memory and {} MB of the PC's shared memory (swap chain {} + {} MB, context {} + {} MB, copies of its inputs {} MB; the use of the whole process before and after each step, about)",
        mb(own),
        mb(shared),
        mb(held.swap_chain[0]),
        mb(held.swap_chain[1]),
        mb(held.context[0]),
        mb(held.context[1]),
        mb(held.snapshots)
    )
}

/// What is kept from present to present: the contexts (boxed, for their
/// addresses are handed out: the frame generation one to the swap chain's
/// callback), the sizes the frame generation context was made for, and the
/// frame ids.
struct Live {
    swap_chain_context: Box<Context>,
    /// The swap chain (not a reference of ours: the presenter holds it).
    swap_chain: *mut c_void,
    /// The context and what it was made for: display and largest render size,
    /// back buffer format, flags, and the format of the colour without the
    /// interface (unknown: none was known).
    framegen: Option<(Box<Context>, [u32; 2], [u32; 2], DXGI_FORMAT, u32, DXGI_FORMAT)>,
    frame_id: u64,
    /// The frame generation context could not be made for these sizes.
    refused: Option<([u32; 2], [u32; 2])>,
}

// SAFETY: FidelityFX contexts, used under the lock by one thread at a time.
unsafe impl Send for Live {}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

fn live() -> std::sync::MutexGuard<'static, Option<Live>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `VICTORY_FSR_FRAMEGEN=1`.
pub(crate) fn asked_from_env() -> bool {
    std::env::var("VICTORY_FSR_FRAMEGEN").is_ok_and(|v| v.trim() == "1")
}

pub(crate) fn loaded() -> bool {
    FFX.get().is_some()
}

/// `VICTORY_FIDELITYFX_DIR`, or a `fidelityfx` folder beside our exe.
pub(crate) fn dir_from_env() -> PathBuf {
    dir_in(std::env::var_os("VICTORY_FIDELITYFX_DIR"), std::env::current_exe().ok().as_deref())
}

/// Loads AMD's DLLs from `dir` (signatures checked first); whether they are in.
pub(crate) fn init(dir: &Path) -> bool {
    match load(dir) {
        Ok(ffx) => {
            let _ = FFX.set(ffx);
            tracing::info!(folder = %dir.display(), "FidelityFX frame generation: signed SDK libraries loaded");
            true
        }
        Err(why) => {
            tracing::warn!(folder = %dir.display(), "FSR 3 frame generation: {why}; it stays off");
            false
        }
    }
}

fn load(dir: &Path) -> Result<Ffx, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let open = |name: &str| -> Result<Library, String> {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(format!("{} is missing", path.display()));
        }
        // Signed by AMD, or not loaded at all.
        super::verify_signature(&path)?;
        let file = super::wide(&path);
        // Its own folder and System32 only, never the current folder.
        // SAFETY: a NUL-terminated full path.
        let module = unsafe {
            LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return Err(format!("{name} did not load ({})", std::io::Error::last_os_error()));
        }
        Ok(Library(module))
    };
    // The effect first, by its full path: the loader then finds it in.
    let framegen = open(FRAMEGEN)?;
    let loader = open(LOADER)?;
    let module = loader.0;
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{LOADER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Ffx {
        create: get!(c"ffxCreateContext", Create),
        destroy: get!(c"ffxDestroyContext", Destroy),
        configure: get!(c"ffxConfigure", Configure),
        dispatch: get!(c"ffxDispatch", Dispatch),
        _loader: loader,
        _framegen: framegen,
    })
}

/// Whether the title's upscalings are to be noted for us: the DLLs are in and
/// DLSS Frame Generation does not have the presents.
pub(crate) fn noting() -> bool {
    FFX.get().is_some() && !super::FG_READY.load(Acquire)
}

/// Whether the presents go through FidelityFX's swap chain (frame generation
/// can be switched while the title runs).
pub(crate) fn live_swap_chain() -> bool {
    SWAP_CHAIN.load(Acquire)
}

/// Frames shown for each one rendered: 2 while frame generation runs.
pub(crate) fn shown_per_frame() -> Option<u32> {
    (SWAP_CHAIN.load(Relaxed) && ON.load(Relaxed)).then_some(2)
}

/// Our swap chain, made by FidelityFX for `hwnd` on `queue` (the frame
/// interpolation swap chain); `None` to make it as before (FSR 3 frame
/// generation not asked or not loaded, DLSS Frame Generation has it, or it
/// failed: then logged).
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    let ffx = FFX.get()?;
    if backend(super::FG_READY.load(Acquire), true) == Backend::Dlss {
        tracing::info!("FSR 3 frame generation stays off: DLSS Frame Generation runs on this card");
        return None;
    }
    let before = card_use();
    let chain = make_swap_chain(ffx, factory, queue, hwnd, desc);
    match chain {
        Some(chain) => {
            if let (Some(before), Some(after)) = (before, card_use()) {
                let took = took(before, after);
                add_held(HELD_SWAP_CHAIN, took);
                tracing::info!(
                    card_mb = mb(took[0]),
                    shared_mb = mb(took[1]),
                    "FSR 3 frame generation: the swap chain took this much of the card's memory and of the PC's shared memory (the process's use before and after, about)"
                );
            }
            Some(chain)
        }
        None => {
            tracing::warn!("FSR 3 frame generation: FidelityFX did not make the swap chain; made as before, frame generation off");
            None
        }
    }
}

fn make_swap_chain(
    ffx: &Ffx,
    factory: &IDXGIFactory2,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    let mut made: *mut c_void = std::ptr::null_mut();
    let mut version = Version { header: Header::new(CREATE_SWAPCHAIN_VERSION_DX12), version: SWAPCHAIN_VERSION };
    let mut create = CreateSwapChainForHwnd {
        header: Header::new(CREATE_SWAPCHAIN_FOR_HWND_DX12),
        swap_chain: &mut made,
        hwnd,
        desc,
        fullscreen: std::ptr::null(),
        factory: factory.as_raw(),
        queue: queue.as_raw(),
    };
    create.header.next = &raw mut version.header;
    let mut context: Box<Context> = Box::new(std::ptr::null_mut());
    // SAFETY: filled descriptions that live through the call.
    let code = unsafe { (ffx.create)(&mut *context, (&raw mut create).cast(), std::ptr::null()) };
    if code != OK {
        tracing::warn!(code, "FSR 3 frame generation: FidelityFX swap chain creation failed");
        return None;
    }
    if made.is_null() {
        // SAFETY: creation succeeded, so the context must be retired before retrying.
        unsafe { (ffx.destroy)(&mut *context, std::ptr::null()) };
        return None;
    }
    // SAFETY: the swap chain FidelityFX made, with the reference it gave us.
    let swap_chain = unsafe { IDXGISwapChain4::from_raw(made) };
    let swap_chain = match swap_chain.cast::<IDXGISwapChain3>() {
        Ok(s) => s,
        Err(e) => {
            // SAFETY: the context just created and an interpolation swap chain still held here.
            unsafe { (ffx.destroy)(&mut *context, std::ptr::null()) };
            tracing::warn!(error = %e, "FSR 3 frame generation: the swap chain has no IDXGISwapChain3");
            return None;
        }
    };
    // Prevent DXGI's exclusive fullscreen Alt+Enter transition, which freezes
    // FidelityFX's frame interpolation swap chain (same rule as Streamline).
    // SAFETY: valid factory and HWND from swap chain creation.
    unsafe {
        let _ = factory.MakeWindowAssociation(hwnd, windows::Win32::Graphics::Dxgi::DXGI_MWA_NO_ALT_ENTER);
    }
    *live() = Some(Live {
        swap_chain_context: context,
        swap_chain: swap_chain.as_raw(),
        framegen: None,
        frame_id: 0,
        refused: None,
    });
    SWAP_CHAIN.store(true, Release);
    // The colour without the interface is copied in front of the title's interface composite, as for DLSS
    // Frame Generation (`VICTORY_FRAMEGEN_HUDLESS=0`: not).
    let hudless = super::PLAN.get().is_none_or(|p| p.asked.hudless);
    super::HUDLESS_WANTED.store(hudless, Release);
    tracing::info!(
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        hudless,
        "FSR 3 frame generation: our swap chain is FidelityFX's frame interpolation swap chain"
    );
    Some(swap_chain)
}

/// The swap chain's buffers are about to be made again (everything sent has
/// run): the frame generation context goes, and is made again for the new
/// size at the next present with an upscaling.
pub(crate) fn resizing() {
    let Some(ffx) = FFX.get() else { return };
    let mut live = live();
    if let Some(live) = live.as_mut()
        && retire(ffx, live)
    {
        tracing::info!("FSR 3 frame generation: its context goes with the swap chain's buffers");
    }
}

/// Shut down the diagnostic's FidelityFX contexts while the host still
/// owns the interpolation swap chain and before Streamline shuts down.
pub(crate) fn drop_swap_chain() {
    let Some(ffx) = FFX.get() else { return };
    let Some(mut live) = live().take() else { return };
    retire(ffx, &mut live);
    // SAFETY: all presents have settled, and frame generation has retired.
    let code = unsafe { (ffx.destroy)(&mut *live.swap_chain_context, std::ptr::null()) };
    tracing::info!(code, "FSR 3 frame generation: destroyed the swap chain's context");
    SWAP_CHAIN.store(false, Release);
}

/// The frame generation context goes: the swap chain is told to stop calling
/// it and its presents in flight are waited for first. Whether there was one.
fn retire(ffx: &Ffx, live: &mut Live) -> bool {
    let Some((context, ..)) = live.framegen.as_mut() else { return false };
    live.frame_id += 1;
    let off = ConfigureFrameGeneration {
        header: Header::new(CONFIGURE_FRAMEGENERATION),
        swap_chain: live.swap_chain,
        present_callback: std::ptr::null(),
        present_callback_user: std::ptr::null_mut(),
        frame_generation_callback: None,
        frame_generation_callback_user: std::ptr::null_mut(),
        frame_generation_enabled: false,
        allow_async_workloads: false,
        hudless_color: Resource::NONE,
        flags: 0,
        only_present_generated: false,
        generation_rect: Rect::default(),
        frame_id: live.frame_id,
    };
    let mut wait = Header::new(DISPATCH_WAIT_FOR_PRESENTS_DX12);
    // SAFETY: our contexts and filled descriptions; nothing of ours uses the
    // frame generation context after this.
    let (disabled, drained) = unsafe {
        ((ffx.configure)(&mut **context, &off.header), (ffx.dispatch)(&mut *live.swap_chain_context, &raw mut wait))
    };
    if disabled != OK || drained != OK {
        tracing::warn!(disabled, drained, "FidelityFX could not drain generation; keeping its context alive");
        return false;
    }
    // SAFETY: the proxy has disabled generation and drained every queued present.
    unsafe { (ffx.destroy)(&mut **context, std::ptr::null()) };
    live.framegen = None;
    live.refused = None;
    ON.store(false, Relaxed);
    CONTEXT_MADE.store(false, Relaxed);
    // What the context held goes with it.
    for held in &HELD[HELD_CONTEXT] {
        held.store(0, Relaxed);
    }
    true
}

unsafe extern "C" fn generate(params: *mut Header, user: *mut c_void) -> u32 {
    let Some(ffx) = FFX.get() else { return 1 };
    // SAFETY: `user` is the boxed frame generation context the configuration
    // named; `params` the swap chain's dispatch description.
    unsafe { (ffx.dispatch)(user.cast(), params) }
}

/// Into `list` (the last list before our Present, on the same queue): with a
/// fresh upscaling, the frame's prepare dispatch from its depth and motion
/// vectors, and the frame's configuration (frame generation on or off), for
/// the back buffer of `size` and `format`.
///
/// `base` is the texture presented and its state; `two_planes`: the interface
/// is a plane of its own composed over it (Series S), so `base` is the colour
/// without the interface. Otherwise (Series X) that is the copy taken in front
/// of the title's interface composite. FidelityFX tells the interface (and our
/// panel and menu, drawn after) from the scene by it and does not move it with
/// the scene.
pub(crate) fn before_present(
    device: &ID3D12Device,
    swap_chain: &IDXGISwapChain3,
    list: &ID3D12GraphicsCommandList,
    size: [u32; 2],
    format: DXGI_FORMAT,
    base: (&ID3D12Resource, u32),
    two_planes: bool,
) {
    if !SWAP_CHAIN.load(Acquire) {
        return;
    }
    let Some(ffx) = FFX.get() else { return };
    // (Taken at every present: the copies of a texture not presented go.)
    let hudless: Option<(ID3D12Resource, u32)> = if two_planes {
        Some((base.0.clone(), base.1))
    } else if super::hudless_wanted() {
        super::hudless_for(base.0).map(|copy| (copy, D3D12_RESOURCE_STATE_COPY_DEST.0 as u32))
    } else {
        None
    };
    // Of the back buffer's size only (FidelityFX compares the two pixel by pixel).
    let hudless = hudless.filter(|(t, _)| {
        // SAFETY: a live texture.
        let desc = unsafe { t.GetDesc() };
        let same = [desc.Width as u32, desc.Height] == size;
        if !same {
            once!(warn, hudless = ?[desc.Width as u32, desc.Height], back_buffer = ?size, "FSR 3 frame generation: the colour without the interface is not the back buffer's size; the interface moves with the scene");
        }
        same
    });
    let hudless_format = hudless.as_ref().map_or(DXGI_FORMAT_UNKNOWN, |(t, _)| {
        // SAFETY: a live texture.
        unsafe { t.GetDesc() }.Format
    });
    let mut guard = live();
    let Some(live) = guard.as_mut() else { return };
    // The textures' states are those the submissions before this present
    // left: only the line of submissions orders the two.
    let line = crate::queue::line_on() || super::CHECKING.load(Relaxed);
    if !line {
        once!(warn, "FSR 3 frame generation: the line of submissions did not start; frame generation stays off");
    }
    let wanted = super::framegen_wanted() != 0 && line;
    // The copy of the frame in front of the title's interface composite is taken only while frame
    // generation is on (ready but off costs nothing), unless `VICTORY_FRAMEGEN_HUDLESS=0`.
    super::HUDLESS_WANTED.store(wanted && super::PLAN.get().is_none_or(|p| p.asked.hudless), Relaxed);
    // Take the newest inputs whatever is asked (the F1 menu may have it off): leaving them queued
    // would let the first present after it is switched on generate from old ones.
    let fresh = super::fresh_inputs().filter(|_| wanted);
    // (The copy of depth and motion this present reads, if they are one: held until the present
    // has been sent, then let go for the next upscaling to take.)
    if let Some(inputs) = &fresh {
        *used() = inputs.snapshot.clone();
    }
    // The context, made at the first upscaling (its sizes are the title's)
    // and again when they change.
    if let Some(inputs) = &fresh {
        let render = inputs.camera.render;
        let made_for = live.framegen.as_ref().map(|(_, s, r, f, flags, h)| (*s, *r, *f, *flags, *h));
        let flags = create_flags(&inputs.camera, format);
        // (A frame without its copy keeps the context as it is.)
        let stale = made_for.is_some_and(|(s, r, f, fl, h)| {
            s != size || r[0] < render[0] || r[1] < render[1] || f != format || fl != flags || (hudless_format != DXGI_FORMAT_UNKNOWN && h != hudless_format)
        });
        if stale {
            // (Everything sent so far is waited for: what was recorded with
            // the old context has run.)
            crate::host::settle_now(crate::host::WHY_SYNC);
            if !retire(ffx, live) {
                return;
            }
            tracing::info!(display = ?size, max_render = ?render, "FSR 3 frame generation: its context is made again for other sizes");
        }
        if live.framegen.is_none() && live.refused != Some((size, render)) {
            let before = card_use();
            match create_context(ffx, device, size, render, (format, hudless_format), flags) {
                Some(context) => {
                    let mut took_now = [0, 0];
                    if let (Some(before), Some(after)) = (before, card_use()) {
                        took_now = took(before, after);
                        add_held(HELD_CONTEXT, took_now);
                    }
                    tracing::info!(
                        display = ?size,
                        max_render = ?render,
                        format = format.0,
                        hudless_format = hudless_format.0,
                        flags = format_args!("{flags:#x}"),
                        card_mb = mb(took_now[0]),
                        shared_mb = mb(took_now[1]),
                        "FSR 3 frame generation: its context was made (it took this much of the card's memory and of the PC's shared memory: the process's use before and after, about)"
                    );
                    live.framegen = Some((context, size, render, format, flags, hudless_format));
                    live.refused = None;
                    CONTEXT_MADE.store(true, Relaxed);
                    if let Some(host) = crate::host::host() {
                        host.log_video_memory("right after FSR 3 frame generation's context was made");
                    }
                }
                None => live.refused = Some((size, render)),
            }
        }
    }
    let Some((context, ..)) = live.framegen.as_mut() else {
        count_off();
        return;
    };
    live.frame_id += 1;
    let frame_id = live.frame_id;
    let debug = debug_flags();
    let mut prepared = false;
    if let Some(inputs) = &fresh {
        let camera = inputs.camera;
        let depth = Resource::texture(&inputs.depth.0, inputs.depth.1);
        let motion = Resource::texture(&inputs.motion.0, inputs.motion.1);
        // SAFETY: live textures.
        let (depth_desc, motion_desc) = unsafe { (inputs.depth.0.GetDesc(), inputs.motion.0.GetDesc()) };
        let mut prepare = PrepareV2 {
            header: Header::new(DISPATCH_PREPARE_V2),
            frame_id,
            flags: debug,
            command_list: list.as_raw(),
            render_size: camera.render.into(),
            jitter_offset: Floats { x: camera.jitter[0], y: camera.jitter[1] },
            motion_vector_scale: Floats { x: camera.motion_scale[0], y: camera.motion_scale[1] },
            frame_time_delta: inputs.frame_ms,
            reset: camera.reset,
            // As the title gives them to its upscaler (FidelityFX's terms).
            camera_near: camera.near,
            camera_far: camera.far,
            camera_fov_angle_vertical: camera.fov_y,
            view_space_to_meters_factor: view_scale(0.0),
            depth,
            motion_vectors: motion,
            camera_position: LEGACY_POSE.position,
            camera_up: LEGACY_POSE.up,
            camera_right: LEGACY_POSE.right,
            camera_forward: LEGACY_POSE.forward,
        };
        // SAFETY: our context and a filled description of live textures in
        // the states they are in when `list` runs.
        let code = unsafe { (ffx.dispatch)(&mut **context, (&raw mut prepare).cast()) };
        if code == OK {
            prepared = true;
            once!(
                info,
                render = ?camera.render,
                output = ?camera.output,
                back_buffer = ?size,
                depth_size = ?[depth_desc.Width as u32, depth_desc.Height],
                motion_size = ?[motion_desc.Width as u32, motion_desc.Height],
                depth_state = format_args!("{:#x}", inputs.depth.1),
                motion_state = format_args!("{:#x}", inputs.motion.1),
                near = camera.near,
                far = camera.far,
                fov = camera.fov_y,
                jitter = ?camera.jitter,
                mvec_scale = ?camera.motion_scale,
                frame_ms = inputs.frame_ms,
                "FSR 3 frame generation: first frame prepared from depth and motion vectors"
            );
        } else {
            count_failed();
            once!(warn, code, "FSR 3 frame generation: the prepare dispatch failed");
        }
    }
    let on = prepared && wanted;
    let mut configure = ConfigureFrameGeneration {
        header: Header::new(CONFIGURE_FRAMEGENERATION),
        swap_chain: swap_chain.as_raw(),
        present_callback: std::ptr::null(),
        present_callback_user: std::ptr::null_mut(),
        frame_generation_callback: Some(generate),
        frame_generation_callback_user: (&raw mut **context).cast(),
        frame_generation_enabled: on,
        allow_async_workloads: false,
        hudless_color: match (&hudless, on) {
            (Some((texture, state)), true) => Resource::texture(texture, *state),
            _ => Resource::NONE,
        },
        flags: debug,
        only_present_generated: false,
        generation_rect: Rect { left: 0, top: 0, width: size[0] as i32, height: size[1] as i32 },
        frame_id,
    };
    // SAFETY: our context and a filled description.
    let code = unsafe { (ffx.configure)(&mut **context, (&raw mut configure).cast()) };
    if code != OK {
        once!(warn, code, "FSR 3 frame generation: the configuration failed");
    }
    let on = on && code == OK;
    if ON.swap(on, Relaxed) != on {
        tracing::info!(on, frame_id, "FSR 3 frame generation switched");
    }
    if on {
        count_on();
        if hudless.is_some() {
            HUDLESS_GIVEN.fetch_add(1, Relaxed);
            TOTALS[3].fetch_add(1, Relaxed);
            once!(info, two_planes, "FSR 3 frame generation: first frame with the colour without the interface");
        }
    } else {
        count_off();
    }
}

/// The copy of depth and motion vectors the present in hand reads
/// ([`before_present`] to [`presented`]); the presenter serializes the two.
static USED: Mutex<Option<std::sync::Arc<super::FgSnapshot>>> = Mutex::new(None);

fn used() -> std::sync::MutexGuard<'static, Option<std::sync::Arc<super::FgSnapshot>>> {
    USED.lock().unwrap_or_else(|e| e.into_inner())
}

/// After our swap chain's Present: what the present read of ours (copies of
/// depth and motion vectors) is marked as read by the list just sent, and the
/// queue is signalled behind it.
pub(crate) fn presented() {
    if !SWAP_CHAIN.load(Acquire) {
        return;
    }
    let used = used().take();
    super::snapshot_presented(used.as_deref());
}

/// The camera's pose, which the title does not give its upscaler and the
/// legacy prepare dispatch does not read: the origin looking down +Z.
struct Pose {
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

const LEGACY_POSE: Pose = Pose { position: [0.0; 3], up: [0.0, 1.0, 0.0], right: [1.0, 0.0, 0.0], forward: [0.0, 0.0, 1.0] };

fn create_context(
    ffx: &Ffx,
    device: &ID3D12Device,
    size: [u32; 2],
    render: [u32; 2],
    formats: (DXGI_FORMAT, DXGI_FORMAT),
    flags: u32,
) -> Option<Box<Context>> {
    let (format, hudless_format) = formats;
    let mut backend = CreateBackend { header: Header::new(CREATE_BACKEND_DX12), device: device.as_raw() };
    // The colour without the interface in a format of its own (else the back buffer's is assumed).
    let mut hudless = Version { header: Header::new(CREATE_FRAMEGENERATION_HUDLESS), version: surface_format(hudless_format) };
    if hudless_format != DXGI_FORMAT_UNKNOWN && hudless_format != format {
        hudless.header.next = (&raw mut backend).cast();
    }
    let first_after_version: *mut Header =
        if hudless_format != DXGI_FORMAT_UNKNOWN && hudless_format != format { (&raw mut hudless).cast() } else { (&raw mut backend).cast() };
    let mut version = Version { header: Header::new(CREATE_FRAMEGENERATION_VERSION), version: FRAMEGENERATION_VERSION };
    let mut create = CreateFrameGeneration {
        header: Header::new(CREATE_FRAMEGENERATION),
        flags,
        display_size: size.into(),
        max_render_size: render.into(),
        back_buffer_format: surface_format(format),
    };
    version.header.next = first_after_version;
    create.header.next = &raw mut version.header;
    let mut context: Box<Context> = Box::new(std::ptr::null_mut());
    // SAFETY: filled descriptions that live through the call.
    let code = unsafe { (ffx.create)(&mut *context, (&raw mut create).cast(), std::ptr::null()) };
    if code != OK || context.is_null() {
        tracing::warn!(code, display = ?size, max_render = ?render, format = format.0, "FSR 3 frame generation: its context was not made; presents stay plain");
        return None;
    }
    Some(context)
}

fn view_scale(scale: f32) -> f32 {
    // The title leaves this unset. Use FidelityFX's unit-scale default.
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

/// The frame generation context's flags from the title's upscaler's (the
/// same meanings, other bits) and our back buffer.
fn create_flags(camera: &plan::Camera, format: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    if camera.flags & plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 {
        flags |= FG_DISPLAY_RESOLUTION_MV;
    }
    if camera.flags & plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0 {
        flags |= FG_MV_JITTER_CANCELLATION;
    }
    if camera.flags & plan::FFX_DEPTH_INVERTED != 0 {
        flags |= FG_DEPTH_INVERTED;
    }
    if camera.flags & plan::FFX_DEPTH_INFINITE != 0 {
        flags |= FG_DEPTH_INFINITE;
    }
    // (The title's upscaler takes the scene before its tone mapping; what we
    // present is after it: high dynamic range only for a float back buffer.)
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        flags |= FG_HIGH_DYNAMIC_RANGE;
    }
    flags
}

/// `VICTORY_FSR_FRAMEGEN_DEBUG=1`: tear and pacing lines drawn.
fn debug_flags() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        if std::env::var("VICTORY_FSR_FRAMEGEN_DEBUG").is_ok_and(|v| v.trim() == "1") {
            FG_DRAW_DEBUG_TEAR_LINES | FG_DRAW_DEBUG_PACING_LINES
        } else {
            0
        }
    })
}

/// A D3D12 state as FidelityFX names it.
fn ffx_state(state: u32) -> u32 {
    let s = D3D12_RESOURCE_STATES(state as i32);
    if s == D3D12_RESOURCE_STATE_COMMON {
        return STATE_COMMON;
    }
    let mut out = 0;
    if s.contains(D3D12_RESOURCE_STATE_UNORDERED_ACCESS) {
        out |= STATE_UNORDERED_ACCESS;
    }
    if s.contains(D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE) {
        out |= STATE_COMPUTE_READ;
    }
    if s.contains(D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE) {
        out |= STATE_PIXEL_READ;
    }
    if s.contains(D3D12_RESOURCE_STATE_COPY_SOURCE) {
        out |= STATE_COPY_SRC;
    }
    if s.contains(D3D12_RESOURCE_STATE_COPY_DEST) {
        out |= STATE_COPY_DEST;
    }
    if s.contains(D3D12_RESOURCE_STATE_RENDER_TARGET) {
        out |= STATE_RENDER_TARGET;
    }
    if s.contains(D3D12_RESOURCE_STATE_DEPTH_WRITE) || s.contains(D3D12_RESOURCE_STATE_DEPTH_READ) {
        out |= STATE_DEPTH_ATTACHMENT;
    }
    if out == 0 { STATE_COMMON } else { out }
}

/// `ffxApiGetSurfaceFormatDX12`.
fn surface_format(format: DXGI_FORMAT) -> u32 {
    match format {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => 1,
        DXGI_FORMAT_R32G32B32A32_UINT => 2,
        DXGI_FORMAT_R32G32B32A32_FLOAT => 3,
        DXGI_FORMAT_R16G16B16A16_FLOAT => 4,
        DXGI_FORMAT_R32G32_FLOAT => 6,
        DXGI_FORMAT_R8_UINT | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT => 7,
        DXGI_FORMAT_R32_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => 8,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => 9,
        DXGI_FORMAT_R8G8B8A8_UNORM => 10,
        DXGI_FORMAT_R8G8B8A8_SNORM => 11,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 12,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => 13,
        DXGI_FORMAT_B8G8R8A8_UNORM => 14,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 15,
        DXGI_FORMAT_R11G11B10_FLOAT => 16,
        DXGI_FORMAT_R10G10B10A2_UNORM => 17,
        DXGI_FORMAT_R16G16_FLOAT => 18,
        DXGI_FORMAT_R16G16_UINT => 19,
        DXGI_FORMAT_R16_FLOAT => 21,
        DXGI_FORMAT_R16_UINT => 22,
        DXGI_FORMAT_R16_UNORM | DXGI_FORMAT_D16_UNORM => 23,
        DXGI_FORMAT_R16_SNORM => 24,
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_A8_UNORM => 25,
        DXGI_FORMAT_R8G8_UNORM => 26,
        DXGI_FORMAT_R8G8_UINT => 27,
        DXGI_FORMAT_R32_FLOAT | DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => 28,
        DXGI_FORMAT_R9G9B9E5_SHAREDEXP => 29,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => 30,
        DXGI_FORMAT_R32G32_TYPELESS => 31,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => 32,
        DXGI_FORMAT_R16G16_TYPELESS => 33,
        DXGI_FORMAT_R16_TYPELESS => 34,
        DXGI_FORMAT_R8_TYPELESS => 35,
        DXGI_FORMAT_R8G8_TYPELESS => 36,
        DXGI_FORMAT_R32_TYPELESS => 37,
        DXGI_FORMAT_R8_SNORM => 39,
        _ => 0,
    }
}

/// For the frame-rate line, every tenth (about every ten seconds): presents
/// with FSR 3 frame generation on and off since the last one, prepare
/// dispatches that failed, and presents on given the colour without the
/// interface; `None` if it is not in use or not due.
fn counts() -> Option<(u64, u64, u64, u64)> {
    static LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if !SWAP_CHAIN.load(Relaxed) {
        return None;
    }
    let due = LINES.fetch_add(1, Relaxed) % 10 == 9;
    due.then(|| (PRESENTS_ON.swap(0, Relaxed), PRESENTS_OFF.swap(0, Relaxed), FAILED.swap(0, Relaxed), HUDLESS_GIVEN.swap(0, Relaxed)))
}

/// The frame-rate line's part for FSR 3 frame generation (every tenth line):
/// the counts the sibling fork prints, then what it holds of the card's
/// memory and how its inputs were obtained.
pub(crate) fn line() {
    let Some((on, off, failed, hudless)) = counts() else { return };
    let (direct, copied, refused) = super::input_counts();
    tracing::info!(
        "FSR 3 frame generation: {on} presents with it on ({hudless} with the colour without the interface), {off} off, {failed} prepare dispatches failed; {}; depth and motion vectors: {direct} frames used in place, {copied} copied at the upscaling (their textures stand on physical pages), {refused} copies not made",
        held_text(&held())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_view_scale_uses_the_fidelityfx_default() {
        assert_eq!(view_scale(0.0), 1.0);
        assert_eq!(view_scale(0.01), 0.01);
        assert_eq!(view_scale(f32::NAN), 1.0);
    }

    #[test]
    fn layouts_match_the_headers() {
        // x64 sizes of the C structures (FidelityFX SDK 2.x headers).
        assert_eq!(size_of::<Header>(), 16);
        assert_eq!(size_of::<ResourceDescription>(), 32);
        assert_eq!(size_of::<Resource>(), 48);
        assert_eq!(size_of::<CreateFrameGeneration>(), 40);
        assert_eq!(size_of::<CreateSwapChainForHwnd>(), 64);
        assert_eq!(std::mem::offset_of!(ConfigureFrameGeneration, hudless_color), 64);
        assert_eq!(std::mem::offset_of!(ConfigureFrameGeneration, generation_rect), 120);
        assert_eq!(std::mem::offset_of!(ConfigureFrameGeneration, frame_id), 136);
        assert_eq!(size_of::<ConfigureFrameGeneration>(), 144);
        assert_eq!(std::mem::offset_of!(PrepareV2, command_list), 32);
        assert_eq!(std::mem::offset_of!(PrepareV2, frame_time_delta), 64);
        assert_eq!(std::mem::offset_of!(PrepareV2, camera_near), 72);
        assert_eq!(std::mem::offset_of!(PrepareV2, depth), 88);
        assert_eq!(std::mem::offset_of!(PrepareV2, camera_position), 184);
        assert_eq!(size_of::<PrepareV2>(), 232);
    }

    #[test]
    fn states_and_formats() {
        assert_eq!(ffx_state(0), STATE_COMMON);
        assert_eq!(ffx_state(0x8), STATE_UNORDERED_ACCESS);
        assert_eq!(ffx_state(0xC0), STATE_COMPUTE_READ | STATE_PIXEL_READ);
        assert_eq!(ffx_state(0x20), STATE_DEPTH_ATTACHMENT);
        assert_eq!(ffx_state(0x400), STATE_COPY_DEST);
        assert_eq!(surface_format(DXGI_FORMAT_R8G8B8A8_UNORM), 10);
        assert_eq!(surface_format(DXGI_FORMAT_R10G10B10A2_UNORM), 17);
        assert_eq!(surface_format(DXGI_FORMAT_R32_TYPELESS), 37);
        assert_eq!(surface_format(DXGI_FORMAT_D32_FLOAT), 28);
        assert_eq!(surface_format(DXGI_FORMAT_R16G16_FLOAT), 18);
    }

    #[test]
    fn dlss_frame_generation_has_the_presents_where_it_runs() {
        // Never both: DLSS Frame Generation wins wherever Streamline has it ready.
        assert_eq!(backend(true, true), Backend::Dlss);
        assert_eq!(backend(true, false), Backend::Dlss);
        // A card without it (an RTX 30) gets FSR 3 when AMD's libraries are in.
        assert_eq!(backend(false, true), Backend::Fsr);
        assert_eq!(backend(false, false), Backend::None);
    }

    #[test]
    fn fsr_needs_dlss_upscaling_and_the_line() {
        assert_eq!(refusal(true, false, true), None);
        // no DLSS upscaling (off, DLAA, a card without it): the title stops with AMD's files in
        assert!(refusal(false, false, true).is_some_and(|why| why.contains("DLSS upscaling")));
        // DLSS Frame Generation has the presents
        assert!(refusal(true, true, true).is_some_and(|why| why.contains("DLSS Frame Generation")));
        // no line of submissions: the textures' states cannot be known at the present
        assert!(refusal(true, false, false).is_some_and(|why| why.contains("line of submissions")));
        // the first reason wins
        assert!(refusal(false, true, false).is_some_and(|why| why.contains("DLSS upscaling")));
    }

    #[test]
    fn the_folder_is_the_named_one_or_beside_the_exe() {
        let exe = Path::new(r"C:\play\scarturtlett.exe");
        assert_eq!(dir_in(Some(r"D:\amd".into()), Some(exe)), PathBuf::from(r"D:\amd"));
        assert_eq!(dir_in(None, Some(exe)), PathBuf::from(r"C:\play").join("fidelityfx"));
        // an empty name is no name
        assert_eq!(dir_in(Some("".into()), Some(exe)), PathBuf::from(r"C:\play").join("fidelityfx"));
        assert_eq!(dir_in(None, None), PathBuf::from("fidelityfx"));
    }

    #[test]
    fn the_texture_line_leaves_room_only_for_frame_generation_to_come() {
        assert_eq!(reserve_for(true, true, false), RESERVE_BYTES);
        // made: the card's use counts it
        assert_eq!(reserve_for(true, true, true), 0);
        // off, not loaded, or DLSS Frame Generation has the presents
        assert_eq!(reserve_for(true, false, false), 0);
        assert_eq!(reserve_for(false, true, false), 0);
    }

    #[test]
    fn what_a_step_took_is_the_use_after_less_before() {
        assert_eq!(took([100, 10], [160, 10]), [60, 0]);
        // the process let go of more than it made meanwhile: nothing is taken
        assert_eq!(took([100, 10], [90, 40]), [0, 30]);
    }

    #[test]
    fn held_memory_adds_up_and_is_said_in_megabytes() {
        let mb = |n: u64| n << 20;
        let held = Held { swap_chain: [mb(40), mb(1)], context: [mb(200), mb(2)], snapshots: mb(26) };
        assert_eq!(held.total(), [mb(266), mb(3)]);
        let text = held_text(&held);
        assert!(text.starts_with("holding 266 MB of the card's own memory and 3 MB of the PC's shared memory"), "{text}");
        assert!(text.contains("copies of its inputs 26 MB"), "{text}");
        assert_eq!(Held::default().total(), [0, 0]);
    }

    #[test]
    fn the_context_flags_follow_the_titles_upscaler_and_the_back_buffer() {
        let camera = |flags| plan::Camera {
            jitter: [0.0; 2],
            motion_scale: [1.0; 2],
            render: [1280, 720],
            output: [1920, 1080],
            near: 0.1,
            far: 1000.0,
            fov_y: 1.0,
            reset: false,
            flags,
        };
        assert_eq!(create_flags(&camera(0), DXGI_FORMAT_R8G8B8A8_UNORM), 0);
        let flags = plan::FFX_DEPTH_INVERTED | plan::FFX_DEPTH_INFINITE | plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION;
        assert_eq!(create_flags(&camera(flags), DXGI_FORMAT_R8G8B8A8_UNORM), FG_DEPTH_INVERTED | FG_DEPTH_INFINITE | FG_MV_JITTER_CANCELLATION);
        assert_eq!(create_flags(&camera(plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS), DXGI_FORMAT_R8G8B8A8_UNORM), FG_DISPLAY_RESOLUTION_MV);
        // the title's high dynamic range is before tone mapping: only a float back buffer is
        assert_eq!(create_flags(&camera(plan::FFX_HIGH_DYNAMIC_RANGE), DXGI_FORMAT_R8G8B8A8_UNORM), 0);
        assert_eq!(create_flags(&camera(0), DXGI_FORMAT_R16G16B16A16_FLOAT), FG_HIGH_DYNAMIC_RANGE);
    }
}
