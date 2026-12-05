//! Can the card's driver take the page pool's memory as a host heap
//! (`VICTORY_INPLACE_VIEW`), and what does that cost?
//!
//!     cargo run --release -p scarturtlett-gpu --example section_probe -- [func] [view]
//!
//! With no argument: both. Nothing here holds more than 256 MB of commit.
//!
//! - `func`: a reserved section of 128 MB as `xmem` makes the pool's, two views of
//!   parts of it at different addresses committed as the title's are, a view of
//!   ours of all of it opened by address (`OpenExistingHeapFromAddress1`) on the
//!   real adapter with the debug layer on; buffers placed at offsets (cross-adapter,
//!   with and without unordered access); the CPU writes through one view and a
//!   compute shader reads it through a raw root view and a structured view in a
//!   descriptor table and writes through unordered access; the CPU reads what
//!   the card wrote through another view; then a title view is unmapped and mapped
//!   again elsewhere, every title view is unmapped with the heap standing, a view
//!   is made read-only (the layer's write guard), and the section's handle is
//!   closed.
//! - `view`: the cost: 64 MB and 256 MB of a reserved section's committed pages
//!   opened the same way: time, working set, free memory, the card's account of
//!   the PC's memory shared with it, and whether the commit comes back.
//!
//! What was measured on 2026-12-01 (RTX 3050 Laptop, driver 610.88), 1 GiB = 1,024 MB:
//!
//! - A view of ours opened by address locks every page of what it opens into the
//!   PC's memory, also pages nothing wrote: 128 MB 36 ms, 256 MB 73 ms, 512 MB 140 ms,
//!   1,200 MB 341 ms, working set and the card's shared account up by the whole
//!   amount each time. Commit charge unchanged by the opening, and everything
//!   came back when the heap, our view and the handle were gone (+1 to +6 MB).
//! - A section made `SEC_RESERVE` refused as a heap by file mapping ("must be a
//!   committed memory region", `E_INVALIDARG`) with every page committed.
//! - A section made `SEC_COMMIT` opened by file mapping worked (bytes agreed both
//!   ways through every remapping, the shader's raw and structured views and
//!   unordered access included; 70 ms a GiB; the whole section locked) BUT its
//!   commit charge was never returned: a 256 MB section and four of 1,200 MB,
//!   made and opened and released again and again, left +256 MB and +4,836 MB
//!   behind each run, 16 GB in all, after the heap, the views and the handles were
//!   gone and after the process had ended, with no process holding it. The call is
//!   removed from this example and from the tree (`inplace::From`).
//!
//! Nothing here is the layer's: a device, queue and memory of its own.
use std::ffi::c_void;
use std::time::Instant;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, s};
use windows_sys::Win32::System::Memory as mem;
use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
type SysHandle = windows_sys::Win32::Foundation::HANDLE;

const K64: usize = 64 << 10;
const MB: usize = 1 << 20;

const RAW: &str = "#define RS \"SRV(t0), UAV(u0), RootConstants(num32BitConstants=2, b0)\"\n\
ByteAddressBuffer src : register(t0);\n\
RWByteAddressBuffer dst : register(u0);\n\
cbuffer C : register(b0) { uint n; uint k; };\n\
[RootSignature(RS)] [numthreads(64, 1, 1)]\n\
void main(uint3 id : SV_DispatchThreadID) { if (id.x < n) dst.Store(id.x * 4, src.Load(id.x * 4) * 3 + k); }\n";

const TABLE: &str = "#define RS \"DescriptorTable(SRV(t0), UAV(u0)), RootConstants(num32BitConstants=2, b0)\"\n\
StructuredBuffer<uint> src : register(t0);\n\
RWStructuredBuffer<uint> dst : register(u0);\n\
cbuffer C : register(b0) { uint n; uint k; };\n\
[RootSignature(RS)] [numthreads(64, 1, 1)]\n\
void main(uint3 id : SV_DispatchThreadID) { if (id.x < n) dst[id.x] = src[id.x] * 3 + k; }\n";

fn say(line: impl AsRef<str>) {
    println!("{}", line.as_ref());
}

fn hr<T>(result: &windows::core::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(e) => format!("REFUSED {:#010x} ({})", e.code().0, e.message().trim()),
    }
}

fn compile(source: &str) -> Vec<u8> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source lives through the call; the blob's bytes are copied.
    unsafe {
        let r = D3DCompile(source.as_ptr().cast(), source.len(), s!("probe"), None, None, s!("main"), s!("cs_5_1"), 0, 0, &mut code, Some(&mut errors));
        if r.is_err() {
            let e = errors.expect("compiler text");
            panic!("{}", String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())));
        }
        let c = code.expect("code");
        std::slice::from_raw_parts(c.GetBufferPointer().cast::<u8>(), c.GetBufferSize()).to_vec()
    }
}

/// What the system says about memory now, all in MB.
#[derive(Clone, Copy, Default)]
struct State {
    commit: u64,
    #[allow(dead_code)]
    commit_limit: u64,
    avail: u64,
    ws: u64,
    private: u64,
    /// The card's account of the PC's memory shared with it, and of its own.
    shared: u64,
    local: u64,
}

impl State {
    fn now(adapter: &IDXGIAdapter3) -> State {
        // SAFETY: plain queries into sized structures of ours.
        unsafe {
            let mut info: PERFORMANCE_INFORMATION = std::mem::zeroed();
            info.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
            K32GetPerformanceInfo(&mut info, info.cb);
            let page = info.PageSize as u64;
            let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            c.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb);
            let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared);
            let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
            State {
                commit: (info.CommitTotal as u64 * page) >> 20,
                commit_limit: (info.CommitLimit as u64 * page) >> 20,
                avail: (info.PhysicalAvailable as u64 * page) >> 20,
                ws: c.WorkingSetSize as u64 >> 20,
                private: c.PrivateUsage as u64 >> 20,
                shared: shared.CurrentUsage >> 20,
                local: local.CurrentUsage >> 20,
            }
        }
    }

    fn line(&self, from: &State) -> String {
        let d = |a: u64, b: u64| format!("{:+}", a as i64 - b as i64);
        format!(
            "system commit {} MB ({} MB), free physical {} MB ({} MB); process working set {} MB ({}), private {} MB ({}); card: shared {} MB ({}), local {} MB ({})",
            self.commit,
            d(self.commit, from.commit),
            self.avail,
            d(self.avail, from.avail),
            self.ws,
            d(self.ws, from.ws),
            self.private,
            d(self.private, from.private),
            self.shared,
            d(self.shared, from.shared),
            self.local,
            d(self.local, from.local)
        )
    }
}

struct Gpu {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    done: u64,
    event: HANDLE,
    root_raw: ID3D12RootSignature,
    pso_raw: ID3D12PipelineState,
    root_table: ID3D12RootSignature,
    pso_table: ID3D12PipelineState,
    descriptors: ID3D12DescriptorHeap,
    info: Option<ID3D12InfoQueue>,
}

fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer, never released.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn buffer_desc(size: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    }
}

impl Gpu {
    fn new(debug: bool) -> (Gpu, IDXGIAdapter3, String) {
        // SAFETY: plain creation of objects of our own.
        unsafe {
            let mut layer = String::new();
            if debug {
                let mut dbg: Option<ID3D12Debug> = None;
                match D3D12GetDebugInterface(&mut dbg) {
                    Ok(()) => {
                        dbg.iter().for_each(|d| d.EnableDebugLayer());
                        layer = "debug layer: on".to_owned();
                    }
                    Err(e) => layer = format!("debug layer: not available ({e})"),
                }
            }
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("factory");
            let mut found = None;
            for i in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(i) else { break };
                let desc = adapter.GetDesc1().expect("desc");
                let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned();
                if name.contains("NVIDIA") {
                    found = Some((adapter, name));
                    break;
                }
            }
            let (adapter, name) = found.expect("an NVIDIA adapter");
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).expect("device");
            let device = device.expect("device");
            let info = device.cast::<ID3D12InfoQueue>().ok();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("list");
            list.Close().expect("close");
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            let mut pipelines = Vec::new();
            for source in [RAW, TABLE] {
                let code = compile(source);
                let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).expect("root signature");
                let pso: ID3D12PipelineState = device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    })
                    .expect("pipeline");
                pipelines.push((root, pso));
            }
            let (root_table, pso_table) = pipelines.pop().expect("table");
            let (root_raw, pso_raw) = pipelines.pop().expect("raw");
            let descriptors: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .expect("descriptor heap");
            let adapter3: IDXGIAdapter3 = adapter.cast().expect("adapter3");
            (Gpu { device, queue, allocator, list, fence, done: 0, event, root_raw, pso_raw, root_table, pso_table, descriptors, info }, adapter3, format!("adapter {name}; {layer}"))
        }
    }

    /// Records with `record`, runs it and waits (ten seconds at most); the
    /// device's removed reason if it went.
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
            if WaitForSingleObject(self.event, 20_000).0 != 0 {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
            self.device.GetDeviceRemovedReason()
        }
    }

    fn committed(&self, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation.
        unsafe { self.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer_desc(size, D3D12_RESOURCE_FLAG_NONE), state, None, &mut buffer)? };
        buffer.ok_or_else(windows::core::Error::empty)
    }

    /// What the card reads of `size` bytes of `resource` (in the common state)
    /// from `offset`, by a copy into a read-back buffer.
    fn fetch(&mut self, resource: &ID3D12Resource, offset: u64, size: usize) -> windows::core::Result<Vec<u8>> {
        let back = self.committed(D3D12_HEAP_TYPE_READBACK, size as u64, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // SAFETY: two live buffers, the range inside both.
        self.run(|list| unsafe {
            list.ResourceBarrier(&[transition(resource, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, resource, offset, size as u64);
            list.ResourceBarrier(&[transition(resource, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON)]);
        })?;
        let mut data = std::ptr::null_mut();
        // SAFETY: the mapping holds `size` bytes until unmapped.
        unsafe {
            back.Map(0, None, Some(&mut data))?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
            back.Unmap(0, None);
            Ok(bytes)
        }
    }

    /// `dst[i] = src[i] * 3 + k` for `n` words, the program reading through a
    /// raw root view (`table: false`) or a structured view in a descriptor table.
    fn shade(&mut self, table: bool, src: &ID3D12Resource, dst: &ID3D12Resource, n: u32, k: u32) -> windows::core::Result<()> {
        // SAFETY: live buffers of at least `n` words; descriptors written before use.
        unsafe {
            let consts = [n, k];
            if table {
                let step = self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let first = self.descriptors.GetCPUDescriptorHandleForHeapStart();
                self.device.CreateShaderResourceView(
                    src,
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_UNKNOWN,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: 0x1688,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: n, StructureByteStride: 4, Flags: D3D12_BUFFER_SRV_FLAG_NONE } },
                    }),
                    first,
                );
                self.device.CreateUnorderedAccessView(
                    dst,
                    None::<&ID3D12Resource>,
                    Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_UNKNOWN,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV { FirstElement: 0, NumElements: n, StructureByteStride: 4, CounterOffsetInBytes: 0, Flags: D3D12_BUFFER_UAV_FLAG_NONE },
                        },
                    }),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first.ptr + step },
                );
            }
            let heap = self.descriptors.clone();
            let (root, pso) = if table { (self.root_table.clone(), self.pso_table.clone()) } else { (self.root_raw.clone(), self.pso_raw.clone()) };
            let table_start = self.descriptors.GetGPUDescriptorHandleForHeapStart();
            self.run(|list| {
                list.ResourceBarrier(&[
                    transition(src, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                if table {
                    list.SetDescriptorHeaps(&[Some(heap)]);
                    list.SetComputeRootDescriptorTable(0, table_start);
                    list.SetComputeRoot32BitConstants(1, 2, consts.as_ptr().cast::<c_void>(), 0);
                } else {
                    list.SetComputeRootShaderResourceView(0, src.GetGPUVirtualAddress());
                    list.SetComputeRootUnorderedAccessView(1, dst.GetGPUVirtualAddress());
                    list.SetComputeRoot32BitConstants(2, 2, consts.as_ptr().cast::<c_void>(), 0);
                }
                list.Dispatch(n.div_ceil(64), 1, 1);
                list.ResourceBarrier(&[
                    transition(src, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON),
                    transition(dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON),
                ]);
            })
        }
    }

    /// The debug layer's errors and warnings stored so far.
    fn messages(&self) -> Vec<String> {
        let Some(q) = &self.info else { return vec!["(no info queue)".to_owned()] };
        let mut out = Vec::new();
        // SAFETY: messages read into buffers of the size asked for.
        unsafe {
            for i in 0..q.GetNumStoredMessages() {
                let mut size = 0;
                if q.GetMessage(i, None, &mut size).is_err() {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if q.GetMessage(i, Some(message), &mut size).is_err() {
                    continue;
                }
                let m = &*message;
                if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    out.push(format!("severity {} id {}: {}", m.Severity.0, m.ID.0, String::from_utf8_lossy(text).trim_end_matches('\0')));
                }
            }
            q.ClearStoredMessages();
        }
        out
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // SAFETY: our event.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.event);
        }
    }
}

fn place(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64, flags: D3D12_RESOURCE_FLAGS) -> windows::core::Result<ID3D12Resource> {
    let mut placed: Option<ID3D12Resource> = None;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &buffer_desc(size, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

fn describe(heap: &ID3D12Heap) -> String {
    // SAFETY: a plain query.
    let d = unsafe { heap.GetDesc() };
    format!(
        "heap of {} MB: type {} (4 = custom), CPU pages {} (3 = write-back), pool {} (1 = the PC's memory), alignment {}, flags {:#x} (0x1 shared, 0x20 cross-adapter, 0x200 write watch, 0x400 shader atomics)",
        d.SizeInBytes >> 20,
        d.Properties.Type.0,
        d.Properties.CPUPageProperty.0,
        d.Properties.MemoryPoolPreference.0,
        d.Alignment,
        d.Flags.0
    )
}

fn create_section(bytes: u64, flags: u32) -> (SysHandle, f64) {
    let started = Instant::now();
    // SAFETY: a pagefile-backed section.
    let handle = unsafe { mem::CreateFileMappingW(windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE, std::ptr::null(), mem::PAGE_READWRITE | flags, (bytes >> 32) as u32, bytes as u32, std::ptr::null()) };
    (handle, started.elapsed().as_secs_f64() * 1000.0)
}

fn map_view(section: SysHandle, offset: u64, bytes: usize) -> usize {
    // SAFETY: a view of a section of ours.
    unsafe { mem::MapViewOfFile(section, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes) }.Value as usize
}

fn unmap_view(base: usize) -> bool {
    // SAFETY: a view of ours.
    unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: base as *mut c_void }) != 0 }
}

fn words(at: usize, n: usize) -> &'static mut [u32] {
    // SAFETY: the caller's own mapped view of at least `n` words.
    unsafe { std::slice::from_raw_parts_mut(at as *mut u32, n) }
}

fn fill(at: usize, n: usize, seed: u32) {
    for (i, w) in words(at, n).iter_mut().enumerate() {
        *w = (i as u32).wrapping_mul(7).wrapping_add(seed);
    }
}

/// Whether `n` words at `at` are `src * 3 + k` of the words at `from`.
fn tripled(at: usize, from: &[u32], k: u32) -> bool {
    words(at, from.len()).iter().zip(from).all(|(d, s)| *d == s.wrapping_mul(3).wrapping_add(k))
}

fn func(gpu: &mut Gpu, adapter: &IDXGIAdapter3) {
    say("== func: a reserved section of 128 MB as the page pool is made, two title views committed, a view of ours of all of it opened by address, buffers placed in it");
    const PAGES: usize = 2048;
    const N: usize = MB / 4;
    let cross = D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
    let cross_uav = D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let before = State::now(adapter);
    let (section, made_ms) = create_section((PAGES * K64) as u64, mem::SEC_RESERVE);
    assert!(!section.is_null(), "section: {}", std::io::Error::last_os_error());
    let (view1, view2) = (map_view(section, 0, 1024 * K64), map_view(section, 512 * K64 as u64, (PAGES - 512) * K64));
    say(format!("section made in {made_ms:.2} ms; title view 1 (pages 0..1024) at {view1:#x}, title view 2 (pages 512..2048) at {view2:#x}"));
    assert!(view1 != 0 && view2 != 0 && view1 != view2);
    // As xmem commits the pages it shows.
    // SAFETY: views of a reserved section of ours.
    let committed = unsafe { !mem::VirtualAlloc(view1 as *const c_void, 1024 * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null() && !mem::VirtualAlloc(view2 as *const c_void, (PAGES - 512) * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null() };
    assert!(committed, "{}", std::io::Error::last_os_error());
    let ours = map_view(section, 0, PAGES * K64);
    let started = Instant::now();
    // SAFETY: the call takes an address and a size and checks both itself.
    let heap = unsafe { gpu.device.cast::<ID3D12Device13>().expect("ID3D12Device13").OpenExistingHeapFromAddress1::<ID3D12Heap>(ours as *const c_void, PAGES * K64) };
    let took = started.elapsed().as_secs_f64() * 1000.0;
    say(format!("OpenExistingHeapFromAddress1(a view of ours of the whole section, {} MB): {} in {took:.2} ms", (PAGES * K64) >> 20, hr(&heap)));
    let Ok(heap) = heap else {
        say("VERDICT func: the view of ours is REFUSED as a heap");
        return;
    };
    say(format!("  {}", describe(&heap)));
    say(format!("  after opening: {}", State::now(adapter).line(&before)));
    // What a buffer in it may be.
    let (page_a, page_b, page_c) = (5usize, 700usize, 1900usize);
    let plain = place(&gpu.device, &heap, (1500 * K64) as u64, MB as u64, D3D12_RESOURCE_FLAG_NONE);
    say(format!("  a buffer placed with no flags: {}", hr(&plain)));
    drop(plain);
    let only_cross = place(&gpu.device, &heap, (1500 * K64) as u64, MB as u64, cross);
    say(format!("  a buffer placed with ALLOW_CROSS_ADAPTER: {}", hr(&only_cross)));
    drop(only_cross);
    let both = place(&gpu.device, &heap, (1500 * K64) as u64, MB as u64, cross_uav);
    say(format!("  a buffer placed with ALLOW_CROSS_ADAPTER | ALLOW_UNORDERED_ACCESS: {}", hr(&both)));
    drop(both);
    let uav_ok = place(&gpu.device, &heap, (1500 * K64) as u64, MB as u64, cross_uav).is_ok();
    let flags = if uav_ok { cross_uav } else { cross };
    let a = place(&gpu.device, &heap, (page_a * K64) as u64, MB as u64, flags).expect("buffer A");
    let b = place(&gpu.device, &heap, (page_b * K64) as u64, MB as u64, flags).expect("buffer B");
    let c = place(&gpu.device, &heap, (page_c * K64) as u64, MB as u64, flags).expect("buffer C");
    // The addresses of the same bytes.
    let a_at = view1 + page_a * K64;
    let b_at1 = view1 + page_b * K64;
    let b_at2 = view2 + (page_b - 512) * K64;
    let c_at = view2 + (page_c - 512) * K64;
    fill(a_at, N, 3);
    let aliased = words(b_at1, 4).iter().all(|w| *w == 0);
    words(b_at1, 4).copy_from_slice(&[1, 2, 3, 4]);
    let same_page = words(b_at2, 4) == [1, 2, 3, 4];
    say(format!("  untouched pages read zero {aliased}; a write through view 1 shows through view 2 at the other address {same_page}"));
    let source_a: Vec<u32> = words(a_at, N).to_vec();
    // The card reads the CPU's bytes by a copy.
    let copy_ok = gpu.fetch(&a, 0, MB).map(|g| g == words(a_at, N).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
    say(format!("  the card's copy of A is what the CPU wrote through view 1: {}", copy_ok.as_ref().map_or_else(|e| format!("ERROR {e}"), |ok| ok.to_string())));
    // Raw root view in, raw unordered access out.
    let raw = gpu.shade(false, &a, &b, N as u32, 17);
    say(format!("  shader (raw root SRV of A, raw root UAV of B): {}; B read through view 2 is A*3+17: {}; through view 1: {}", hr(&raw), tripled(b_at2, &source_a, 17), tripled(b_at1, &source_a, 17)));
    let raw_ok = raw.is_ok() && tripled(b_at2, &source_a, 17) && tripled(b_at1, &source_a, 17);
    // Structured SRV and UAV in a descriptor table: B read, C written.
    let source_b: Vec<u32> = words(b_at2, N).to_vec();
    let table = gpu.shade(true, &b, &c, N as u32, 5);
    say(format!("  shader (structured SRV of B, structured UAV of C, descriptor table): {}; C through view 2 is B*3+5: {}", hr(&table), tripled(c_at, &source_b, 5)));
    let table_ok = table.is_ok() && tripled(c_at, &source_b, 5);
    // The CPU writes after the card's write: the card sees it with nothing in between.
    fill(a_at, N, 99);
    let source_a2: Vec<u32> = words(a_at, N).to_vec();
    let again = gpu.shade(false, &a, &b, N as u32, 1);
    let again_ok = again.is_ok() && tripled(b_at2, &source_a2, 1);
    say(format!("  the CPU wrote A again, the card read it with no call between: {again_ok}"));

    // A view goes and another comes elsewhere while the heap stands.
    say("  -- the title's views change under the heap");
    // The new view is made first, so that it cannot land where the old one was.
    let view3 = map_view(section, 0, 512 * K64);
    // SAFETY: a view of a reserved section of ours (pages already committed).
    unsafe { mem::VirtualAlloc(view3 as *const c_void, 512 * K64, mem::MEM_COMMIT, mem::PAGE_READWRITE) };
    let gone = unmap_view(view1);
    say(format!("  title view 1 unmapped {gone}; pages 0..512 mapped again at {view3:#x} ({})", if view3 != view1 { "another address" } else { "the same address" }));
    let a_at3 = view3 + page_a * K64;
    fill(a_at3, N, 11);
    let source_a3: Vec<u32> = words(a_at3, N).to_vec();
    let remap = gpu.shade(false, &a, &b, N as u32, 9);
    let remap_ok = remap.is_ok() && tripled(b_at2, &source_a3, 9);
    say(format!("  card reads what the CPU wrote through the new view, writes B, view 2 shows it: {remap_ok} ({})", hr(&remap)));
    // No view at all.
    let (g2, g3) = (unmap_view(view2), unmap_view(view3));
    let bare = gpu.shade(true, &a, &b, N as u32, 13);
    let view4 = map_view(section, (page_b * K64) as u64, MB);
    let bare_ok = bare.is_ok() && tripled(view4, &source_a3, 13) && tripled(ours + page_b * K64, &source_a3, 13);
    say(format!("  every title view unmapped ({g2} {g3}) with the heap standing on ours: the card ran ({}) and wrote B, a view mapped afterwards and ours show it: {bare_ok}", hr(&bare)));
    // A write guard: the view read-only.
    let mut old = 0;
    // SAFETY: a view of ours.
    let guarded = unsafe { mem::VirtualProtect(view4 as *const c_void, MB, mem::PAGE_READONLY, &mut old) } != 0;
    let through = gpu.shade(false, &a, &b, N as u32, 15);
    let through_ok = through.is_ok() && tripled(view4, &source_a3, 15);
    say(format!("  the view made read-only {guarded}: the card still writes B through the heap: {through_ok} ({})", hr(&through)));
    // SAFETY: a view of ours.
    unsafe { mem::VirtualProtect(view4 as *const c_void, MB, mem::PAGE_READWRITE, &mut old) };
    // The handle closed.
    // SAFETY: our handle.
    unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    let closed = gpu.shade(false, &a, &b, N as u32, 21);
    let closed_ok = closed.is_ok() && tripled(view4, &source_a3, 21);
    say(format!("  the section's handle closed, view and heap alive: the card writes B, the view shows it: {closed_ok} ({})", hr(&closed)));
    // The heap goes with the placed buffers; the view still stands.
    drop((a, b, c, heap));
    let alive = words(view4, 4)[0] == source_a3[0].wrapping_mul(3).wrapping_add(21);
    say(format!("  heap and buffers released, the view still shows the bytes: {alive}"));
    unmap_view(view4);
    // The host lets a heap go a moment after its last reference: our view is unmapped then.
    let waited = (0..500).any(|_| {
        let done = unmap_view(ours);
        if !done {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        done
    });
    say(format!("  our view unmapped after the heap went: {waited}; {}", State::now(adapter).line(&before)));
    for m in gpu.messages() {
        say(format!("  DEBUG LAYER: {m}"));
    }
    let device_ok = gpu.device.GetDeviceRemovedReason_text();
    say(format!("  device after all that: {device_ok}"));
    say(format!(
        "VERDICT func: accepted; unordered access beside cross-adapter {uav_ok}; raw root view in and out {raw_ok}; structured table views {table_ok}; CPU write seen at once {again_ok}; remap of a title view {remap_ok}; with no title view {bare_ok}; read-only title view {through_ok}; handle closed {closed_ok}"
    ));
}

trait DeviceText {
    #[allow(non_snake_case)]
    fn GetDeviceRemovedReason_text(&self) -> String;
}

impl DeviceText for ID3D12Device {
    fn GetDeviceRemovedReason_text(&self) -> String {
        // SAFETY: a plain query.
        match unsafe { self.GetDeviceRemovedReason() } {
            Ok(()) => "alive".to_owned(),
            Err(e) => format!("REMOVED {:#010x}", e.code().0),
        }
    }
}

/// A view of ours of a section, opened as a heap by address (renderer port 1).
fn view(gpu: &mut Gpu, adapter: &IDXGIAdapter3) {
    say("== view: our own view of a reserved, committed section opened with OpenExistingHeapFromAddress1");
    let Ok(device13) = gpu.device.cast::<ID3D12Device13>() else {
        say("no ID3D12Device13");
        return;
    };
    for (mb, flags) in [(64usize, mem::SEC_RESERVE), (256, mem::SEC_RESERVE)] {
        let start = State::now(adapter);
        let (section, _) = create_section((mb * MB) as u64, flags);
        let title_view = map_view(section, 0, mb * MB);
        // SAFETY: a view of a reserved section.
        let committed = unsafe { mem::VirtualAlloc(title_view as *const c_void, mb * MB, mem::MEM_COMMIT, mem::PAGE_READWRITE) };
        assert!(!committed.is_null());
        fill(title_view, 16 * MB / 4, 2);
        let s1 = State::now(adapter);
        say(format!("-- {mb} MB section, SEC_RESERVE, all committed through the title's view, 16 MB written: {}", s1.line(&start)));
        let ours = map_view(section, 0, mb * MB);
        let started = Instant::now();
        // SAFETY: the call takes an address and a size and checks both itself.
        let heap = unsafe { device13.OpenExistingHeapFromAddress1::<ID3D12Heap>(ours as *const c_void, mb * MB) };
        let took = started.elapsed().as_secs_f64() * 1000.0;
        let s2 = State::now(adapter);
        say(format!("  OpenExistingHeapFromAddress1(our view, {mb} MB): {} in {took:.1} ms; {}", hr(&heap), s2.line(&s1)));
        if let Ok(heap) = &heap {
            say(format!("  {}", describe(heap)));
            let buffer = place(&gpu.device, heap, 0, (mb * MB) as u64, D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            say(format!("  the whole as one buffer: {}", hr(&buffer)));
            if let Ok(b) = &buffer {
                let got = gpu.fetch(b, 0, 16 * MB);
                let ok = got.as_ref().is_ok_and(|g| g == &words(title_view, 16 * MB / 4).iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>());
                say(format!("  the card reads the title's view's bytes: {ok}"));
            }
            // What the title can still do to its own view.
            let unmapped = unmap_view(title_view);
            say(format!("  the title's own view unmapped with the heap standing on ours: {unmapped}"));
            let s3 = State::now(adapter);
            say(format!("  after the card read 16 MB: {}", s3.line(&s2)));
            drop(buffer);
        } else {
            unmap_view(title_view);
        }
        drop(heap);
        // The host lets a heap go a moment after its last reference.
        let _ = (0..500).any(|_| {
            let done = unmap_view(ours);
            if !done {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            done
        });
        // SAFETY: our handle.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
        say(format!("  released: {}", State::now(adapter).line(&start)));
    }
    for m in gpu.messages() {
        say(format!("  DEBUG LAYER: {m}"));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = args.is_empty();
    let wants = |name: &str| all || args.iter().any(|a| a == name);
    let (mut gpu, adapter, header) = Gpu::new(std::env::var_os("NO_DEBUG").is_none());
    say(header);
    say(State::now(&adapter).line(&State::default()));
    if wants("func") {
        func(&mut gpu, &adapter);
    }
    if wants("view") {
        view(&mut gpu, &adapter);
    }
    say(format!("device at the end: {}", gpu.device.GetDeviceRemovedReason_text()));
}
