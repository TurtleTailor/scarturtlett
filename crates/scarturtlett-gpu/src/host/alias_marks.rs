//! The write marks behind `VICTORY_ALIAS_ONCE=1` (`crate::texture::alias_once`):
//! which alias copies a submission's preludes make, and which they leave out
//! because nothing wrote what they copy from or into since the same copy last
//! ran.
//!
//! Ported from fxceless/victory-fork PR 1015 (eb0d648), seen in
//! soldsawn/victory-nvidia-8gb, where the author measured 78 alias copies a
//! frame, 26-31 ms of the card's time on an RTX 4050 Laptop. Not measured
//! here with the option yet.
//!
//! Everything here is a plain table of numbers, so that the decision can be
//! tested without a card. What it is told, at submission, in the order the
//! lists go to the queue (the submission lock holds that order from the
//! prelude to `ExecuteCommandLists`, and every host list goes to the one
//! direct queue):
//!
//! - for each list, the pairs (source, view) whose copy its prelude would
//!   make, and the host copies the list writes;
//! - a pair is left out only when its copy ran in an earlier submission and
//!   no list since, the one that made the copy included (its writes come
//!   after its prelude), wrote the source or the view.
//!
//! Host copies are named by [`HostTexture::serial`](crate::resource::HostTexture),
//! which is never given to two of them (an address would be: a host copy let
//! go and another made where it stood). A host copy made again, or let go and
//! made later, is another number and finds no mark: its copy is made. Where
//! unsure the table forgets: a copy made once more only costs time, one left
//! out wrongly shows an old picture.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// The pairs remembered at most. Past it every mark is forgotten, which only
/// makes the next copy of each pair run (a title has some dozens of pairs).
const MOST_PAIRS: usize = 1024;

/// The resource states that write a texture (render target, unordered
/// access, depth write, stream out, copy destination, resolve destination),
/// and any bit not known to only read: unsure counts as a write.
pub(crate) fn writes_state(state: u32) -> bool {
    // Vertex and constant buffer, index buffer, depth read, non-pixel and
    // pixel shader resource, indirect argument, copy source, resolve source,
    // shading rate source.
    const READS: u32 = 0x1 | 0x2 | 0x20 | 0x40 | 0x80 | 0x200 | 0x800 | 0x2000 | 0x100_0000;
    state & !READS != 0
}

/// What the submissions so far made and wrote.
#[derive(Default)]
pub(crate) struct Marks {
    /// The number of the last submission that asked for a copy or wrote a
    /// copy that is watched.
    seq: u64,
    /// Each host copy a pair named, by serial: the last submission that
    /// wrote it (0: none seen since it is watched). Only these are kept: a
    /// write to any other copy changes no decision.
    written: HashMap<u64, u64>,
    /// The submission that last made each pair's copy, by (source, view).
    copied: HashMap<(u64, u64), u64>,
}

impl Marks {
    /// What the next submission's prelude does: for each of `pairs` (source,
    /// view; the copies the list left to its prelude, in order) whether the
    /// copy is made; `written` are the host copies the list writes. The
    /// submission is numbered, the copies made are marked, and then the
    /// writes (the list runs after its prelude).
    pub(crate) fn submit(&mut self, pairs: &[(u64, u64)], written: &[u64]) -> Vec<bool> {
        if pairs.is_empty() && written.is_empty() {
            return Vec::new();
        }
        self.seq += 1;
        let at = self.seq;
        if self.copied.len() > MOST_PAIRS {
            self.copied.clear();
            self.written.clear();
        }
        let run = pairs.iter().map(|&(source, view)| self.copy_needed(at, source, view)).collect();
        for &serial in written {
            self.wrote(at, serial);
        }
        run
    }

    /// Whether the copy of `source` into `view`, asked for by submission
    /// `at`, is made; if so it is marked as made at `at`.
    fn copy_needed(&mut self, at: u64, source: u64, view: u64) -> bool {
        let written = |marks: &Marks, serial| marks.written.get(&serial).copied().unwrap_or(0);
        let fresh = self
            .copied
            .get(&(source, view))
            .is_some_and(|&done| written(self, source) < done && written(self, view) < done);
        // Watched from now on; what was written before is in the copy about
        // to be made, or in the one that was.
        self.written.entry(source).or_insert(0);
        self.written.entry(view).or_insert(0);
        if !fresh {
            self.copied.insert((source, view), at);
        }
        !fresh
    }

    /// Submission `at` wrote host copy `serial`. Copies no pair names are
    /// not kept.
    fn wrote(&mut self, at: u64, serial: u64) {
        if let Some(last) = self.written.get_mut(&serial) {
            *last = at;
        }
    }

    /// Host copy `serial` is gone (let go or replaced): every pair it was in
    /// is forgotten.
    pub(crate) fn forget(&mut self, serial: u64) {
        if self.written.remove(&serial).is_some() {
            self.copied.retain(|&(source, view), _| source != serial && view != serial);
        }
    }

    /// Pairs remembered, for tests.
    #[cfg(test)]
    fn pairs(&self) -> usize {
        self.copied.len()
    }
}

static MARKS: Mutex<Option<Marks>> = Mutex::new(None);

/// Since the start: alias copies a prelude made, left out, and those that
/// stayed in their lists (the list touched the source or the view first).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// [`Marks::submit`] on the table every submission shares; counted.
pub(crate) fn at_submission(pairs: &[(u64, u64)], written: &[u64]) -> Vec<bool> {
    let run = MARKS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Marks::default).submit(pairs, written);
    let made = run.iter().filter(|&&made| made).count() as u64;
    COUNTS[0].fetch_add(made, Ordering::Relaxed);
    COUNTS[1].fetch_add(run.len() as u64 - made, Ordering::Relaxed);
    run
}

/// An alias copy stayed in its list.
pub(crate) fn kept_in_list() {
    COUNTS[2].fetch_add(1, Ordering::Relaxed);
}

/// Host copy `serial` is gone ([`Marks::forget`]). Best effort: if the table
/// is in use the entries stay until the pairs pass their limit (a copy is
/// dropped from anywhere, among them while the table is held).
pub(crate) fn gone(serial: u64) {
    if let Ok(mut marks) = MARKS.try_lock()
        && let Some(marks) = marks.as_mut()
    {
        marks.forget(serial);
    }
}

/// Made, left out, and kept in lists since the start.
pub(crate) fn counts() -> [u64; 3] {
    [0, 1, 2].map(|i| COUNTS[i].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: u64 = 10;
    const VIEW: u64 = 11;

    #[test]
    fn the_first_copy_of_a_pair_is_made() {
        let mut marks = Marks::default();
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
    }

    #[test]
    fn a_copy_is_left_out_when_nothing_wrote_the_source_since() {
        let mut marks = Marks::default();
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
        // Writes to other copies change nothing.
        assert_eq!(marks.submit(&[], &[99]), Vec::<bool>::new());
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[99]), [false]);
    }

    #[test]
    fn a_write_to_the_source_after_the_copy_makes_the_next_copy() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        // A later list writes the source (no copy asked of it).
        marks.submit(&[], &[SOURCE]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        // Made once, then left out again.
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
    }

    #[test]
    fn a_list_that_copies_in_its_prelude_and_writes_the_source_after_it_leaves_the_next_copy_to_be_made() {
        let mut marks = Marks::default();
        // The prelude runs before the list's own writes: the copy it made
        // does not have them.
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[SOURCE]), [true]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
    }

    #[test]
    fn a_write_before_the_copy_is_in_it() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        marks.submit(&[], &[SOURCE]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        // The write was before that copy: nothing since, so left out.
        marks.submit(&[], &[77]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
    }

    #[test]
    fn a_write_by_a_list_that_asks_for_nothing_is_still_seen() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        assert_eq!(marks.submit(&[], &[SOURCE]).len(), 0);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
    }

    #[test]
    fn the_views_of_one_source_are_independent() {
        let mut marks = Marks::default();
        let other = 12;
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        // A second view of the same source asked for later: its own first copy.
        assert_eq!(marks.submit(&[(SOURCE, other), (SOURCE, VIEW)], &[]), [true, false]);
        assert_eq!(marks.submit(&[(SOURCE, other), (SOURCE, VIEW)], &[]), [false, false]);
        // A write to one view says nothing of the other.
        marks.submit(&[], &[other]);
        assert_eq!(marks.submit(&[(SOURCE, other), (SOURCE, VIEW)], &[]), [true, false]);
        // A write to the source is for both.
        marks.submit(&[], &[SOURCE]);
        assert_eq!(marks.submit(&[(SOURCE, other), (SOURCE, VIEW)], &[]), [true, true]);
    }

    #[test]
    fn two_sources_into_views_do_not_mix() {
        let mut marks = Marks::default();
        let (second, second_view) = (20, 21);
        marks.submit(&[(SOURCE, VIEW), (second, second_view)], &[]);
        marks.submit(&[], &[second]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW), (second, second_view)], &[]), [false, true]);
    }

    #[test]
    fn a_source_let_go_is_forgotten_and_one_made_again_is_another_number() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        marks.forget(SOURCE);
        assert_eq!(marks.pairs(), 0);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        // Made again where it stood: not the same serial, no mark found.
        assert_eq!(marks.submit(&[(SOURCE + 100, VIEW)], &[]), [true]);
        assert_eq!(marks.submit(&[(SOURCE + 100, VIEW)], &[]), [false]);
        // The pairs are apart: the copy made for the new source says nothing
        // of the old one's, and the old one's mark stands as it was.
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
        marks.submit(&[], &[SOURCE]);
        assert_eq!(marks.submit(&[(SOURCE + 100, VIEW), (SOURCE, VIEW)], &[]), [false, true]);
    }

    #[test]
    fn a_view_let_go_forgets_its_pairs_only() {
        let mut marks = Marks::default();
        let (second, second_view) = (20, 21);
        marks.submit(&[(SOURCE, VIEW), (second, second_view)], &[]);
        marks.forget(VIEW);
        assert_eq!(marks.submit(&[(SOURCE, VIEW), (second, second_view)], &[]), [true, false]);
        // A serial no pair names is nothing to forget.
        marks.forget(12345);
        assert_eq!(marks.pairs(), 2);
    }

    #[test]
    fn another_writer_of_the_view_makes_the_next_copy() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        // An upload from title memory, a copy of the title's own, ...
        marks.submit(&[], &[VIEW]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
    }

    #[test]
    fn a_write_before_the_pair_was_asked_for_counts_for_nothing_but_the_first_copy_is_made() {
        let mut marks = Marks::default();
        marks.submit(&[], &[SOURCE, VIEW]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [false]);
    }

    #[test]
    fn writes_to_copies_no_pair_names_are_not_kept() {
        let mut marks = Marks::default();
        marks.submit(&[(SOURCE, VIEW)], &[]);
        let before = marks.written.len();
        for serial in 100..200 {
            marks.submit(&[], &[serial]);
        }
        assert_eq!(marks.written.len(), before);
    }

    #[test]
    fn past_the_limit_everything_is_forgotten_and_copies_are_made() {
        let mut marks = Marks::default();
        let pairs: Vec<(u64, u64)> = (0..MOST_PAIRS as u64).map(|i| (1000 + 2 * i, 1001 + 2 * i)).collect();
        assert!(marks.submit(&pairs, &[]).iter().all(|&made| made));
        assert!(marks.submit(&pairs, &[]).iter().all(|&made| !made));
        // One more pair than the table keeps: at the next submission all go
        // again.
        assert_eq!(marks.submit(&[(SOURCE, VIEW)], &[]), [true]);
        assert_eq!(marks.pairs(), MOST_PAIRS + 1);
        assert_eq!(marks.submit(&pairs[..3], &[]), [true, true, true]);
        assert_eq!(marks.pairs(), 3);
    }

    #[test]
    fn the_same_pair_twice_in_one_prelude_is_made_once() {
        let mut marks = Marks::default();
        assert_eq!(marks.submit(&[(SOURCE, VIEW), (SOURCE, VIEW)], &[]), [true, false]);
    }

    #[test]
    fn an_empty_submission_is_not_numbered() {
        let mut marks = Marks::default();
        marks.submit(&[], &[]);
        assert_eq!(marks.seq, 0);
        marks.submit(&[(SOURCE, VIEW)], &[]);
        assert_eq!(marks.seq, 1);
    }

    #[test]
    fn what_writes_a_texture() {
        // Render target, unordered access, depth write, stream out, copy
        // destination, resolve destination.
        for state in [0x4, 0x8, 0x10, 0x100, 0x400, 0x1000] {
            assert!(writes_state(state), "{state:#x} writes");
            // With reads beside it.
            assert!(writes_state(state | 0x40 | 0x80), "{state:#x} and reads writes");
        }
        // Common, vertex and constant buffer, index buffer, depth read,
        // shader resources, indirect argument, copy source, resolve source,
        // generic read, shading rate source.
        for state in [0, 0x1, 0x2, 0x20, 0x40, 0x80, 0x40 | 0x80, 0x200, 0x800, 0x2000, 0xac3, 0x100_0000, 0x20 | 0x80] {
            assert!(!writes_state(state), "{state:#x} only reads");
        }
        // A state not known: counted as a write.
        assert!(writes_state(0x2_0000));
        assert!(writes_state(0x40_0000));
    }

    #[test]
    fn the_shared_table_counts_what_it_made_and_left_out() {
        // (The table is shared by the whole test run: serials of its own.)
        let before = counts();
        let run = at_submission(&[(9_000_001, 9_000_002)], &[]);
        assert_eq!(run, [true]);
        assert_eq!(at_submission(&[(9_000_001, 9_000_002)], &[]), [false]);
        kept_in_list();
        let after = counts();
        assert_eq!([after[0] - before[0], after[1] - before[1], after[2] - before[2]], [1, 1, 1]);
        gone(9_000_001);
        assert_eq!(at_submission(&[(9_000_001, 9_000_002)], &[]), [true]);
    }

    /// The copies in preludes on a card, with `VICTORY_ALIAS_ONCE` (read
    /// once: so in a run of its own).
    #[test]
    fn alias_copies_in_preludes_follow_the_writes_on_a_card() {
        if crate::host::host().is_none() {
            return; // no host GPU
        }
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["host::alias_marks::tests::on_a_card_in_a_run_of_its_own", "--exact", "--ignored", "--nocapture"])
            .env("VICTORY_ALIAS_ONCE", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout).into_owned() + &String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success() && said.contains("1 passed"), "{said}");
    }

    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;

    /// The footprints of every subresource of `texture`, and the bytes they take.
    fn prints(
        host: &crate::host::Host,
        texture: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    ) -> (Vec<windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT>, u64) {
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: a live texture.
        let d = unsafe { texture.GetDesc() };
        let count = u32::from(d.MipLevels) * u32::from(d.DepthOrArraySize);
        let mut prints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut bytes = 0u64;
        // SAFETY: outputs for `count` subresources.
        unsafe { host.device.GetCopyableFootprints(&d, 0, count, 0, Some(prints.as_mut_ptr()), None, None, Some(&mut bytes)) };
        (prints, bytes)
    }

    /// The place of subresource `sub` of a texture, for a copy.
    fn of_sub(
        resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        sub: u32,
    ) -> windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
        use windows::Win32::Graphics::Direct3D12::*;
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
        }
    }

    /// The place of a footprint in a buffer, for a copy.
    fn of_print(
        resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        print: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    ) -> windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_COPY_LOCATION {
        use windows::Win32::Graphics::Direct3D12::*;
        D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: print },
        }
    }

    /// A list that writes every byte of title texture `texture`'s host copy
    /// as `pattern`, through the layer's own states.
    fn writing(host: &crate::host::Host, texture: crate::object::This, pattern: u8) -> crate::host::HostList {
        let list = host.new_list().unwrap();
        crate::list::ensure_state(&list, texture, COPY_DEST);
        let target = crate::resource::host_resource(texture).unwrap();
        let (prints, bytes) = prints(host, target);
        let (buffer, at, data) = list.upload(host, bytes).unwrap();
        // SAFETY: a mapping of `bytes` bytes.
        unsafe { std::ptr::write_bytes(data, pattern, bytes as usize) };
        // (The footprints are from 0; the range starts at `at` of its buffer.)
        let prints: Vec<_> = prints.iter().map(|p| windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: p.Offset + at, ..*p }).collect();
        for (i, print) in prints.iter().enumerate() {
            // SAFETY: an open list; live resources.
            unsafe { list.list.CopyTextureRegion(&of_sub(target, i as u32), 0, 0, 0, &of_print(&buffer, *print), None) };
        }
        list.close();
        list
    }

    /// What title texture `texture`'s host copy holds, read back (it is left
    /// as the states of a read leave it: a read is no write for the marks).
    fn read(host: &crate::host::Host, texture: crate::object::This) -> Vec<u8> {
        let list = host.new_list().unwrap();
        crate::list::ensure_state(&list, texture, COPY_SOURCE);
        let source = crate::resource::host_resource(texture).unwrap();
        let (prints, bytes) = prints(host, source);
        let back = host.read_back_buffer(bytes).unwrap();
        for (i, print) in prints.iter().enumerate() {
            // SAFETY: an open list; live resources.
            unsafe { list.list.CopyTextureRegion(&of_print(&back, *print), 0, 0, 0, &of_sub(source, i as u32), None) };
        }
        list.close();
        host.execute(&[&list]);
        let mut at = std::ptr::null_mut();
        // SAFETY: a read-back buffer of `bytes` bytes, the card done with it.
        unsafe {
            back.Map(0, None, Some(&mut at)).unwrap();
            let out = std::slice::from_raw_parts(at.cast::<u8>(), bytes as usize).to_vec();
            back.Unmap(0, None);
            out
        }
    }

    /// Writes `pattern` into the host copy of `texture` in a list that names
    /// no state of it: it moves from the state it rests in and back, so
    /// that no marks and no list see the write.
    fn behind_the_layers_back(host: &crate::host::Host, texture: crate::object::This, pattern: u8) {
        use windows::Win32::Graphics::Direct3D12::*;
        let copy = crate::resource::host_copy(texture).unwrap();
        let rests = D3D12_RESOURCE_STATES(copy.state.load(std::sync::atomic::Ordering::Relaxed) as i32);
        let list = host.new_list().unwrap();
        let (prints, bytes) = prints(host, &copy.texture);
        let (buffer, at, data) = list.upload(host, bytes).unwrap();
        let prints: Vec<_> = prints.iter().map(|p| windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: p.Offset + at, ..*p }).collect();
        // SAFETY: a mapping of `bytes` bytes; an open list; live resources.
        unsafe {
            std::ptr::write_bytes(data, pattern, bytes as usize);
            list.list.ResourceBarrier(&[crate::host::transition(&copy.texture, rests, D3D12_RESOURCE_STATE_COPY_DEST)]);
            for (i, print) in prints.iter().enumerate() {
                list.list.CopyTextureRegion(&of_sub(&copy.texture, i as u32), 0, 0, 0, &of_print(&buffer, *print), None);
            }
            list.list.ResourceBarrier(&[crate::host::transition(&copy.texture, D3D12_RESOURCE_STATE_COPY_DEST, rests)]);
        }
        list.close();
        host.execute(&[&list]);
    }

    /// A list that reads title texture `view` through the alias copy of `source`.
    fn aliasing(host: &crate::host::Host, view: crate::object::This, source: crate::object::This) -> crate::host::HostList {
        let list = host.new_list().unwrap();
        assert!(crate::texture::alias(&list, view, source), "the alias copy is made");
        list.close();
        list
    }

    /// The copies of one texture into a view of it in another format, on a
    /// card: made when the source was written since, left out when nothing
    /// wrote either since, in the order the lists go to the queue. (Two BC7
    /// textures stand for the pair; what `alias` copies is the same.)
    #[test]
    #[ignore = "run by alias_copies_in_preludes_follow_the_writes_on_a_card, which sets its variable"]
    fn on_a_card_in_a_run_of_its_own() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        let host = crate::host::host().expect("needs a card");
        assert!(crate::texture::alias_once());
        // 256x256 BC7, nine levels.
        let desc = [3u32, 0, 0, 0, 256, 0, 256, 0x9_0001, 98, 1, 0, 0x105, 0, 0];
        let whole = crate::resource::placed_bytes(&desc).unwrap();
        let placed = || {
            // SAFETY: memory of our own that stays.
            let at = unsafe { VirtualAlloc(std::ptr::null(), whole as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
            crate::resource::texture_at(at as u64, &desc).unwrap()
        };
        let (source, view) = (placed(), placed());
        crate::resource::want_whole(source);
        crate::resource::want_whole(view);
        let delta = |before: [u64; 3]| {
            let now = counts();
            [now[0] - before[0], now[1] - before[1], now[2] - before[2]]
        };
        let removed = || {
            // SAFETY: a plain query.
            unsafe { host.device.GetDeviceRemovedReason() }.is_ok()
        };

        // The source is written; the first read of the view copies it.
        host.execute(&[&writing(host, source, 0x11)]);
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [1, 0, 0], "made the first time");
        let (a, b) = (read(host, source), read(host, view));
        assert!(a[0] == 0x11 && a == b, "the view holds what the source does");

        // Something puts other bytes in the view with no state noted: the
        // next copy, left out, leaves them there (it did not run).
        behind_the_layers_back(host, view, 0x77);
        assert_eq!(read(host, view)[0], 0x77);
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [0, 1, 0], "left out: nothing wrote either texture");
        assert_eq!(read(host, view)[0], 0x77, "and it did not run");

        // The source is written: the copy is made again.
        host.execute(&[&writing(host, source, 0x22)]);
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [1, 0, 0]);
        let (a, b) = (read(host, source), read(host, view));
        assert!(a[0] == 0x22 && a == b);

        // In one submission, the write first and the read after it: the
        // copy is made, and has the new bytes.
        let was = counts();
        host.execute(&[&writing(host, source, 0x33), &aliasing(host, view, source)]);
        assert_eq!(delta(was), [1, 0, 0], "the order of the lists is the order of the marks");
        let (a, b) = (read(host, source), read(host, view));
        assert!(a[0] == 0x33 && a == b);

        // The read first, then the write: left out (nothing had written
        // since), and the view keeps the old bytes, as it would in order.
        let was = counts();
        host.execute(&[&aliasing(host, view, source), &writing(host, source, 0x44)]);
        assert_eq!(delta(was), [0, 1, 0]);
        assert_eq!(read(host, view)[0], 0x33);
        // The write came after that submission's copy: the next one is made.
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [1, 0, 0]);
        let (a, b) = (read(host, source), read(host, view));
        assert!(a[0] == 0x44 && a == b);

        // Another writer of the view (an upload, a copy of the title's): the
        // next copy is made.
        host.execute(&[&writing(host, view, 0x55)]);
        assert_eq!(read(host, view)[0], 0x55);
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [1, 0, 0], "a write to the view");
        assert_eq!(read(host, view)[0], 0x44);

        // A list that touches the source before it reads the view keeps the
        // copy in its commands: made whatever the marks say.
        behind_the_layers_back(host, view, 0x66);
        let was = counts();
        {
            let list = host.new_list().unwrap();
            crate::list::ensure_state(&list, source, COPY_SOURCE);
            assert!(crate::texture::alias(&list, view, source));
            list.close();
            host.execute(&[&list]);
        }
        assert_eq!(delta(was), [0, 0, 1], "stayed in the list");
        let (a, b) = (read(host, source), read(host, view));
        assert!(a[0] == 0x44 && a == b, "and it ran");
        // The copy in the list is no write to the view for the marks: the
        // copy of the next list is still left out.
        let was = counts();
        host.execute(&[&aliasing(host, view, source)]);
        assert_eq!(delta(was), [0, 1, 0]);
        assert!(removed(), "the card is still there");
    }
}
