//! Targets on physical pages on the adapter, with the debug layer on: two
//! reserved textures are mapped onto the same tiles of one heap and take turns
//! being drawn to, with the aliasing barrier, the transition and the discard
//! that `crate::alias_rt::record` records between turns; a read after another's
//! write is given memory of its own; and the tiling of every shape the title
//! makes is planned with no tile left unmapped.
//!
//! Run it on a machine with a GPU:
//! `cargo test -p scarturtlett-gpu --lib alias_rt::gpu::tests -- --ignored --nocapture`.
//! On an adapter below heap tier 2 or tiled resources tier 2 it says so and
//! passes ("skipped by facts").

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use super::*;
use crate::alias_rt::owner::{COPY_DEST, DEPTH_WRITE, RENDER_TARGET, UNORDERED_ACCESS};
use crate::alias_rt::CHUNK_BYTES;

const SIDE: u64 = 256;
const BYTES: u64 = SIDE * SIDE * 4;
const PITCH: u32 = (SIDE * 4) as u32;
const COMMON: u32 = 0;
const COPY_SOURCE: u32 = 0x800;
const PIXEL_SHADER_RESOURCE: u32 = 0x80;

fn texture_desc(width: u64, height: u32, format: DXGI_FORMAT, mips: u16, array: u16, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: width,
        Height: height,
        DepthOrArraySize: array,
        MipLevels: mips,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    }
}

/// Pages `first..first + count` of section `section`, each shown at two
/// addresses.
fn facts(section: usize, first: u32, count: u32) -> Vec<Option<PageFact>> {
    (first..first + count)
        .map(|page| Some(PageFact { section, page, shown: 2, section_bytes: 256 << 20 }))
        .collect()
}

fn state(bits: u32) -> D3D12_RESOURCE_STATES {
    D3D12_RESOURCE_STATES(bits as i32)
}

struct Rig {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    store: Store<Heaps>,
    info: Option<ID3D12InfoQueue>,
}

impl Rig {
    fn new() -> Option<Rig> {
        let mut debug: Option<ID3D12Debug> = None;
        // SAFETY: the debug layer is asked for before the device exists.
        unsafe {
            if D3D12GetDebugInterface(&mut debug).is_ok()
                && let Some(debug) = &debug
            {
                debug.EnableDebugLayer();
            }
        }
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        if unsafe { D3D12CreateDevice(None::<&windows::core::IUnknown>, D3D_FEATURE_LEVEL_12_0, &mut device) }.is_err() {
            println!("skipped by facts: no Direct3D 12 device");
            return None;
        }
        let device = device?;
        let tiers = tiers(&device);
        println!("resource heap tier {}, tiled resources tier {}", tiers.heap, tiers.tiled);
        if tiers.heap < 2 || tiers.tiled < 2 {
            println!("skipped by facts: heap tier 2 and tiled tier 2 are needed");
            return None;
        }
        // SAFETY: plain queue creation.
        let queue: ID3D12CommandQueue = unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
        }
        .expect("a direct queue");
        let info = device.cast::<ID3D12InfoQueue>().ok();
        Some(Rig { store: Store::new(Heaps { device: device.clone() }), device, queue, info })
    }

    fn env(&self) -> Env<'_> {
        Env { store: &self.store, device: &self.device, queue: &self.queue, tiers: tiers(&self.device) }
    }

    fn make(
        &self,
        desc: &D3D12_RESOURCE_DESC,
        address: usize,
        bytes: u64,
        facts: Vec<Option<PageFact>>,
        clear: Option<&D3D12_CLEAR_VALUE>,
    ) -> Result<Made, Reason> {
        let ask = Ask { address, bytes, depth_with_twin: false };
        let shape = Shape {
            address: address as u64,
            bytes,
            samples: 1,
            texture_2d: true,
            depth_with_twin: false,
        };
        let made = create(&self.env(), desc, state(COMMON), clear, &ask, shape, || facts);
        if let Err(reason) = &made {
            self.store.note_fallback(*reason);
        }
        made
    }

    /// The debug layer's errors since the last call.
    fn errors(&self) -> Vec<String> {
        let Some(info) = &self.info else {
            return Vec::new();
        };
        let mut out = Vec::new();
        // SAFETY: plain queries of a live info queue; each message is read into
        // a buffer of the size the queue says.
        unsafe {
            for i in 0..info.GetNumStoredMessagesAllowedByRetrievalFilter() {
                let mut len = 0usize;
                if info.GetMessage(i, None, &mut len).is_err() {
                    continue;
                }
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if info.GetMessage(i, Some(message), &mut len).is_err() {
                    continue;
                }
                let message = &*message;
                if message.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                    let text = std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength.saturating_sub(1));
                    out.push(format!("{:?}: {}", message.Severity, String::from_utf8_lossy(text)));
                }
            }
            info.ClearStoredMessages();
        }
        out
    }
}

/// Rows of a texture of `SIDE` square RGBA8 texels, read into the buffer at
/// `offset`.
fn copy_out(list: &ID3D12GraphicsCommandList, readback: &ID3D12Resource, texture: &ID3D12Resource, offset: u64) {
    let destination = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(readback) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: offset,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: SIDE as u32,
                    Height: SIDE as u32,
                    Depth: 1,
                    RowPitch: PITCH,
                },
            },
        },
    };
    let source = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: both locations name live resources; the destination is a buffer
    // with room for the footprint.
    unsafe { list.CopyTextureRegion(&destination, 0, 0, 0, &source, None) };
}

fn transition_to(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, before: u32, after: u32) {
    // SAFETY: an open list and a live texture.
    unsafe { list.ResourceBarrier(&[crate::host::transition(texture, state(before), state(after))]) };
}

struct Lists {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
}

impl Lists {
    fn new(device: &ID3D12Device) -> Lists {
        // SAFETY: plain object creation on a live device.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None::<&ID3D12PipelineState>)
                .expect("a list");
            list.Close().expect("closed");
            Lists { allocator, list, fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence"), value: 0 }
        }
    }

    /// Records with `f`, runs it on `queue` and waits for the card.
    fn run(&mut self, queue: &ID3D12CommandQueue, f: impl FnOnce(&ID3D12GraphicsCommandList)) {
        // SAFETY: the card finished the last run (every run is waited for).
        unsafe {
            self.allocator.Reset().expect("allocator reset");
            self.list.Reset(&self.allocator, None::<&ID3D12PipelineState>).expect("list reset");
        }
        f(&self.list);
        // SAFETY: the list is open; the queue and the fence are ours.
        unsafe {
            self.list.Close().expect("closed");
            let base: ID3D12CommandList = self.list.cast().expect("a command list");
            queue.ExecuteCommandLists(&[Some(base)]);
            self.value += 1;
            queue.Signal(&self.fence, self.value).expect("signal");
            while self.fence.GetCompletedValue() < self.value {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

fn pixels(readback: &ID3D12Resource, offset: usize) -> Vec<u8> {
    let mut at: *mut std::ffi::c_void = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: 4 * BYTES as usize };
    // SAFETY: a readback buffer of four textures; the pointer is read for the
    // length of one texture and the buffer is unmapped at once.
    unsafe {
        readback.Map(0, Some(&range), Some(&raw mut at)).expect("map");
        let bytes = std::slice::from_raw_parts(at.cast::<u8>().add(offset), BYTES as usize).to_vec();
        readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        bytes
    }
}

fn is_color(bytes: &[u8], color: [u8; 4]) -> bool {
    let (pixels, rest) = bytes.as_chunks::<4>();
    rest.is_empty() && pixels.iter().all(|pixel| *pixel == color)
}

/// The shapes the title makes targets of, each planned by [`plan::build_plan`]
/// from what this adapter says of a reserved texture of it: every tile of the
/// texture is mapped exactly once.
fn check_plans(rig: &Rig) -> Vec<String> {
    let rt = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    let none = D3D12_RESOURCE_FLAG_NONE;
    let shapes: [(&str, D3D12_RESOURCE_DESC); 11] = [
        ("256x256 RGBA8, one mip", texture_desc(256, 256, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, rt)),
        ("1920x1080 RGBA8, one mip", texture_desc(1920, 1080, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, rt)),
        ("1920x1080 RGBA16F, one mip", texture_desc(1920, 1080, DXGI_FORMAT_R16G16B16A16_FLOAT, 1, 1, rt)),
        ("1024x1024 RGBA8, 11 mips", texture_desc(1024, 1024, DXGI_FORMAT_R8G8B8A8_UNORM, 11, 1, rt)),
        ("512x512 RGBA8, 10 mips, 6 slices", texture_desc(512, 512, DXGI_FORMAT_R8G8B8A8_UNORM, 10, 6, rt)),
        ("64x64 RGBA8, 7 mips (all tail)", texture_desc(64, 64, DXGI_FORMAT_R8G8B8A8_UNORM, 7, 1, rt)),
        ("64x64 RGBA8, 7 mips, 3 slices (all tail)", texture_desc(64, 64, DXGI_FORMAT_R8G8B8A8_UNORM, 7, 3, rt)),
        ("300x200 RGBA16F, 9 mips, 2 slices", texture_desc(300, 200, DXGI_FORMAT_R16G16B16A16_FLOAT, 9, 2, none)),
        ("1024x1024 D32, one mip", texture_desc(1024, 1024, DXGI_FORMAT_D32_FLOAT, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)),
        ("2048x2048 RGBA8, 12 mips, 4 slices", texture_desc(2048, 2048, DXGI_FORMAT_R8G8B8A8_UNORM, 12, 4, rt)),
        ("1000x700 RGBA8 UAV, 5 mips", texture_desc(1000, 700, DXGI_FORMAT_R8G8B8A8_UNORM, 5, 1, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)),
    ];
    let mut failed = Vec::new();
    for (name, desc) in shapes {
        let texture = match make_reserved(&rig.device, &desc, state(COMMON), None) {
            Ok(texture) => texture,
            Err(reason) => {
                failed.push(format!("{name}: the host refused it ({})", reason.name()));
                continue;
            }
        };
        let layout = read_layout(&rig.device, &texture, &desc);
        let verdict = match plan::build_plan(&layout) {
            Ok(plan) => format!("planned in {} entries", plan.entries.len()),
            Err(error) => {
                failed.push(format!("{name}: {error:?}"));
                format!("NOT planned: {error:?}")
            }
        };
        println!(
            "plan: {name}: {} tiles, {} mips x {} slices, {} standard mips, tail {} tiles at {}: {verdict}",
            layout.total_tiles, layout.mips, layout.slices, layout.packed.standard_mips, layout.packed.tail_tiles, layout.packed.tail_start
        );
    }
    failed
}

#[test]
#[ignore = "needs a GPU"]
fn targets_on_shared_tiles_take_turns_with_the_barrier_and_the_discard_and_a_stale_reader_goes_apart() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let _ = rig.errors();

    // Every tile of a texture of every shape the title makes is mapped.
    let failed = check_plans(&rig);
    assert!(failed.is_empty(), "plans that do not cover the texture: {failed:#?}");
    assert!(rig.errors().is_empty(), "the debug layer had something to say of the probe");

    // Two targets on four pages shown at two addresses.
    let desc = texture_desc(SIDE, SIDE as u32, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Anonymous: D3D12_CLEAR_VALUE_0 { Color: [0.0, 0.0, 0.0, 1.0] } };
    let a = rig.make(&desc, 0x2_0000_0000, BYTES, facts(1, 0, 4), Some(&clear)).expect("target A");
    let b = rig.make(&desc, 0x2_0010_0000, BYTES, facts(1, 0, 4), Some(&clear)).expect("target B");
    assert_eq!((a.target.tiles, b.target.tiles), (4, 4));
    let stats = rig.store.stats();
    println!("after creation: {stats:?}");
    assert_eq!((stats.shared(), stats.chunks, stats.physical_bytes()), (2, 1, CHUNK_BYTES), "one chunk holds both");
    assert_eq!(stats.committed_bytes(), 2 * BYTES);

    let rtvs: ID3D12DescriptorHeap;
    let readback: ID3D12Resource;
    // SAFETY: plain object creation on a live device.
    unsafe {
        rtvs = rig
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 3,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .expect("an RTV heap");
        let mut made: Option<ID3D12Resource> = None;
        rig.device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: 4 * BYTES,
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
            .expect("a readback buffer");
        readback = made.expect("made");
    }
    // SAFETY: a live heap.
    let first = unsafe { rtvs.GetCPUDescriptorHandleForHeapStart() };
    // SAFETY: a live device.
    let step = unsafe { rig.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) } as usize;
    let view = |n: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first.ptr + n * step };
    // SAFETY: live resources and valid descriptor handles in the heap.
    unsafe {
        rig.device.CreateRenderTargetView(&a.texture, None, view(0));
        rig.device.CreateRenderTargetView(&b.texture, None, view(1));
    }
    let mut lists = Lists::new(&rig.device);

    // List 1: A red; B takes over, green, read; A takes over again, blue, read.
    // The pages hold one target's bytes at a time.
    lists.run(&rig.queue, |list| {
        record_with(list, &a.texture, Some(COMMON), RENDER_TARGET, true);
        // SAFETY: an open list and a view of a live texture.
        unsafe { list.ClearRenderTargetView(view(0), &[1.0, 0.0, 0.0, 1.0], None) };
        record_with(list, &b.texture, Some(COMMON), RENDER_TARGET, true);
        // SAFETY: as above.
        unsafe { list.ClearRenderTargetView(view(1), &[0.0, 1.0, 0.0, 1.0], None) };
        transition_to(list, &b.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &b.texture, 0);
        // A is still in the render target state: the barrier and the discard.
        record_with(list, &a.texture, None, RENDER_TARGET, true);
        // SAFETY: as above.
        unsafe { list.ClearRenderTargetView(view(0), &[0.0, 0.0, 1.0, 1.0], None) };
        transition_to(list, &a.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &a.texture, BYTES);
        transition_to(list, &a.texture, COPY_SOURCE, PIXEL_SHADER_RESOURCE);
    });
    let errors = rig.errors();
    assert!(errors.is_empty(), "list 1: {errors:#?}");
    assert!(is_color(&pixels(&readback, 0), [0, 255, 0, 255]), "B reads what it drew");
    assert!(is_color(&pixels(&readback, BYTES as usize), [0, 0, 255, 255]), "A reads what it drew");

    // List 2: from the states the targets were left in (A as a shader reads
    // it, B as a copy reads it): the barrier, the transition, the discard.
    lists.run(&rig.queue, |list| {
        record_with(list, &b.texture, Some(COPY_SOURCE), RENDER_TARGET, true);
        // SAFETY: an open list and a view of a live texture.
        unsafe { list.ClearRenderTargetView(view(1), &[1.0, 1.0, 0.0, 1.0], None) };
        transition_to(list, &b.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &b.texture, 2 * BYTES);
        record_with(list, &a.texture, Some(PIXEL_SHADER_RESOURCE), RENDER_TARGET, true);
        // SAFETY: as above.
        unsafe { list.ClearRenderTargetView(view(0), &[0.0, 1.0, 1.0, 1.0], None) };
        transition_to(list, &a.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &a.texture, 3 * BYTES);
    });
    let errors = rig.errors();
    assert!(errors.is_empty(), "list 2: {errors:#?}");
    assert!(is_color(&pixels(&readback, 2 * BYTES as usize), [255, 255, 0, 255]), "B, from a copy state");
    assert!(is_color(&pixels(&readback, 3 * BYTES as usize), [0, 255, 255, 255]), "A, from a shader state");

    // B is read after A wrote its pages: it is given memory of its own. The two
    // no longer take each other's bytes.
    assert!(b.target.demote_on(&rig.store, &rig.queue, &rig.device, &b.texture, Why::StaleRead));
    assert!(b.target.is_private());
    assert!(!b.target.demote_on(&rig.store, &rig.queue, &rig.device, &b.texture, Why::StaleRead), "once");
    let stats = rig.store.stats();
    println!("after the demotion: {stats:?}");
    assert_eq!((stats.demoted, stats.private_heaps, stats.shared()), (1, 1, 1));
    assert_eq!(stats.private_bytes, 4 * TILE_BYTES);
    assert!(b.target.footprint().is_empty());
    lists.run(&rig.queue, |list| {
        // B's tiles are new: its barrier, then it is used as it was left.
        // SAFETY: an open list and live textures.
        unsafe { list.ResourceBarrier(&[aliasing_barrier(&b.texture)]) };
        transition_to(list, &b.texture, COPY_SOURCE, RENDER_TARGET);
        // SAFETY: a view of a live texture.
        unsafe { list.ClearRenderTargetView(view(1), &[1.0, 0.0, 0.0, 1.0], None) };
        transition_to(list, &b.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &b.texture, 0);
        // A, on the shared tiles, draws green: nothing of B's changes.
        record_with(list, &a.texture, Some(COPY_SOURCE), RENDER_TARGET, true);
        // SAFETY: as above.
        unsafe { list.ClearRenderTargetView(view(0), &[0.0, 1.0, 0.0, 1.0], None) };
        transition_to(list, &a.texture, RENDER_TARGET, COPY_SOURCE);
        copy_out(list, &readback, &a.texture, BYTES);
        copy_out(list, &readback, &b.texture, 2 * BYTES);
    });
    let errors = rig.errors();
    assert!(errors.is_empty(), "list 3: {errors:#?}");
    assert!(is_color(&pixels(&readback, 0), [255, 0, 0, 255]), "B is red");
    assert!(is_color(&pixels(&readback, BYTES as usize), [0, 255, 0, 255]), "A is green");
    assert!(is_color(&pixels(&readback, 2 * BYTES as usize), [255, 0, 0, 255]), "B is still red after A drew");

    // A depth target and an unordered-access target take over pages too: the
    // discard is recorded in the states Direct3D 12 allows it in.
    let depth_desc = texture_desc(SIDE, SIDE as u32, DXGI_FORMAT_D32_FLOAT, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    let depth_clear = D3D12_CLEAR_VALUE {
        Format: DXGI_FORMAT_D32_FLOAT,
        Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 1.0, Stencil: 0 } },
    };
    let d1 = rig.make(&depth_desc, 0x3_0000_0000, BYTES, facts(2, 16, 4), Some(&depth_clear)).expect("depth 1");
    let d2 = rig.make(&depth_desc, 0x3_0010_0000, BYTES, facts(2, 16, 4), Some(&depth_clear)).expect("depth 2");
    let uav_desc = texture_desc(SIDE, SIDE as u32, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let u1 = rig.make(&uav_desc, 0x4_0000_0000, BYTES, facts(3, 32, 4), None).expect("uav 1");
    let u2 = rig.make(&uav_desc, 0x4_0010_0000, BYTES, facts(3, 32, 4), None).expect("uav 2");
    // SAFETY: plain object creation; the views are of live textures.
    let dsvs: ID3D12DescriptorHeap = unsafe {
        rig.device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: 2,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
            .expect("a DSV heap")
    };
    // SAFETY: a live heap.
    let dsv_first = unsafe { dsvs.GetCPUDescriptorHandleForHeapStart() };
    // SAFETY: a live device.
    let dsv_step = unsafe { rig.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) } as usize;
    let dsv = |n: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv_first.ptr + n * dsv_step };
    // SAFETY: live textures and valid handles.
    unsafe {
        rig.device.CreateDepthStencilView(&d1.texture, None, dsv(0));
        rig.device.CreateDepthStencilView(&d2.texture, None, dsv(1));
    }
    lists.run(&rig.queue, |list| {
        record_with(list, &d1.texture, Some(COMMON), DEPTH_WRITE, true);
        // SAFETY: an open list and a view of a live texture.
        unsafe { list.ClearDepthStencilView(dsv(0), D3D12_CLEAR_FLAG_DEPTH, 0.25, 0, None) };
        record_with(list, &d2.texture, Some(COMMON), DEPTH_WRITE, true);
        // SAFETY: as above.
        unsafe { list.ClearDepthStencilView(dsv(1), D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None) };
        record_with(list, &d1.texture, None, DEPTH_WRITE, true);
        // SAFETY: as above.
        unsafe { list.ClearDepthStencilView(dsv(0), D3D12_CLEAR_FLAG_DEPTH, 0.75, 0, None) };
        // Unordered access: the discard is recorded in the unordered access state.
        record_with(list, &u1.texture, Some(COMMON), UNORDERED_ACCESS, true);
        record_with(list, &u2.texture, Some(COMMON), UNORDERED_ACCESS, true);
        record_with(list, &u1.texture, None, UNORDERED_ACCESS, true);
        // A copy into a target initialises it: barrier and transition, no discard.
        record_with(list, &u2.texture, Some(UNORDERED_ACCESS), COPY_DEST, true);
    });
    let errors = rig.errors();
    assert!(errors.is_empty(), "depth and unordered access: {errors:#?}");
    assert_eq!(rig.store.stats().chunks, 3, "one chunk for each section's pages");

    // Dropping the textures gives the memory back as the title frees the pages.
    drop((a, d1, d2, u1, u2));
    rig.store.section_gone(2);
    rig.store.section_gone(3);
    rig.store.pages_freed(1, &[0, 1, 2, 3]);
    let stats = rig.store.stats();
    println!("after the drops: {stats:?}");
    assert_eq!((stats.chunks, stats.chunks_released), (0, 3), "every chunk went with its pages (B stands on none)");
    drop(b);
    let stats = rig.store.stats();
    assert_eq!((stats.chunks, stats.private_heaps, stats.alive), (0, 0, 0));
    assert_eq!(stats.physical_bytes(), 0);
    assert!(stats.fallbacks_total() == 0, "{stats:?}");
    let errors = rig.errors();
    assert!(errors.is_empty(), "the end: {errors:#?}");
}

#[test]
#[ignore = "needs a GPU"]
fn a_target_that_is_refused_is_counted_by_its_reason_and_costs_no_memory() {
    let Some(rig) = Rig::new() else {
        return;
    };
    let _ = rig.errors();
    let desc = texture_desc(SIDE, SIDE as u32, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    // Nobody shows the pages a second time.
    let lone: Vec<Option<PageFact>> = (0..4).map(|page| Some(PageFact { section: 1, page, shown: 1, section_bytes: 1 << 28 })).collect();
    assert_eq!(rig.make(&desc, 0x2_0000_0000, BYTES, lone, None).err(), Some(Reason::NotAliased));
    // A page no view shows.
    let mut hole = facts(1, 0, 4);
    hole[2] = None;
    assert_eq!(rig.make(&desc, 0x2_0000_0000, BYTES, hole, None).err(), Some(Reason::NotViewMemory));
    // A texture of more tiles than its pages and the overflow allow.
    let big = texture_desc(4096, 4096, DXGI_FORMAT_R8G8B8A8_UNORM, 1, 1, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    assert_eq!(
        rig.make(&big, 0x2_0000_0000, BYTES, facts(1, 0, 4), None).err(),
        Some(Reason::TooManyOverflowTiles)
    );
    let stats = rig.store.stats();
    assert_eq!(stats.fallbacks_for(Reason::NotAliased), 1);
    assert_eq!(stats.fallbacks_for(Reason::NotViewMemory), 1);
    assert_eq!(stats.fallbacks_for(Reason::TooManyOverflowTiles), 1);
    assert_eq!((stats.chunks, stats.alive, stats.physical_bytes()), (0, 0, 0), "nothing was taken for a target that was refused");
    let errors = rig.errors();
    assert!(errors.is_empty(), "{errors:#?}");
}
