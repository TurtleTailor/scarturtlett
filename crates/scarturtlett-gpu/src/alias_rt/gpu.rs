//! The Direct3D 12 side of targets on physical pages: the reserved texture, its
//! mapping, what a list records for a take-over, and the log line.
//!
//! The mapping (`UpdateTileMappings`) is made on the host's direct queue, as
//! `crate::tiles` does: it is ordered before every later submission on that
//! queue, so nothing waits for it on the CPU (the origin fork made it on a copy
//! queue and waited for it with the CPU).

use std::collections::{BTreeMap, HashMap};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use super::owner::{Footprint, ListTracker, Op, Owners, Touch};
use super::plan::{self, HeapKey, MapCall, PackedInfo, SubTiling, TileLayout};
use super::store::{Chunk, HeapError, HeapSource, Live, OverflowTiles, Private, Store};
use super::{
    Event, PageFact, Reason, Shape, Tiers, TILE_BYTES, check_overflow, check_pages, check_shape, note,
};
use crate::host::Host;
use crate::resource::HostTexture;

/// The page size of the views, in the title's address space.
const K64: usize = 64 << 10;

/// Makes the heaps: plain default heaps that hold any kind of resource (heap
/// tier 2), made the way the rest of the layer makes memory it waits for.
pub(crate) struct Heaps {
    device: ID3D12Device,
}

impl HeapSource for Heaps {
    type Heap = ID3D12Heap;

    fn make(&self, bytes: u64, label: &str) -> Result<ID3D12Heap, HeapError> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            // Tier 2: render targets, depth and unordered-access textures and
            // shader-read textures may all stand on the same tiles.
            Flags: crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: a plain heap creation; `desc` and `heap` are live locals.
        if let Err(e) = unsafe { self.device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            return Err(HeapError(format!("CreateHeap of {} MB: {e}", bytes >> 20)));
        }
        let heap = heap.ok_or_else(|| HeapError("CreateHeap gave no heap".into()))?;
        // Targets are read and written every frame: with
        // `VICTORY_RESIDENCY_PRIORITY=1` their heaps are kept on the card before
        // textures when it is full (a heap may be marked, a reserved texture
        // may not).
        crate::host::keep_high(&self.device, &heap);
        crate::host::resident(&self.device, &heap)
            .and_then(|()| crate::host::mapped(&self.device))
            .map_err(|e| HeapError(format!("a heap of {} MB did not become resident: {e}", bytes >> 20)))?;
        crate::host::name(&heap, || label.to_owned());
        Ok(heap)
    }
}

static STORE: OnceLock<Store<Heaps>> = OnceLock::new();

fn store_for(device: &ID3D12Device) -> &'static Store<Heaps> {
    STORE.get_or_init(|| Store::new(Heaps { device: device.clone() }))
}

/// The last writer of each page, over every list submitted.
static OWNERS: LazyLock<Mutex<Owners>> = LazyLock::new(|| Mutex::new(Owners::default()));

/// The host's resource heap tier and tiled resources tier, asked once.
fn tiers(device: &ID3D12Device) -> Tiers {
    static TIERS: OnceLock<Tiers> = OnceLock::new();
    *TIERS.get_or_init(|| {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a plain query into a struct of its own size.
        let asked = unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
        };
        let tiers = if asked.is_ok() {
            Tiers { heap: options.ResourceHeapTier.0, tiled: options.TiledResourcesTier.0 }
        } else {
            Tiers { heap: 0, tiled: 0 }
        };
        tracing::info!(
            heap_tier = tiers.heap,
            tiled_tier = tiers.tiled,
            supported = tiers.heap >= 2 && tiers.tiled >= 2,
            "render, depth and unordered-access textures on the title's physical pages (VICTORY_ALIAS_TARGETS=1)"
        );
        tiers
    })
}

/// How many times the title changed what its views show, to find out whether a
/// target was made across a change.
static REMAP_EPOCH: AtomicU64 = AtomicU64::new(0);

/// The targets by id, and the id of each by the address of each page, to find
/// the ones a change of the title's views touches.
#[derive(Default)]
struct Registry {
    by_id: HashMap<u64, Weak<Target>>,
    by_page: BTreeMap<usize, Vec<u64>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

/// The ids of targets made, for the registry.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the layer asks of the target besides its description.
pub(crate) struct Ask {
    /// The title's address of the target.
    pub(crate) address: usize,
    /// Its bytes in the title's layout.
    pub(crate) bytes: u64,
    /// A depth texture shaders also write: it has a colour twin.
    pub(crate) depth_with_twin: bool,
}

/// Why a target was given memory of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    /// It was read after another target wrote its pages.
    StaleRead,
    /// The title remapped the pages its address shows.
    Remapped,
}

/// What a target stands on now.
struct Standing {
    footprint: Arc<Footprint>,
    /// Kept so that the memory lives as long as the texture does.
    _chunks: Vec<Arc<Chunk<ID3D12Heap>>>,
    _overflow: Option<OverflowTiles<ID3D12Heap>>,
    _own: Option<Arc<Private<ID3D12Heap>>>,
}

/// A texture on physical pages and what keeps its memory: held by the host
/// texture, which it dies with.
pub(crate) struct Target {
    id: u64,
    address: usize,
    bytes: u64,
    tiles: u32,
    section: usize,
    /// The pages the title's views showed at the address when it was made, tile
    /// `i` on page `i` (past the texture's tiles they are not used).
    pages: Vec<u32>,
    plan: plan::Plan,
    standing: Mutex<Standing>,
    /// It has memory of its own: it shares nothing.
    private: AtomicBool,
    /// Never used: the tiles hold what their last owner left.
    fresh: AtomicBool,
    /// The title changed what its views show where this target stands: look
    /// again before the next use.
    dirty: AtomicBool,
    _live: Live,
}

impl Target {
    /// The pages the target stands on, as they are now.
    pub(crate) fn footprint(&self) -> Arc<Footprint> {
        Arc::clone(&self.standing.lock().unwrap_or_else(|e| e.into_inner()).footprint)
    }

    /// Whether the target has memory of its own.
    pub(crate) fn is_private(&self) -> bool {
        self.private.load(Ordering::Acquire)
    }

    /// Its first use was recorded for a submission: it is no longer fresh.
    fn take_fresh(&self) -> bool {
        let fresh = self.fresh.swap(false, Ordering::AcqRel);
        if fresh {
            note(Event::FirstUse);
        }
        fresh
    }

    /// The title changed what its views show at the target's address: before
    /// its next use it is looked at again ([`Target::revalidate`]).
    fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// Gives the target memory of its own: every tile is mapped to a heap no
    /// other target stands on. What the tiles held is gone (the target's
    /// contents were already gone, or its pages are another's now), as the
    /// title's next write or clear expects of new memory. True if it was made;
    /// false if it was private already or the host would not.
    pub(crate) fn demote(&self, texture: &ID3D12Resource, why: Why) -> bool {
        if self.is_private() {
            return false;
        }
        let Some(host) = crate::host::host() else {
            return false;
        };
        let made = self.demote_on(store_for(&host.device), host.queue(), &host.device, texture, why);
        if made {
            crate::host::tiles_mapped_on(host.queue());
        }
        made
    }

    fn demote_on(
        &self,
        store: &Store<Heaps>,
        queue: &ID3D12CommandQueue,
        device: &ID3D12Device,
        texture: &ID3D12Resource,
        why: Why,
    ) -> bool {
        let mut standing = self.standing.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_private() {
            return false;
        }
        let refused = |reason: Reason| {
            tracing::warn!(reason = reason.name(), tiles = self.tiles, "a target could not be given memory of its own: it keeps sharing");
            note(Event::DemotionFailed);
            false
        };
        let own = match store.private(self.tiles) {
            Ok(own) => own,
            Err(reason) => return refused(reason),
        };
        let targets: Vec<plan::Target<ID3D12Heap>> = (0..self.tiles)
            .map(|tile| plan::Target { key: HeapKey::Chunk(u32::MAX), tile, heap: own.heap().clone() })
            .collect();
        let calls = match plan::split_calls(&self.plan, &targets) {
            Ok(calls) => calls,
            Err(error) => return refused(error.reason()),
        };
        if let Err(reason) = map_calls(queue, device, texture, &calls) {
            return refused(reason);
        }
        *standing = Standing {
            footprint: Arc::new(Footprint::default()),
            _chunks: Vec::new(),
            _overflow: None,
            _own: Some(own),
        };
        self.private.store(true, Ordering::Release);
        self.fresh.store(false, Ordering::Release);
        store.note_demoted();
        note(match why {
            Why::StaleRead => Event::StaleDemoted,
            Why::Remapped => Event::RemapDemoted,
        });
        true
    }

    /// Looks again at what the title's views show where the target stands: if it
    /// is not the pages the target was mapped on, the target's tiles are some
    /// other target's now, and it is given memory of its own.
    fn revalidate(&self, texture: &ID3D12Resource) {
        let facts = crate::inplace::alias_pages(self.address, self.bytes as usize);
        let same = facts.len() == self.pages.len()
            && facts.iter().zip(&self.pages).all(|(fact, &page)| {
                fact.is_some_and(|f| f.section == self.section && f.page == page)
            });
        if !same {
            self.demote(texture, Why::Remapped);
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let mut registry = registry();
        registry.by_id.remove(&self.id);
        let pages = self.bytes.div_ceil(TILE_BYTES) as usize;
        for k in 0..pages {
            let key = self.address + k * K64;
            if let Some(ids) = registry.by_page.get_mut(&key) {
                ids.retain(|&id| id != self.id);
                if ids.is_empty() {
                    registry.by_page.remove(&key);
                }
            }
        }
    }
}

/// A texture made on physical pages.
pub(crate) struct Made {
    pub(crate) texture: ID3D12Resource,
    pub(crate) target: Arc<Target>,
}

/// Makes the texture of the target `desc` (the host's description of it) as a
/// reserved texture on the pages the title's views show at `ask.address`, or
/// says why not: the caller makes a committed texture, and the refusal is
/// counted.
pub(crate) fn try_create(
    host: &Host,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
    ask: &Ask,
) -> Result<Made, Reason> {
    let store = store_for(&host.device);
    let env = Env { store, device: &host.device, queue: host.queue(), tiers: tiers(&host.device) };
    let shape = Shape {
        address: ask.address as u64,
        bytes: ask.bytes,
        samples: desc.SampleDesc.Count,
        texture_2d: desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        depth_with_twin: ask.depth_with_twin,
    };
    // Said once the shape is known to be a candidate: the pages are read after.
    let made = create(&env, desc, state, clear, ask, shape, || {
        crate::inplace::alias_pages(ask.address, ask.bytes as usize)
    });
    match &made {
        Ok(_) => crate::host::tiles_mapped_on(host.queue()),
        Err(reason) => store.note_fallback(*reason),
    }
    made
}

/// What a creation needs of the host.
struct Env<'a> {
    store: &'a Store<Heaps>,
    device: &'a ID3D12Device,
    queue: &'a ID3D12CommandQueue,
    tiers: Tiers,
}

/// The creation, with the pages the title's views show given by `facts` (read
/// only once the target has passed the checks that need no page).
fn create(
    env: &Env<'_>,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
    ask: &Ask,
    shape: Shape,
    facts: impl FnOnce() -> Vec<Option<PageFact>>,
) -> Result<Made, Reason> {
    check_shape(&shape, env.tiers)?;
    let epoch = REMAP_EPOCH.load(Ordering::Acquire);
    let eligible = check_pages(&facts(), crate::watch::MANY_VIEWS)?;
    let texture = make_reserved(env.device, desc, state, clear)?;
    let layout = read_layout(env.device, &texture, desc);
    let over = check_overflow(layout.total_tiles, eligible.pages.len())?;
    // The plan is checked before anything is taken: a layout that does not add
    // up costs no memory.
    let plan = plan::build_plan(&layout).map_err(|error| error.reason())?;
    let mapped = (layout.total_tiles as usize).min(eligible.pages.len());
    let chunks = env.store.chunks_for(eligible.section, &eligible.pages[..mapped])?;
    let extra = env.store.take_overflow(over)?;
    // The tiles that have a page: tile `i` stands for page `i`; the rest stand
    // on overflow tiles.
    let mut targets: Vec<plan::Target<ID3D12Heap>> = Vec::with_capacity(layout.total_tiles as usize);
    for &page in &eligible.pages[..mapped] {
        let (index, slot) = (page / super::CHUNK_TILES, page % super::CHUNK_TILES);
        let chunk = chunks
            .binary_search_by_key(&index, |chunk| chunk.index())
            .map(|at| &chunks[at])
            .map_err(|_| Reason::NotViewMemory)?;
        targets.push(plan::Target { key: HeapKey::Chunk(index), tile: slot, heap: chunk.heap().clone() });
    }
    for tile in extra.tiles() {
        targets.push(plan::Target {
            key: HeapKey::Overflow(tile.heap_index),
            tile: tile.tile,
            heap: tile.heap.clone(),
        });
    }
    let calls = plan::split_calls(&plan, &targets).map_err(|error| error.reason())?;
    map_calls(env.queue, env.device, &texture, &calls)?;

    let footprint = Footprint::new(eligible.section, &eligible.pages[..mapped]);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let target = Arc::new(Target {
        id,
        address: ask.address,
        bytes: ask.bytes,
        tiles: layout.total_tiles,
        section: eligible.section,
        pages: eligible.pages.clone(),
        plan,
        standing: Mutex::new(Standing {
            footprint: Arc::new(footprint),
            _chunks: chunks,
            _overflow: Some(extra),
            _own: None,
        }),
        private: AtomicBool::new(false),
        fresh: AtomicBool::new(true),
        // The title changed its views while this target was being made: look
        // again at its first use.
        dirty: AtomicBool::new(REMAP_EPOCH.load(Ordering::Acquire) != epoch),
        _live: env.store.note_created(layout.total_tiles),
    });
    register(&target);
    Ok(Made { texture, target })
}

fn register(target: &Arc<Target>) {
    let mut registry = registry();
    registry.by_id.insert(target.id, Arc::downgrade(target));
    for k in 0..target.bytes.div_ceil(TILE_BYTES) as usize {
        registry.by_page.entry(target.address + k * K64).or_default().push(target.id);
    }
}

fn make_reserved(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    clear: Option<&D3D12_CLEAR_VALUE>,
) -> Result<ID3D12Resource, Reason> {
    let mut reserved = *desc;
    reserved.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    reserved.Alignment = 0;
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: a valid description and an optional clear value that live
    // through the call; `texture` is a live local.
    unsafe { device.CreateReservedResource(&reserved, state, clear.map(std::ptr::from_ref), &mut texture) }
        .map_err(|error| {
            tracing::debug!(%error, "a reserved texture was refused");
            Reason::ReservedFailed
        })?;
    texture.ok_or(Reason::ReservedFailed)
}

/// The tiling the host reports for a reserved texture.
fn read_layout(device: &ID3D12Device, texture: &ID3D12Resource, desc: &D3D12_RESOURCE_DESC) -> TileLayout {
    let mips = u32::from(desc.MipLevels.max(1));
    let slices =
        if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize.max(1)) };
    let mut total = 0u32;
    let mut packed = D3D12_PACKED_MIP_INFO::default();
    let mut shape = D3D12_TILE_SHAPE::default();
    let mut count = mips * slices;
    let mut tilings = vec![D3D12_SUBRESOURCE_TILING::default(); count as usize];
    // SAFETY: a live reserved texture, and room for `count` tilings.
    unsafe {
        device.GetResourceTiling(
            texture,
            Some(&mut total),
            Some(&mut packed),
            Some(&mut shape),
            Some(&mut count),
            0,
            tilings.as_mut_ptr(),
        );
    }
    tilings.truncate(count as usize);
    TileLayout {
        total_tiles: total,
        mips,
        slices,
        packed: PackedInfo {
            standard_mips: u32::from(packed.NumStandardMips),
            tail_tiles: packed.NumTilesForPackedMips,
            tail_start: packed.StartTileIndexInOverallResource,
        },
        tilings: tilings
            .iter()
            .map(|tiling| SubTiling {
                width: tiling.WidthInTiles,
                height: u32::from(tiling.HeightInTiles),
                depth: u32::from(tiling.DepthInTiles),
                start: tiling.StartTileIndexInOverallResource,
            })
            .collect(),
    }
}

/// Maps the tiles with `calls`, on `queue`.
fn map_calls(
    queue: &ID3D12CommandQueue,
    device: &ID3D12Device,
    texture: &ID3D12Resource,
    calls: &[MapCall<ID3D12Heap>],
) -> Result<(), Reason> {
    for call in calls {
        let coordinate =
            D3D12_TILED_RESOURCE_COORDINATE { X: call.x, Y: call.y, Z: call.z, Subresource: call.subresource };
        let region = D3D12_TILE_REGION_SIZE {
            NumTiles: call.tiles,
            UseBox: false.into(),
            Width: 0,
            Height: 0,
            Depth: 0,
        };
        let flags = vec![D3D12_TILE_RANGE_FLAG_NONE; call.runs.len()];
        let starts: Vec<u32> = call.runs.iter().map(|run| run.0).collect();
        let counts: Vec<u32> = call.runs.iter().map(|run| run.1).collect();
        // SAFETY: a live reserved texture and a live heap; the coordinate and
        // the region are live locals, and the three arrays hold one element for
        // each of the `runs.len()` ranges.
        unsafe {
            queue.UpdateTileMappings(
                texture,
                1,
                Some(&raw const coordinate),
                Some(&raw const region),
                &call.heap,
                call.runs.len() as u32,
                Some(flags.as_ptr()),
                Some(starts.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
    // The call has no result of its own: a device that went away says so here.
    // SAFETY: a plain query of a live device.
    if unsafe { device.GetDeviceRemovedReason() }.is_err() {
        return Err(Reason::MappingFailed);
    }
    Ok(())
}

/// The aliasing barrier that makes `texture` the live one of the memory it
/// shares (no resource named before it: whatever else stands there stops).
pub(crate) fn aliasing_barrier(texture: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                pResourceBefore: ManuallyDrop::new(None),
                // SAFETY: a borrowed pointer the barrier never releases; the
                // caller keeps the texture alive for the call.
                pResourceAfter: unsafe { std::mem::transmute_copy(texture) },
            }),
        },
    }
}

/// What a list holds of the uses of aliased targets.
pub(crate) type Tracker = Mutex<ListTracker<Arc<HostTexture>>>;

/// A list records a use of `copy` in host state `wanted`: whether it takes pages
/// over from another target of the same list at once.
pub(crate) fn used(tracker: &Tracker, copy: &Arc<HostTexture>, wanted: u32) -> Touch {
    let Some(target) = copy.alias.as_ref() else {
        return Touch::Quiet;
    };
    if target.is_private() {
        return Touch::Quiet;
    }
    if target.dirty.swap(false, Ordering::AcqRel) {
        target.revalidate(&copy.texture);
        if target.is_private() {
            return Touch::Quiet;
        }
    }
    // A draw asks for the state of every texture it uses, most often the one
    // the texture is in: nothing to learn from those.
    if tracker.lock().unwrap_or_else(|e| e.into_inner()).repeats(copy.serial, wanted) {
        return Touch::Quiet;
    }
    note(Event::Use);
    let footprint = target.footprint();
    let touch = tracker.lock().unwrap_or_else(|e| e.into_inner()).touch(copy.serial, copy, &footprint, wanted);
    if touch == Touch::Handoff {
        note(Event::TakeOverNow);
    }
    touch
}

/// Records, in `list`, what makes `texture` the live target in host state
/// `wanted`, `before` being the state it leaves (`None`: it is in `wanted`
/// already): the aliasing barrier, the transition, the discard
/// ([`super::owner::recipe`]).
pub(crate) fn record(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource, before: Option<u32>, wanted: u32) {
    record_with(list, texture, before, wanted, super::discards());
}

/// [`record`], with the discard asked for (`discard`) rather than the mode's.
fn record_with(
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    before: Option<u32>,
    wanted: u32,
    discard: bool,
) {
    for op in super::owner::recipe(before, wanted) {
        match op {
            Op::Alias => {
                note(Event::Barrier);
                // SAFETY: an open list and a live texture.
                unsafe { crate::barstat::rb(list, &[aliasing_barrier(texture)]) };
            }
            Op::Transition { before, after } => {
                let barrier = crate::host::transition(
                    texture,
                    D3D12_RESOURCE_STATES(before as i32),
                    D3D12_RESOURCE_STATES(after as i32),
                );
                // SAFETY: as above.
                unsafe { crate::barstat::rb(list, &[barrier]) };
            }
            Op::Discard => {
                if !discard {
                    continue;
                }
                note(Event::Discard);
                // SAFETY: as above; the texture is in a state that allows it
                // (`recipe` discards only in those).
                unsafe { list.DiscardResource(texture, None) };
            }
        }
    }
}

/// What the submission of a list found.
#[derive(Default)]
pub(crate) struct Resolution {
    /// The targets whose first use in the list takes pages over (or is their
    /// first use at all): an aliasing barrier before the list, and a discard
    /// after the transition into the state the list starts them in.
    pub(crate) take_overs: Vec<Arc<HostTexture>>,
    /// Targets that were read after another wrote their pages and now have memory
    /// of their own: an aliasing barrier, no discard (the tiles are new).
    pub(crate) demoted: Vec<Arc<HostTexture>>,
}

/// At the submission of a list: the take-overs and stale reads its first uses
/// make against what earlier lists left, in the order the lists run.
pub(crate) fn resolve(tracker: &Tracker) -> Resolution {
    let tracker = tracker.lock().unwrap_or_else(|e| e.into_inner());
    if !tracker.has_work() {
        return Resolution::default();
    }
    let resolved = {
        let mut owners = OWNERS.lock().unwrap_or_else(|e| e.into_inner());
        tracker.resolve(
            &mut owners,
            |copy| copy.alias.as_ref().is_some_and(|target| !target.is_private()),
            |copy| copy.alias.as_ref().is_some_and(|target| target.take_fresh()),
        )
    };
    let mut out = Resolution::default();
    for c in resolved.stale {
        let copy = c.handle;
        note(Event::StaleSeen);
        // (The origin fork's mode keeps the tiles shared and only counts.)
        if super::demotes() && copy.alias.as_ref().is_some_and(|target| target.demote(&copy.texture, Why::StaleRead)) {
            out.demoted.push(copy);
        }
    }
    for c in resolved.barriers {
        if c.handle.alias.as_ref().is_some_and(|target| target.is_private()) {
            continue;
        }
        note(Event::TakeOverLater);
        note(Event::Barrier);
        out.take_overs.push(c.handle);
    }
    for _ in &out.demoted {
        note(Event::Barrier);
    }
    out
}

/// The title changed what its views show at `[at, at + len)`: the targets that
/// stand there are looked at again before they are next used.
pub(crate) fn remapped(at: usize, len: usize) {
    if !super::demotes() {
        return;
    }
    REMAP_EPOCH.fetch_add(1, Ordering::AcqRel);
    let first = at & !(K64 - 1);
    let end = at.saturating_add(len);
    // The targets are named under the registry's lock and let go of outside it:
    // the last name of a target that is going is dropped here, and dropping a
    // target takes the lock.
    let hit: Vec<Arc<Target>> = {
        let registry = registry();
        if registry.by_id.is_empty() {
            return;
        }
        registry
            .by_page
            .range(first..end)
            .flat_map(|(_, ids)| ids)
            .filter_map(|id| registry.by_id.get(id).and_then(Weak::upgrade))
            .collect()
    };
    for target in &hit {
        target.mark_dirty();
    }
}

/// The title freed the section: its chunks go, and what was known of its pages.
pub(crate) fn section_gone(section: usize) {
    let Some(store) = STORE.get() else {
        return;
    };
    OWNERS.lock().unwrap_or_else(|e| e.into_inner()).section_gone(section);
    store.section_gone(section);
}

/// The title freed pages of a section (`XMemFreePhysicalPages`): a chunk with
/// none of its pages left goes.
pub(crate) fn pages_freed(section: usize, pages: &[u32]) {
    if let Some(store) = STORE.get() {
        store.pages_freed(section, pages);
    }
}

/// The card's bytes the targets hold in chunks, overflow heaps and heaps of
/// their own (those of a texture of this kind are counted here, not in the
/// host textures' bytes).
pub(crate) fn allocated_bytes() -> u64 {
    STORE.get().map_or(0, |store| store.stats().physical_bytes())
}

/// The line of the log, once a second while the switch is on.
pub(crate) fn line(frames: f64) {
    let since = super::take_line_events();
    if !super::on() {
        return;
    }
    let stats = STORE.get().map(Store::stats).unwrap_or_default();
    tracing::info!("{}", super::line_text(super::mode(), &stats, &since, frames));
}

#[cfg(test)]
mod tests;
