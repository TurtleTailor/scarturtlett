//! Who holds the pages of the targets on physical pages, and what a use of a
//! target has to do about it.
//!
//! Two targets that stand on the same pages take turns: whatever one of them
//! wrote there is gone once the other writes. Direct3D 12 asks three things of
//! the layer for that turn to be legal, and this file decides each from the
//! order of the uses, with no device in it:
//!
//! 1. **An aliasing barrier** before the target that takes over is used (the
//!    barrier is what makes it the live one). It is needed only when a *write*
//!    takes over pages that another target used since, in the list or in an
//!    earlier one ([`Touch::Handoff`], [`Resolved::barriers`]). A read never gets
//!    one: the barrier would make the target's contents undefined.
//! 2. **An initialising use** before a render, depth or unordered-access target
//!    that was just made live is drawn to or read: a discard, a clear or a full
//!    copy ([`recipe`]). The layer discards (nothing the title wrote before is
//!    meant to be there: on the console the pages held another target's bytes).
//!    A target whose first use after the take-over is a copy into it needs no
//!    discard, and a read gets none (see below).
//! 3. **Targets whose lives overlap must not share tiles.** A *read* of a target
//!    whose pages another target wrote since the target's own last write is a
//!    read of something the title expects to still be there: the host's two
//!    targets are alive together where the console's were not. The reader is
//!    reported ([`Resolved::stale`]) and the caller gives it memory of its own
//!    (the committed texture's behaviour, which is what the title ran on until
//!    now). A target whose every use starts with a write is transient and keeps
//!    sharing.
//!
//! The order of the uses is the order in which lists run. Lists are recorded on
//! many threads, so a [`ListTracker`] knows only its own list; the table of last
//! writers ([`Owners`]) is what the lists share, and [`ListTracker::resolve`]
//! consults it in submission order, which is the order the card runs them.
//!
//! The origin fork kept the same two tables (its `OwnerTable` and
//! `ListAliasTracker`) and emitted the barrier only; it never discarded and
//! never noticed a stale read.

use std::collections::HashMap;

/// The host's render target state.
pub(crate) const RENDER_TARGET: u32 = 0x4;
/// The host's unordered access state.
pub(crate) const UNORDERED_ACCESS: u32 = 0x8;
/// The host's depth write state.
pub(crate) const DEPTH_WRITE: u32 = 0x10;
/// The host's copy destination state.
pub(crate) const COPY_DEST: u32 = 0x400;
/// The host's resolve destination state.
pub(crate) const RESOLVE_DEST: u32 = 0x1000;
/// The states in which a use writes the texture.
pub(crate) const WRITE_STATES: u32 =
    RENDER_TARGET | UNORDERED_ACCESS | DEPTH_WRITE | COPY_DEST | RESOLVE_DEST;
/// The states `DiscardResource` may be recorded in.
pub(crate) const DISCARD_STATES: u32 = RENDER_TARGET | UNORDERED_ACCESS | DEPTH_WRITE;

/// Whether a use in `state` writes the texture.
pub(crate) fn is_write(state: u32) -> bool {
    state & WRITE_STATES != 0
}

/// Whether a texture in `state` may be discarded.
pub(crate) fn may_discard(state: u32) -> bool {
    state & DISCARD_STATES != 0
}

/// The pages of one target: a section and runs of page numbers in it, sorted and
/// apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Footprint {
    pub(crate) section: usize,
    /// `(first page, pages)`.
    pub(crate) ranges: Vec<(u32, u32)>,
}

impl Footprint {
    /// The pages `pages` (in any order, repeats allowed) of `section`.
    pub(crate) fn new(section: usize, pages: &[u32]) -> Self {
        let mut sorted = pages.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut ranges: Vec<(u32, u32)> = Vec::new();
        for page in sorted {
            match ranges.last_mut() {
                Some(last) if last.0.checked_add(last.1) == Some(page) => last.1 += 1,
                _ => ranges.push((page, 1)),
            }
        }
        Self { section, ranges }
    }

    /// No page: a target that has memory of its own.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// How many pages.
    #[cfg(test)]
    pub(crate) fn pages(&self) -> u64 {
        self.ranges.iter().map(|r| u64::from(r.1)).sum()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    section: usize,
    start: u32,
    end: u32,
    serial: u64,
}

/// Which target touched each page last, as disjoint spans in order.
#[derive(Default, Debug)]
struct Spans {
    spans: Vec<Span>,
}

impl Spans {
    fn insert(&mut self, section: usize, start: u32, end: u32, serial: u64) {
        if start >= end {
            return;
        }
        let mut out = Vec::with_capacity(self.spans.len() + 2);
        for s in self.spans.drain(..) {
            if s.section != section || s.end <= start || s.start >= end {
                out.push(s);
                continue;
            }
            if s.start < start {
                out.push(Span { end: start, ..s });
            }
            if s.end > end {
                out.push(Span { start: end, ..s });
            }
        }
        out.push(Span { section, start, end, serial });
        out.sort_by_key(|s| (s.section, s.start));
        for s in out {
            match self.spans.last_mut() {
                Some(last) if last.section == s.section && last.end == s.start && last.serial == s.serial => {
                    last.end = s.end;
                }
                _ => self.spans.push(s),
            }
        }
    }

    /// Whether some page of `fp` was last touched by another target than `serial`.
    fn other_than(&self, fp: &Footprint, serial: u64) -> bool {
        fp.ranges.iter().any(|&(start, count)| {
            let end = start.saturating_add(count);
            self.spans
                .iter()
                .any(|s| s.section == fp.section && s.serial != serial && s.start < end && s.end > start)
        })
    }
}

/// The last target to write each page, over every list submitted so far. A page
/// nobody wrote has the owner 0.
#[derive(Default, Debug)]
pub(crate) struct Owners {
    sections: HashMap<usize, Vec<u64>>,
}

impl Owners {
    /// Whether some page of `fp` was last written by a target other than
    /// `serial`.
    pub(crate) fn foreign(&self, fp: &Footprint, serial: u64) -> bool {
        let Some(owners) = self.sections.get(&fp.section) else {
            return false;
        };
        fp.ranges.iter().any(|&(start, count)| {
            let lo = start as usize;
            let hi = lo.saturating_add(count as usize).min(owners.len());
            lo < hi && owners[lo..hi].iter().any(|&o| o != 0 && o != serial)
        })
    }

    /// The pages `[start, end)` of `section` are now `serial`'s.
    pub(crate) fn set(&mut self, section: usize, start: u32, end: u32, serial: u64) {
        if start >= end {
            return;
        }
        let owners = self.sections.entry(section).or_default();
        if owners.len() < end as usize {
            owners.resize(end as usize, 0);
        }
        owners[start as usize..end as usize].fill(serial);
    }

    /// The pages of `fp` that `serial` owns have no owner now (the target
    /// left them).
    pub(crate) fn release(&mut self, fp: &Footprint, serial: u64) {
        let Some(owners) = self.sections.get_mut(&fp.section) else {
            return;
        };
        for &(start, count) in &fp.ranges {
            let lo = start as usize;
            let hi = lo.saturating_add(count as usize).min(owners.len());
            if lo < hi {
                for owner in &mut owners[lo..hi] {
                    if *owner == serial {
                        *owner = 0;
                    }
                }
            }
        }
    }

    /// The title freed the section.
    pub(crate) fn section_gone(&mut self, section: usize) {
        self.sections.remove(&section);
    }

    /// The owner of one page.
    #[cfg(test)]
    fn owner(&self, section: usize, page: u32) -> u64 {
        self.sections.get(&section).and_then(|o| o.get(page as usize)).copied().unwrap_or(0)
    }
}

/// What a list found about a target the first time it used it, to be told at
/// submission against the table of owners.
#[derive(Clone, Debug)]
pub(crate) struct Candidate<T> {
    pub(crate) serial: u64,
    pub(crate) footprint: Footprint,
    pub(crate) handle: T,
}

/// What the use just recorded needs at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Touch {
    /// Nothing, or something only the submission can tell ([`Resolved`]).
    Quiet,
    /// A write takes over pages another target used earlier in this list: the
    /// aliasing barrier (and the discard after it, [`recipe`]) goes here.
    Handoff,
}

/// What the submission of a list finds, in the order the lists run.
#[derive(Debug)]
pub(crate) struct Resolved<T> {
    /// Targets whose first use in the list is a write that takes pages over: an
    /// aliasing barrier before the list's first use of each.
    pub(crate) barriers: Vec<Candidate<T>>,
    /// Targets read after another target wrote their pages: they need memory of
    /// their own.
    pub(crate) stale: Vec<Candidate<T>>,
}

/// The uses of aliased targets one list records.
#[derive(Debug)]
pub(crate) struct ListTracker<T> {
    touched: Spans,
    written: Spans,
    /// The targets the list used, by serial.
    handles: HashMap<u64, T>,
    first_writes: Vec<Candidate<T>>,
    first_reads: Vec<Candidate<T>>,
    stale: Vec<Candidate<T>>,
    /// The target of the last use and whether the list has written it since
    /// another target was used: a draw asks for the state of each texture it
    /// uses, most often the one it was in.
    last: Option<(u64, bool)>,
}

impl<T> Default for ListTracker<T> {
    fn default() -> Self {
        Self {
            touched: Spans::default(),
            written: Spans::default(),
            handles: HashMap::new(),
            first_writes: Vec::new(),
            first_reads: Vec::new(),
            stale: Vec::new(),
            last: None,
        }
    }
}

impl<T: Clone> ListTracker<T> {
    /// A new list, or a reset one.
    pub(crate) fn clear(&mut self) {
        self.touched.spans.clear();
        self.written.spans.clear();
        self.handles.clear();
        self.first_writes.clear();
        self.first_reads.clear();
        self.stale.clear();
        self.last = None;
    }

    /// Whether a use of `serial` in `state` changes nothing: no other target
    /// was used since its last use, and it was written then if this use writes.
    pub(crate) fn repeats(&self, serial: u64, state: u32) -> bool {
        self.last.is_some_and(|(last, wrote)| last == serial && (wrote || !is_write(state)))
    }

    /// Whether the list used any aliased target.
    pub(crate) fn has_work(&self) -> bool {
        !self.handles.is_empty()
    }

    /// The list uses target `serial` (`handle` names it), on the pages `fp`, in
    /// host state `state`.
    pub(crate) fn touch(&mut self, serial: u64, handle: &T, fp: &Footprint, state: u32) -> Touch {
        let write = is_write(state);
        let first = !self.handles.contains_key(&serial);
        if first {
            self.handles.insert(serial, handle.clone());
        }
        let wrote = write || self.last.is_some_and(|(last, wrote)| last == serial && wrote);
        self.last = Some((serial, wrote));
        let other_touched = self.touched.other_than(fp, serial);
        let other_wrote = self.written.other_than(fp, serial);
        for &(start, count) in &fp.ranges {
            let end = start.saturating_add(count);
            self.touched.insert(fp.section, start, end, serial);
            if write {
                self.written.insert(fp.section, start, end, serial);
            }
        }
        let candidate = || Candidate { serial, footprint: fp.clone(), handle: handle.clone() };
        if write {
            if other_touched {
                return Touch::Handoff;
            }
            if first {
                self.first_writes.push(candidate());
            }
        } else if other_wrote {
            if !self.stale.iter().any(|c| c.serial == serial) {
                self.stale.push(candidate());
            }
        } else if first {
            self.first_reads.push(candidate());
        }
        Touch::Quiet
    }

    /// At the list's submission: what its first uses need against `owners`, and
    /// the list's writes become the owners. `live` says whether a target still
    /// stands on the pages it named (one that was given memory of its own since
    /// takes no part). `take_fresh` says, once and for all, whether this is the
    /// first submission to use the target at all: its tiles hold what their last
    /// owner left, which is nothing the target wrote, so its first write is a
    /// take-over wherever it stands.
    pub(crate) fn resolve(
        &self,
        owners: &mut Owners,
        live: impl Fn(&T) -> bool,
        take_fresh: impl Fn(&T) -> bool,
    ) -> Resolved<T> {
        let mut barriers = Vec::new();
        let mut stale: Vec<Candidate<T>> = Vec::new();
        for c in self.first_writes.iter().filter(|c| live(&c.handle)) {
            let fresh = take_fresh(&c.handle);
            if fresh || owners.foreign(&c.footprint, c.serial) {
                barriers.push(c.clone());
            }
        }
        for c in self.first_reads.iter().filter(|c| live(&c.handle)) {
            // A target the first list to use it reads is used: what it holds is
            // what the title will see, and a later list's first write is not its
            // first take-over (a discard there would throw away what this
            // list's writes put in it).
            let _ = take_fresh(&c.handle);
            if owners.foreign(&c.footprint, c.serial) {
                stale.push(c.clone());
            }
        }
        for c in self.stale.iter().filter(|c| live(&c.handle)) {
            let _ = take_fresh(&c.handle);
            if !stale.iter().any(|s| s.serial == c.serial) {
                stale.push(c.clone());
            }
        }
        for c in &stale {
            owners.release(&c.footprint, c.serial);
            barriers.retain(|b| b.serial != c.serial);
        }
        for s in &self.written.spans {
            let standing = self.handles.get(&s.serial).is_some_and(&live);
            if !standing || stale.iter().any(|c| c.serial == s.serial) {
                continue;
            }
            owners.set(s.section, s.start, s.end, s.serial);
        }
        Resolved { barriers, stale }
    }
}

/// One command of a take-over, in the order it is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// The aliasing barrier to the target.
    Alias,
    /// The transition between host states.
    Transition { before: u32, after: u32 },
    /// `DiscardResource` on the whole target.
    Discard,
}

/// The commands that bring a target live in `wanted`, where `before` is the
/// state it was last in (`None`: it already is in `wanted`). The barrier comes
/// first, the transition second (the discard must see the state the target is
/// drawn in), the discard last, and only if the use writes in a state a discard
/// may be recorded in.
pub(crate) fn recipe(before: Option<u32>, wanted: u32) -> Vec<Op> {
    let mut ops = vec![Op::Alias];
    if let Some(before) = before.filter(|&b| b != wanted) {
        ops.push(Op::Transition { before, after: wanted });
    }
    if may_discard(wanted) {
        ops.push(Op::Discard);
    }
    ops
}

/// Whether a take-over found at submission gets a discard after the prelude's
/// transition into `first`, the state the list starts the target in. No discard
/// if a copy of the prelude (an upload, a twin's copy) wrote it first: the copy
/// is what initialises it, and a discard would throw that away.
pub(crate) fn prelude_discards(first: u32, written_by_prelude: bool) -> bool {
    !written_by_prelude && may_discard(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRV: u32 = 0x80;
    const COPY_SOURCE: u32 = 0x800;

    fn fp(section: usize, pages: &[u32]) -> Footprint {
        Footprint::new(section, pages)
    }

    fn tracker() -> ListTracker<u64> {
        ListTracker::default()
    }

    fn touch(t: &mut ListTracker<u64>, serial: u64, f: &Footprint, state: u32) -> Touch {
        t.touch(serial, &serial, f, state)
    }

    fn serials(c: &[Candidate<u64>]) -> Vec<u64> {
        c.iter().map(|c| c.serial).collect()
    }

    #[test]
    fn footprints_sort_merge_and_count_pages() {
        let f = fp(3, &[7, 5, 6, 6, 20, 9]);
        assert_eq!(f.section, 3);
        assert_eq!(f.ranges, vec![(5, 3), (9, 1), (20, 1)]);
        assert_eq!(f.pages(), 5);
        assert!(fp(1, &[]).is_empty());
        assert!(!f.is_empty());
        // The top of the range does not wrap.
        assert_eq!(fp(1, &[u32::MAX - 1, u32::MAX]).ranges, vec![(u32::MAX - 1, 2)]);
    }

    #[test]
    fn states_that_write_and_states_that_discard() {
        for s in [RENDER_TARGET, UNORDERED_ACCESS, DEPTH_WRITE, COPY_DEST, RESOLVE_DEST] {
            assert!(is_write(s), "{s:#x}");
        }
        for s in [SRV, COPY_SOURCE, 0x20, 0x40, 0x2000, 0] {
            assert!(!is_write(s), "{s:#x}");
        }
        for s in [RENDER_TARGET, UNORDERED_ACCESS, DEPTH_WRITE] {
            assert!(may_discard(s), "{s:#x}");
        }
        // A copy into a target initialises it; a discard in a copy state is not allowed.
        for s in [COPY_DEST, RESOLVE_DEST, SRV, COPY_SOURCE] {
            assert!(!may_discard(s), "{s:#x}");
        }
    }

    /// The spans against a plain map of page to last toucher.
    #[test]
    fn spans_agree_with_a_page_by_page_map_for_many_random_inserts() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |n: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(n)) as u32
        };
        for _ in 0..200 {
            let mut spans = Spans::default();
            let mut model: HashMap<(usize, u32), u64> = HashMap::new();
            for _ in 0..30 {
                let section = next(2) as usize;
                let start = next(40);
                let end = start + next(12);
                let serial = u64::from(next(5)) + 1;
                spans.insert(section, start, end, serial);
                for page in start..end {
                    model.insert((section, page), serial);
                }
            }
            // The spans are sorted, apart, and merged where the owner is the same.
            for pair in spans.spans.windows(2) {
                assert!((pair[0].section, pair[0].start) < (pair[1].section, pair[1].start));
                if pair[0].section == pair[1].section {
                    assert!(pair[0].end <= pair[1].start);
                    assert!(pair[0].end != pair[1].start || pair[0].serial != pair[1].serial);
                }
            }
            for section in 0..2usize {
                for page in 0..60u32 {
                    let from_spans = spans
                        .spans
                        .iter()
                        .find(|s| s.section == section && s.start <= page && page < s.end)
                        .map(|s| s.serial);
                    assert_eq!(from_spans, model.get(&(section, page)).copied(), "{section} {page}");
                }
            }
        }
    }

    #[test]
    fn a_write_that_takes_over_pages_the_list_used_before_gets_its_barrier_at_once() {
        let mut t = tracker();
        let pages = fp(1, &[0, 1, 2, 3]);
        assert_eq!(touch(&mut t, 10, &pages, RENDER_TARGET), Touch::Quiet);
        // The same target again, in other states, never needs one.
        assert_eq!(touch(&mut t, 10, &pages, SRV), Touch::Quiet);
        assert_eq!(touch(&mut t, 10, &pages, RENDER_TARGET), Touch::Quiet);
        // Another on the same pages does, and then it is the one that holds them.
        assert_eq!(touch(&mut t, 20, &pages, RENDER_TARGET), Touch::Handoff);
        assert_eq!(touch(&mut t, 20, &pages, SRV), Touch::Quiet);
        assert_eq!(touch(&mut t, 20, &pages, RENDER_TARGET), Touch::Quiet);
        // Back to the first: one more take-over.
        assert_eq!(touch(&mut t, 10, &pages, RENDER_TARGET), Touch::Handoff);
    }

    #[test]
    fn a_use_that_changes_nothing_is_known_without_a_look_at_the_pages() {
        let mut t = tracker();
        let pages = fp(1, &[0, 1]);
        assert!(!t.repeats(1, RENDER_TARGET), "nothing used yet");
        touch(&mut t, 1, &pages, SRV);
        assert!(t.repeats(1, SRV));
        assert!(!t.repeats(1, RENDER_TARGET), "the first write is a use");
        assert!(!t.repeats(2, SRV), "another target");
        touch(&mut t, 1, &pages, RENDER_TARGET);
        assert!(t.repeats(1, RENDER_TARGET));
        assert!(t.repeats(1, SRV), "a read after a write adds nothing");
        // Another target was used since.
        touch(&mut t, 2, &fp(1, &[5]), SRV);
        assert!(!t.repeats(1, SRV));
        assert!(t.repeats(2, SRV));
        // The next list starts over.
        t.clear();
        assert!(!t.repeats(2, SRV));
    }

    #[test]
    fn a_take_over_comes_after_the_read_of_the_one_that_gives_way() {
        let mut t = tracker();
        let pages = fp(1, &[4, 5]);
        assert_eq!(touch(&mut t, 1, &pages, RENDER_TARGET), Touch::Quiet);
        // A reads (no barrier for a read), then B writes: the barrier is B's,
        // recorded after A's read, not in the prelude (which runs before it).
        assert_eq!(touch(&mut t, 1, &pages, SRV), Touch::Quiet);
        assert_eq!(touch(&mut t, 2, &pages, UNORDERED_ACCESS), Touch::Handoff);
        let mut owners = Owners::default();
        let resolved = t.resolve(&mut owners, |_| true, |_| false);
        assert!(resolved.barriers.is_empty(), "the list's first uses took nothing over");
        assert!(resolved.stale.is_empty());
    }

    #[test]
    fn targets_on_other_pages_or_sections_do_not_disturb_each_other() {
        let mut t = tracker();
        assert_eq!(touch(&mut t, 1, &fp(1, &[0, 1]), RENDER_TARGET), Touch::Quiet);
        assert_eq!(touch(&mut t, 2, &fp(1, &[2, 3]), RENDER_TARGET), Touch::Quiet);
        assert_eq!(touch(&mut t, 3, &fp(2, &[0, 1]), RENDER_TARGET), Touch::Quiet);
        // One page in common is enough.
        assert_eq!(touch(&mut t, 4, &fp(1, &[1, 2]), DEPTH_WRITE), Touch::Handoff);
    }

    #[test]
    fn a_read_never_has_a_barrier() {
        let mut t = tracker();
        let pages = fp(1, &[0, 1, 2, 3]);
        assert_eq!(touch(&mut t, 10, &pages, SRV), Touch::Quiet);
        assert_eq!(touch(&mut t, 10, &pages, COPY_SOURCE), Touch::Quiet);
        let mut owners = Owners::default();
        let resolved = t.resolve(&mut owners, |_| true, |_| false);
        assert!(resolved.barriers.is_empty());
        assert!(resolved.stale.is_empty());
        assert_eq!(owners.owner(1, 0), 0, "a read makes no owner");
    }

    #[test]
    fn the_first_write_of_a_list_takes_over_what_an_earlier_list_left_to_another() {
        let mut owners = Owners::default();
        let a = fp(1, &[0, 1, 2, 3]);
        let b = fp(1, &[2, 3, 4, 5]);
        let c = fp(1, &[6, 7]);
        let mut l1 = tracker();
        touch(&mut l1, 1, &a, RENDER_TARGET);
        let r1 = l1.resolve(&mut owners, |_| true, |_| false);
        assert!(r1.barriers.is_empty(), "nothing wrote there before");
        // B shares pages 2 and 3 with A; C shares none.
        let mut l2 = tracker();
        touch(&mut l2, 2, &b, UNORDERED_ACCESS);
        touch(&mut l2, 3, &c, RENDER_TARGET);
        let r2 = l2.resolve(&mut owners, |_| true, |_| false);
        assert_eq!(serials(&r2.barriers), vec![2]);
        // B owns 2..6, A 0..2: A writing again takes over from B.
        let mut l3 = tracker();
        touch(&mut l3, 1, &a, RENDER_TARGET);
        assert_eq!(serials(&l3.resolve(&mut owners, |_| true, |_| false).barriers), vec![1]);
        // Writing the pages one already owns needs none.
        let mut l4 = tracker();
        touch(&mut l4, 1, &a, RENDER_TARGET);
        assert!(l4.resolve(&mut owners, |_| true, |_| false).barriers.is_empty());
    }

    #[test]
    fn a_target_never_used_gets_its_barrier_wherever_it_stands() {
        let mut owners = Owners::default();
        let mut t = tracker();
        t.touch(1, &1, &fp(1, &[0]), RENDER_TARGET);
        assert_eq!(serials(&t.resolve(&mut owners, |_| true, |_| true).barriers), vec![1]);
    }

    #[test]
    fn a_target_the_first_list_reads_is_not_fresh_for_the_list_after() {
        use std::cell::Cell;
        let fresh = Cell::new(true);
        let mut owners = Owners::default();
        let pages = fp(1, &[0, 1]);
        // List 1 reads the new target, then writes it.
        let mut l1 = tracker();
        touch(&mut l1, 1, &pages, SRV);
        touch(&mut l1, 1, &pages, RENDER_TARGET);
        let r1 = l1.resolve(&mut owners, |_| true, |_| fresh.replace(false));
        assert!(r1.barriers.is_empty() && r1.stale.is_empty());
        assert!(!fresh.get(), "the first submission that used it took its freshness");
        // List 2 starts by writing it: nothing to take over, and nothing to discard.
        let mut l2 = tracker();
        touch(&mut l2, 1, &pages, RENDER_TARGET);
        let r2 = l2.resolve(&mut owners, |_| true, |_| fresh.replace(false));
        assert!(r2.barriers.is_empty());
    }

    #[test]
    fn the_last_writer_of_the_list_is_the_owner_afterwards() {
        let mut owners = Owners::default();
        let pages = fp(1, &[10, 11]);
        let mut t = tracker();
        touch(&mut t, 1, &pages, RENDER_TARGET);
        touch(&mut t, 2, &pages, RENDER_TARGET);
        t.resolve(&mut owners, |_| true, |_| false);
        assert_eq!((owners.owner(1, 10), owners.owner(1, 11)), (2, 2));
        owners.section_gone(1);
        assert_eq!(owners.owner(1, 10), 0);
        let mut again = tracker();
        touch(&mut again, 1, &pages, RENDER_TARGET);
        assert!(again.resolve(&mut owners, |_| true, |_| false).barriers.is_empty(), "the freed section forgot its owners");
    }

    #[test]
    fn a_read_of_pages_another_target_wrote_in_the_list_is_stale() {
        let mut t = tracker();
        let pages = fp(1, &[0, 1]);
        touch(&mut t, 1, &pages, RENDER_TARGET);
        touch(&mut t, 2, &pages, RENDER_TARGET);
        // 1 is read after 2 wrote its pages: what 1 held is gone.
        touch(&mut t, 1, &pages, SRV);
        touch(&mut t, 1, &pages, SRV);
        let mut owners = Owners::default();
        let resolved = t.resolve(&mut owners, |_| true, |_| false);
        assert_eq!(serials(&resolved.stale), vec![1], "once, however many reads");
        assert_eq!(owners.owner(1, 0), 2, "the one that was stale owns nothing");
    }

    #[test]
    fn a_read_after_a_write_of_its_own_is_not_stale() {
        let mut t = tracker();
        let pages = fp(1, &[0, 1]);
        touch(&mut t, 1, &pages, RENDER_TARGET);
        touch(&mut t, 1, &pages, SRV);
        touch(&mut t, 2, &pages, RENDER_TARGET);
        // 2 reads what it wrote itself.
        touch(&mut t, 2, &pages, SRV);
        let mut owners = Owners::default();
        let resolved = t.resolve(&mut owners, |_| true, |_| false);
        assert!(resolved.stale.is_empty());
    }

    #[test]
    fn a_list_that_starts_by_reading_a_target_another_wrote_over_finds_it_stale_at_submission() {
        let mut owners = Owners::default();
        let a = fp(1, &[0, 1, 2, 3]);
        let b = fp(1, &[2, 3]);
        let mut l1 = tracker();
        touch(&mut l1, 1, &a, RENDER_TARGET);
        l1.resolve(&mut owners, |_| true, |_| false);
        let mut l2 = tracker();
        touch(&mut l2, 2, &b, RENDER_TARGET);
        l2.resolve(&mut owners, |_| true, |_| false);
        // The next list reads A first: pages 2 and 3 are B's now.
        let mut l3 = tracker();
        touch(&mut l3, 1, &a, SRV);
        let resolved = l3.resolve(&mut owners, |_| true, |_| false);
        assert_eq!(serials(&resolved.stale), vec![1]);
        // A gave its pages up: B owns them, and A owns none.
        assert_eq!((owners.owner(1, 0), owners.owner(1, 2)), (0, 2));
        // A read of what the reader owns is fine.
        let mut l4 = tracker();
        touch(&mut l4, 2, &b, SRV);
        assert!(l4.resolve(&mut owners, |_| true, |_| false).stale.is_empty());
    }

    #[test]
    fn a_stale_target_takes_no_barrier_and_claims_no_pages() {
        let mut owners = Owners::default();
        let pages = fp(1, &[0, 1]);
        let mut l1 = tracker();
        touch(&mut l1, 2, &pages, RENDER_TARGET);
        l1.resolve(&mut owners, |_| true, |_| false);
        // Target 1 writes, then another writes over it, then 1 is read.
        let mut l2 = tracker();
        touch(&mut l2, 1, &pages, RENDER_TARGET);
        touch(&mut l2, 3, &pages, RENDER_TARGET);
        touch(&mut l2, 1, &pages, SRV);
        let resolved = l2.resolve(&mut owners, |_| true, |_| false);
        assert_eq!(serials(&resolved.stale), vec![1]);
        assert!(resolved.barriers.iter().all(|b| b.serial != 1));
        assert_eq!(owners.owner(1, 0), 3);
    }

    #[test]
    fn targets_with_memory_of_their_own_take_no_part() {
        let mut owners = Owners::default();
        let pages = fp(1, &[0, 1]);
        let mut l1 = tracker();
        touch(&mut l1, 2, &pages, RENDER_TARGET);
        l1.resolve(&mut owners, |_| true, |_| false);
        let mut l2 = tracker();
        touch(&mut l2, 1, &pages, SRV);
        touch(&mut l2, 3, &pages, RENDER_TARGET);
        // 1 and 3 were given memory of their own since the list was recorded.
        let resolved = l2.resolve(&mut owners, |h| *h == 2, |_| false);
        assert!(resolved.stale.is_empty());
        assert!(resolved.barriers.is_empty());
        assert_eq!(owners.owner(1, 0), 2, "nothing of theirs became an owner");
    }

    #[test]
    fn a_reset_tracker_forgets_the_list() {
        let mut t = tracker();
        let pages = fp(1, &[0]);
        touch(&mut t, 1, &pages, RENDER_TARGET);
        assert!(t.has_work());
        t.clear();
        assert!(!t.has_work());
        assert_eq!(touch(&mut t, 2, &pages, RENDER_TARGET), Touch::Quiet);
        let mut owners = Owners::default();
        assert!(t.resolve(&mut owners, |_| true, |_| false).stale.is_empty());
    }

    #[test]
    fn a_take_over_is_recorded_barrier_then_transition_then_discard() {
        assert_eq!(
            recipe(Some(SRV), RENDER_TARGET),
            vec![Op::Alias, Op::Transition { before: SRV, after: RENDER_TARGET }, Op::Discard]
        );
        // Already in the state: no transition, the discard still follows the barrier.
        assert_eq!(recipe(None, DEPTH_WRITE), vec![Op::Alias, Op::Discard]);
        assert_eq!(recipe(Some(RENDER_TARGET), RENDER_TARGET), vec![Op::Alias, Op::Discard]);
        assert_eq!(
            recipe(Some(SRV), UNORDERED_ACCESS),
            vec![Op::Alias, Op::Transition { before: SRV, after: UNORDERED_ACCESS }, Op::Discard]
        );
    }

    #[test]
    fn a_copy_into_the_target_initialises_it_and_is_not_discarded() {
        assert_eq!(
            recipe(Some(SRV), COPY_DEST),
            vec![Op::Alias, Op::Transition { before: SRV, after: COPY_DEST }]
        );
        assert_eq!(recipe(None, RESOLVE_DEST), vec![Op::Alias]);
    }

    #[test]
    fn the_prelude_discards_unless_a_copy_of_its_own_wrote_the_target() {
        assert!(prelude_discards(RENDER_TARGET, false));
        assert!(prelude_discards(DEPTH_WRITE, false));
        assert!(prelude_discards(UNORDERED_ACCESS, false));
        assert!(!prelude_discards(RENDER_TARGET, true), "the prelude's copy is what is there");
        assert!(!prelude_discards(SRV, false), "a list that starts by reading has nothing to initialise");
        assert!(!prelude_discards(COPY_DEST, false));
    }
}
