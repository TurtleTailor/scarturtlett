//! The card's memory behind the pages of the title's pool.
//!
//! A page of the title's pool that a target is mapped onto needs 64 KiB of the
//! card's memory that stays the same whichever address shows the page, so that
//! targets that share a page on the console share its memory here. The store
//! makes that memory in **chunks** of 256 tiles (16 MiB), keyed by the section
//! the title made for the pages and the page's place in it (page `n` is in chunk
//! `n / 256`, slot `n % 256`; section handles and page numbers are what
//! `crate::inplace` already keys the title's views by).
//!
//! - Heaps are made with no lock held; two threads that make the same chunk keep
//!   the first one's and drop the other's.
//! - A chunk is kept while one of its pages is served and the title has not freed
//!   it: [`Store::pages_freed`] clears pages one by one (the runtime's
//!   `XMemFreePhysicalPages`), [`Store::section_gone`] drops every chunk of a
//!   section. A texture holds the chunks it stands on (the `Arc`s
//!   [`Store::chunks_for`] gives out), so the memory lives as long as the texture
//!   does, whatever the title does with the pages.
//! - Tiles of a host texture beyond the pages the title shows for it (the host's
//!   layout pads where the console's does not) come from **overflow** heaps of 64
//!   tiles, taken tile by tile and given back when the texture goes.
//! - A target that must not share (a stale read, `owner.rs`) is given a heap of
//!   its own, the committed texture's memory ([`Store::private`]).
//!
//! Counters read what is alive, so that they agree with what the card holds.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::{CHUNK_BYTES, CHUNK_TILES, OVERFLOW_CHUNK_BYTES, OVERFLOW_CHUNK_TILES, Reason, TILE_BYTES};

/// The host refused to make a heap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeapError(pub(crate) String);

impl fmt::Display for HeapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What makes the heaps. `Heap` is a cheap handle: a clone names the same heap.
pub(crate) trait HeapSource: Send + Sync {
    type Heap: Clone + Send + Sync;

    /// A heap of `bytes` bytes of the card's memory that any texture may be
    /// mapped onto. `label` is for the debug layer.
    fn make(&self, bytes: u64, label: &str) -> Result<Self::Heap, HeapError>;
}

const REASONS: usize = Reason::ALL.len();

/// What the store counts: what is alive, and since the start.
#[derive(Default)]
pub(crate) struct Counters {
    /// Chunks alive (in the store or only held by textures), and made in all.
    chunks: AtomicU64,
    chunks_made: AtomicU64,
    /// Chunks let go because the title freed their pages.
    chunks_released: AtomicU64,
    /// Overflow heaps alive, and the overflow tiles in use.
    overflow_heaps: AtomicU64,
    overflow_tiles: AtomicU64,
    /// Heaps of a target's own, alive (count, bytes), and made in all.
    private_heaps: AtomicU64,
    private_bytes: AtomicU64,
    private_made: AtomicU64,
    /// Targets made on shared tiles: alive (those that went to a heap of their
    /// own since count too, [`Stats::shared`] tells them apart), made in all, and
    /// the bytes of the tiles they span.
    alive: AtomicU64,
    made: AtomicU64,
    alive_bytes: AtomicU64,
    /// Targets whose tiles went from shared to a heap of their own.
    demoted: AtomicU64,
    fallbacks: [AtomicU64; REASONS],
}

/// What [`Store::stats`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Stats {
    pub(crate) chunks: u64,
    pub(crate) chunks_made: u64,
    pub(crate) chunks_released: u64,
    pub(crate) overflow_heaps: u64,
    pub(crate) overflow_tiles: u64,
    pub(crate) private_heaps: u64,
    pub(crate) private_bytes: u64,
    pub(crate) private_made: u64,
    pub(crate) alive: u64,
    pub(crate) made: u64,
    pub(crate) alive_bytes: u64,
    pub(crate) demoted: u64,
    pub(crate) fallbacks: [u64; REASONS],
}

impl Stats {
    /// The card's bytes the targets hold: chunks, overflow heaps, private heaps.
    pub(crate) fn physical_bytes(&self) -> u64 {
        self.chunks * CHUNK_BYTES + self.overflow_heaps * OVERFLOW_CHUNK_BYTES + self.private_bytes
    }

    /// The targets that stand on shared tiles now.
    pub(crate) fn shared(&self) -> u64 {
        self.alive.saturating_sub(self.private_heaps)
    }

    /// What the targets would hold as committed textures, one each: the tiles
    /// they span, shared or not.
    pub(crate) fn committed_bytes(&self) -> u64 {
        self.alive_bytes
    }

    /// The bytes saved against a committed texture for each target.
    pub(crate) fn saved_bytes(&self) -> u64 {
        self.committed_bytes().saturating_sub(self.physical_bytes())
    }

    pub(crate) fn fallbacks_total(&self) -> u64 {
        self.fallbacks.iter().sum()
    }

    pub(crate) fn fallbacks_for(&self, reason: Reason) -> u64 {
        self.fallbacks[reason.slot()]
    }
}

/// One chunk of the card's memory: the heap of 256 tiles for chunk `index` of
/// `section`.
pub(crate) struct Chunk<H> {
    index: u32,
    heap: H,
    counters: Arc<Counters>,
}

impl<H> Chunk<H> {
    pub(crate) fn index(&self) -> u32 {
        self.index
    }

    pub(crate) fn heap(&self) -> &H {
        &self.heap
    }
}

impl<H> Drop for Chunk<H> {
    fn drop(&mut self) {
        self.counters.chunks.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A chunk in the store and the pages of it that are being served.
struct Slot<H> {
    chunk: Arc<Chunk<H>>,
    /// One bit per tile: a page there was given to a texture and not freed since.
    claimed: [u64; CHUNK_TILES as usize / 64],
}

impl<H> Slot<H> {
    fn claim(&mut self, slot: u32) {
        self.claimed[slot as usize / 64] |= 1 << (slot % 64);
    }

    fn release(&mut self, slot: u32) {
        self.claimed[slot as usize / 64] &= !(1 << (slot % 64));
    }

    fn is_unused(&self) -> bool {
        self.claimed.iter().all(|word| *word == 0)
    }
}

/// An overflow heap.
struct OverflowHeap<H> {
    heap: H,
    counters: Arc<Counters>,
}

impl<H> Drop for OverflowHeap<H> {
    fn drop(&mut self) {
        self.counters.overflow_heaps.fetch_sub(1, Ordering::Relaxed);
    }
}

struct OverflowPool<H> {
    heaps: Vec<OverflowHeap<H>>,
    /// Free tiles as `(heap, tile)`; the next one to give is the last.
    free: Vec<(usize, u32)>,
}

/// One tile of an overflow heap.
#[derive(Clone)]
pub(crate) struct OverflowTile<H> {
    pub(crate) heap_index: usize,
    pub(crate) tile: u32,
    pub(crate) heap: H,
}

/// Overflow tiles a texture holds. Dropping them gives them back to the pool.
pub(crate) struct OverflowTiles<H> {
    pool: Arc<Mutex<OverflowPool<H>>>,
    counters: Arc<Counters>,
    tiles: Vec<OverflowTile<H>>,
}

impl<H> OverflowTiles<H> {
    pub(crate) fn tiles(&self) -> &[OverflowTile<H>] {
        &self.tiles
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.tiles.len()
    }
}

impl<H> Drop for OverflowTiles<H> {
    fn drop(&mut self) {
        if self.tiles.is_empty() {
            return;
        }
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        // The tile that was taken first goes back last, so it is given first.
        pool.free.extend(self.tiles.iter().rev().map(|t| (t.heap_index, t.tile)));
        self.counters.overflow_tiles.fetch_sub(self.tiles.len() as u64, Ordering::Relaxed);
    }
}

/// A heap of a target's own: all its tiles, from tile 0.
pub(crate) struct Private<H> {
    heap: H,
    bytes: u64,
    counters: Arc<Counters>,
}

impl<H> Private<H> {
    pub(crate) fn heap(&self) -> &H {
        &self.heap
    }
}

impl<H> Drop for Private<H> {
    fn drop(&mut self) {
        self.counters.private_heaps.fetch_sub(1, Ordering::Relaxed);
        self.counters.private_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// A target on shared tiles is alive while this is.
pub(crate) struct Live {
    counters: Arc<Counters>,
    bytes: u64,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.counters.alive.fetch_sub(1, Ordering::Relaxed);
        self.counters.alive_bytes.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// The card's memory behind the pages that targets are mapped onto.
pub(crate) struct Store<S: HeapSource> {
    source: S,
    chunks: Mutex<HashMap<(usize, u32), Slot<S::Heap>>>,
    overflow: Arc<Mutex<OverflowPool<S::Heap>>>,
    counters: Arc<Counters>,
}

impl<S: HeapSource> Store<S> {
    pub(crate) fn new(source: S) -> Self {
        Self {
            source,
            chunks: Mutex::new(HashMap::new()),
            overflow: Arc::new(Mutex::new(OverflowPool { heaps: Vec::new(), free: Vec::new() })),
            counters: Arc::new(Counters::default()),
        }
    }

    fn chunks(&self) -> MutexGuard<'_, HashMap<(usize, u32), Slot<S::Heap>>> {
        self.chunks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn make_heap(&self, bytes: u64, label: &str) -> Result<S::Heap, Reason> {
        self.source.make(bytes, label).map_err(|error| {
            tracing::warn!(%error, bytes, label, "a heap for targets on physical pages was refused");
            Reason::HeapFailed
        })
    }

    /// The chunks that hold `pages` of `section`, made when they do not exist:
    /// one for each distinct chunk, in the order of their numbers. The pages are
    /// marked as served, so that the chunks stay until the pages are freed. If a
    /// heap is refused no chunk made by this call is kept.
    pub(crate) fn chunks_for(&self, section: usize, pages: &[u32]) -> Result<Vec<Arc<Chunk<S::Heap>>>, Reason> {
        let mut wanted: Vec<(u32, u32)> =
            pages.iter().map(|&page| (page / CHUNK_TILES, page % CHUNK_TILES)).collect();
        wanted.sort_unstable();
        let mut indexes: Vec<u32> = wanted.iter().map(|&(chunk, _)| chunk).collect();
        indexes.dedup();
        let mut found: HashMap<u32, Arc<Chunk<S::Heap>>> = HashMap::new();
        let mut missing: Vec<u32> = Vec::new();
        {
            let chunks = self.chunks();
            for &index in &indexes {
                match chunks.get(&(section, index)) {
                    Some(slot) => {
                        found.insert(index, Arc::clone(&slot.chunk));
                    }
                    None => missing.push(index),
                }
            }
        }
        // Heaps are made with no lock held: a call to the host can take long.
        let mut made: Vec<(u32, Arc<Chunk<S::Heap>>)> = Vec::with_capacity(missing.len());
        for index in missing {
            let heap = self.make_heap(CHUNK_BYTES, &format!("render target chunk {index} of section {section:#x}"))?;
            self.counters.chunks.fetch_add(1, Ordering::Relaxed);
            self.counters.chunks_made.fetch_add(1, Ordering::Relaxed);
            made.push((
                index,
                Arc::new(Chunk { index, heap, counters: Arc::clone(&self.counters) }),
            ));
        }
        let mut chunks = self.chunks();
        for (index, chunk) in made {
            // Another thread may have made the same chunk meanwhile: its chunk
            // stays and ours is dropped.
            let slot = chunks.entry((section, index)).or_insert_with(|| Slot {
                chunk: Arc::clone(&chunk),
                claimed: [0; CHUNK_TILES as usize / 64],
            });
            found.insert(index, Arc::clone(&slot.chunk));
        }
        for &(chunk, slot) in &wanted {
            if let Some(held) = chunks.get_mut(&(section, chunk)) {
                held.claim(slot);
            }
        }
        drop(chunks);
        Ok(indexes.into_iter().filter_map(|index| found.remove(&index)).collect())
    }

    /// The title freed `pages` of `section`: they are no longer served, and a
    /// chunk with no page left is let go (its memory goes when the last texture
    /// mapped on it does). Pages that were never served are ignored.
    pub(crate) fn pages_freed(&self, section: usize, pages: &[u32]) {
        let mut gone: Vec<Slot<S::Heap>> = Vec::new();
        {
            let mut chunks = self.chunks();
            for &page in pages {
                let key = (section, page / CHUNK_TILES);
                if let Some(slot) = chunks.get_mut(&key) {
                    slot.release(page % CHUNK_TILES);
                    if slot.is_unused()
                        && let Some(slot) = chunks.remove(&key)
                    {
                        gone.push(slot);
                    }
                }
            }
        }
        self.counters.chunks_released.fetch_add(gone.len() as u64, Ordering::Relaxed);
        // A heap goes away with no lock held.
        drop(gone);
    }

    /// The title freed the whole section (its last page and view): every chunk of
    /// it is let go.
    pub(crate) fn section_gone(&self, section: usize) {
        let gone: Vec<Slot<S::Heap>> = {
            let mut chunks = self.chunks();
            let keys: Vec<(usize, u32)> = chunks.keys().filter(|k| k.0 == section).copied().collect();
            keys.into_iter().filter_map(|k| chunks.remove(&k)).collect()
        };
        self.counters.chunks_released.fetch_add(gone.len() as u64, Ordering::Relaxed);
        drop(gone);
    }

    /// `count` tiles that no page stands behind, from the overflow heaps; more
    /// heaps are made when the pool has too few. If a heap cannot be made, no
    /// tile of this call is kept.
    pub(crate) fn take_overflow(&self, count: u32) -> Result<OverflowTiles<S::Heap>, Reason> {
        let mut taken = OverflowTiles {
            pool: Arc::clone(&self.overflow),
            counters: Arc::clone(&self.counters),
            tiles: Vec::with_capacity(count as usize),
        };
        while taken.tiles.len() < count as usize {
            {
                let mut pool = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
                while taken.tiles.len() < count as usize {
                    let Some((heap_index, tile)) = pool.free.pop() else {
                        break;
                    };
                    let heap = pool.heaps[heap_index].heap.clone();
                    taken.tiles.push(OverflowTile { heap_index, tile, heap });
                    self.counters.overflow_tiles.fetch_add(1, Ordering::Relaxed);
                }
            }
            if taken.tiles.len() < count as usize {
                let heap = self.make_heap(OVERFLOW_CHUNK_BYTES, "render target overflow tiles")?;
                self.counters.overflow_heaps.fetch_add(1, Ordering::Relaxed);
                let mut pool = self.overflow.lock().unwrap_or_else(|e| e.into_inner());
                let index = pool.heaps.len();
                pool.heaps.push(OverflowHeap { heap, counters: Arc::clone(&self.counters) });
                // The first tile of the heap is the first to be given.
                pool.free.extend((0..OVERFLOW_CHUNK_TILES).rev().map(|tile| (index, tile)));
            }
        }
        Ok(taken)
    }

    /// A heap for all `tiles` tiles of one target, which no other target shares.
    pub(crate) fn private(&self, tiles: u32) -> Result<Arc<Private<S::Heap>>, Reason> {
        let bytes = u64::from(tiles) * TILE_BYTES;
        let heap = self.make_heap(bytes, "render target on memory of its own")?;
        self.counters.private_heaps.fetch_add(1, Ordering::Relaxed);
        self.counters.private_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.counters.private_made.fetch_add(1, Ordering::Relaxed);
        Ok(Arc::new(Private { heap, bytes, counters: Arc::clone(&self.counters) }))
    }

    /// A target of `tiles` tiles was made on shared tiles; it counts as alive
    /// until the guard is dropped (a target that goes to a heap of its own keeps
    /// its guard: it still stands for what a committed texture would hold).
    pub(crate) fn note_created(&self, tiles: u32) -> Live {
        let bytes = u64::from(tiles) * TILE_BYTES;
        self.counters.alive.fetch_add(1, Ordering::Relaxed);
        self.counters.made.fetch_add(1, Ordering::Relaxed);
        self.counters.alive_bytes.fetch_add(bytes, Ordering::Relaxed);
        Live { counters: Arc::clone(&self.counters), bytes }
    }

    /// A target gave up its shared tiles for a heap of its own.
    pub(crate) fn note_demoted(&self) {
        self.counters.demoted.fetch_add(1, Ordering::Relaxed);
    }

    /// A target was offered and made as a committed texture instead.
    pub(crate) fn note_fallback(&self, reason: Reason) {
        self.counters.fallbacks[reason.slot()].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn stats(&self) -> Stats {
        let c = &self.counters;
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        Stats {
            chunks: load(&c.chunks),
            chunks_made: load(&c.chunks_made),
            chunks_released: load(&c.chunks_released),
            overflow_heaps: load(&c.overflow_heaps),
            overflow_tiles: load(&c.overflow_tiles),
            private_heaps: load(&c.private_heaps),
            private_bytes: load(&c.private_bytes),
            private_made: load(&c.private_made),
            alive: load(&c.alive),
            made: load(&c.made),
            alive_bytes: load(&c.alive_bytes),
            demoted: load(&c.demoted),
            fallbacks: std::array::from_fn(|i| load(&c.fallbacks[i])),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// Heaps that are numbers, and a count of how many were made.
    #[derive(Default)]
    struct Fake {
        made: AtomicUsize,
        sizes: Mutex<Vec<u64>>,
        refuse_after: Mutex<Option<usize>>,
    }

    impl HeapSource for Arc<Fake> {
        type Heap = u64;

        fn make(&self, bytes: u64, _label: &str) -> Result<u64, HeapError> {
            let n = self.made.fetch_add(1, Ordering::SeqCst);
            if self.refuse_after.lock().unwrap().is_some_and(|after| n >= after) {
                return Err(HeapError("refused".into()));
            }
            self.sizes.lock().unwrap().push(bytes);
            Ok(n as u64 + 1000)
        }
    }

    fn store() -> (Store<Arc<Fake>>, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        (Store::new(Arc::clone(&fake)), fake)
    }

    #[test]
    fn pages_of_one_chunk_make_one_heap_of_sixteen_mib() {
        let (store, fake) = store();
        let held = store.chunks_for(7, &[0, 1, 2, 3]).unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].index(), 0);
        assert_eq!(*fake.sizes.lock().unwrap(), vec![CHUNK_BYTES]);
        let stats = store.stats();
        assert_eq!((stats.chunks, stats.physical_bytes()), (1, CHUNK_BYTES));
        // The same pages again, others of the same chunk: the heap is kept.
        let again = store.chunks_for(7, &[0, 1, 2, 3]).unwrap();
        let others = store.chunks_for(7, &[200, 201]).unwrap();
        assert_eq!(fake.made.load(Ordering::SeqCst), 1);
        assert_eq!(again[0].heap(), held[0].heap());
        assert_eq!(others[0].heap(), held[0].heap());
    }

    #[test]
    fn a_page_is_a_chunk_and_a_slot_and_sections_do_not_share_chunks() {
        let (store, _) = store();
        let held = store.chunks_for(1, &[CHUNK_TILES * 2 + 5, 3, CHUNK_TILES + 1, 4]).unwrap();
        assert_eq!(held.iter().map(|c| c.index()).collect::<Vec<_>>(), vec![0, 1, 2], "in order of number");
        let other = store.chunks_for(2, &[3]).unwrap();
        assert_ne!(other[0].heap(), held[0].heap(), "the same page number in another section is another page");
        assert_eq!(store.stats().chunks, 4);
    }

    #[test]
    fn a_refused_heap_is_a_reason_and_keeps_nothing() {
        let (store, fake) = store();
        *fake.refuse_after.lock().unwrap() = Some(1);
        let err = store.chunks_for(1, &[0, CHUNK_TILES]).err();
        assert_eq!(err, Some(Reason::HeapFailed));
        // (The first heap was made, then dropped with the call.)
        assert_eq!(store.stats().chunks, 0);
        assert_eq!(store.stats().physical_bytes(), 0);
    }

    #[test]
    fn freeing_the_pages_of_a_chunk_lets_it_go_and_the_last_texture_frees_the_memory() {
        let (store, _) = store();
        let held = store.chunks_for(1, &[0, 1]).unwrap();
        let more = store.chunks_for(1, &[2]).unwrap();
        drop(more);
        store.pages_freed(1, &[0, 1]);
        assert_eq!(store.stats().chunks_released, 0, "page 2 is still served");
        store.pages_freed(1, &[2]);
        let stats = store.stats();
        assert_eq!(stats.chunks_released, 1);
        assert_eq!(stats.chunks, 1, "a texture still stands on it");
        drop(held);
        assert_eq!(store.stats().chunks, 0);
        assert_eq!(store.stats().physical_bytes(), 0);
        // Pages never served, and freed twice, are ignored.
        store.pages_freed(1, &[500, 0]);
        assert_eq!(store.stats().chunks_released, 1);
    }

    #[test]
    fn a_chunk_asked_for_again_after_its_pages_were_freed_is_a_new_chunk() {
        let (store, fake) = store();
        drop(store.chunks_for(1, &[0]).unwrap());
        store.pages_freed(1, &[0]);
        drop(store.chunks_for(1, &[0]).unwrap());
        assert_eq!(fake.made.load(Ordering::SeqCst), 2);
        assert_eq!(store.stats().chunks_made, 2);
    }

    #[test]
    fn a_section_that_goes_takes_all_its_chunks_and_no_other() {
        let (store, _) = store();
        let a = store.chunks_for(1, &[0, CHUNK_TILES]).unwrap();
        let b = store.chunks_for(2, &[0]).unwrap();
        store.section_gone(1);
        assert_eq!(store.stats().chunks_released, 2);
        // Textures that stand on the chunks keep them.
        assert_eq!(store.stats().chunks, 3);
        drop(a);
        assert_eq!(store.stats().chunks, 1);
        store.pages_freed(2, &[0]);
        drop(b);
        assert_eq!(store.stats().chunks, 0);
    }

    #[test]
    fn two_threads_that_ask_for_one_chunk_end_with_one_heap_kept() {
        let (store, _) = store();
        let store = Arc::new(store);
        let barrier = Arc::new(std::sync::Barrier::new(4));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    store.chunks_for(9, &[1, 2]).unwrap()[0].heap().to_owned()
                })
            })
            .collect();
        let heaps: Vec<u64> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(heaps.windows(2).all(|w| w[0] == w[1]), "everyone got the heap that was kept: {heaps:?}");
        assert_eq!(store.stats().chunks, 1, "the losers' heaps were dropped");
    }

    #[test]
    fn overflow_tiles_come_from_heaps_of_four_mib_and_go_back_when_dropped() {
        let (store, fake) = store();
        let first = store.take_overflow(3).unwrap();
        assert_eq!(first.len(), 3);
        assert_eq!(*fake.sizes.lock().unwrap(), vec![OVERFLOW_CHUNK_BYTES]);
        assert_eq!(first.tiles().iter().map(|t| t.tile).collect::<Vec<_>>(), vec![0, 1, 2]);
        let stats = store.stats();
        assert_eq!((stats.overflow_heaps, stats.overflow_tiles), (1, 3));
        assert_eq!(stats.physical_bytes(), OVERFLOW_CHUNK_BYTES);
        drop(first);
        assert_eq!(store.stats().overflow_tiles, 0);
        // The tiles that came back are given again before a new heap is made.
        for _ in 0..50 {
            let again = store.take_overflow(3).unwrap();
            assert_eq!(again.tiles().iter().map(|t| t.tile).collect::<Vec<_>>(), vec![0, 1, 2]);
        }
        assert_eq!(fake.made.load(Ordering::SeqCst), 1);
        // More than a heap holds takes a second one.
        let big = store.take_overflow(OVERFLOW_CHUNK_TILES + 1).unwrap();
        assert_eq!(store.stats().overflow_heaps, 2);
        assert_eq!(big.len(), OVERFLOW_CHUNK_TILES as usize + 1);
    }

    #[test]
    fn a_heap_for_overflow_that_is_refused_keeps_no_tile() {
        let (store, fake) = store();
        *fake.refuse_after.lock().unwrap() = Some(0);
        assert_eq!(store.take_overflow(2).err(), Some(Reason::HeapFailed));
        assert_eq!(store.stats().overflow_tiles, 0);
    }

    #[test]
    fn a_private_heap_is_as_big_as_the_tiles_and_counts_while_it_lives() {
        let (store, fake) = store();
        let own = store.private(40).unwrap();
        assert_eq!(*fake.sizes.lock().unwrap(), vec![40 * TILE_BYTES]);
        let stats = store.stats();
        assert_eq!((stats.private_heaps, stats.private_bytes, stats.private_made), (1, 40 * TILE_BYTES, 1));
        assert_eq!(stats.physical_bytes(), 40 * TILE_BYTES);
        assert_eq!(*own.heap(), 1000);
        drop(own);
        let stats = store.stats();
        assert_eq!((stats.private_heaps, stats.private_bytes, stats.private_made), (0, 0, 1));
    }

    #[test]
    fn what_the_targets_would_hold_committed_is_their_tiles_and_the_saving_is_the_difference() {
        let (store, _) = store();
        let a = store.note_created(4);
        let b = store.note_created(4);
        let chunks = store.chunks_for(1, &[0, 1, 2, 3]).unwrap();
        let stats = store.stats();
        assert_eq!((stats.alive, stats.shared()), (2, 2));
        assert_eq!(stats.committed_bytes(), 8 * TILE_BYTES);
        assert_eq!(stats.physical_bytes(), CHUNK_BYTES);
        assert_eq!(stats.saved_bytes(), 0, "eight tiles on a chunk of 256 save nothing");
        // One of them goes to a heap of its own: still alive, no longer shared.
        let own = store.private(4).unwrap();
        let stats = store.stats();
        assert_eq!((stats.alive, stats.shared()), (2, 1));
        assert_eq!(stats.committed_bytes(), 8 * TILE_BYTES, "a committed texture would hold it all the same");
        drop((a, b, chunks, own));
        let stats = store.stats();
        assert_eq!((stats.alive, stats.made, stats.committed_bytes()), (0, 2, 0));
        // Many targets on few chunks do save.
        let many: Vec<_> = (0..100).map(|_| store.note_created(256)).collect();
        let _chunk = store.chunks_for(1, &[0]).unwrap();
        assert_eq!(store.stats().saved_bytes(), 99 * CHUNK_BYTES);
        drop(many);
    }

    #[test]
    fn every_fallback_is_counted_under_its_reason_and_demotions_apart() {
        let (store, _) = store();
        store.note_fallback(Reason::NotAliased);
        store.note_fallback(Reason::NotAliased);
        store.note_fallback(Reason::SectionTooBig);
        store.note_demoted();
        let stats = store.stats();
        assert_eq!(stats.fallbacks_for(Reason::NotAliased), 2);
        assert_eq!(stats.fallbacks_for(Reason::SectionTooBig), 1);
        assert_eq!(stats.fallbacks_for(Reason::TooSmall), 0);
        assert_eq!(stats.fallbacks_total(), 3);
        assert_eq!(stats.demoted, 1);
    }
}
