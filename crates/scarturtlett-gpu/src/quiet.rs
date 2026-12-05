//! Full waits that wait for nothing: `VICTORY_QUIET_WAITS`, `VICTORY_UAV_FOLD` and `VICTORY_WAIT_SHARE`
//! (each off unless `1`). Ported from the NVIDIA fork (see PORTS.md); the pure rules are here, the places that
//! ask them are in `list.rs` (the title's barriers, pipeline syncs and barrier groups), `draw.rs` (what counts
//! as a write, the clamp waits) and `list/thin.rs` (what ran between two waits of a written-down list).
//!
//! A full wait is a UAV barrier on every resource: the card finishes everything in flight before it goes on
//! (a "wait for idle"; the front end stood still for over half a frame on it in a trace of the title). The title
//! waits after each of its compute passes, often two or three times in a row with nothing between them, and
//! some of the layer's own passes (the argument clamps) wait first as well. A wait is left out only when it
//! could not order anything that the wait before it did not.
//!
//! # The rule, exactly
//!
//! Per host list, and in the order the list records:
//!
//! * `quiet` ([`Quiet`], `VICTORY_QUIET_WAITS`): a full wait is left out if no write was recorded in this host
//!   list since the last full wait that was recorded (or counted as recorded: a clamp's, a title's). The first
//!   full wait in each host list is always kept (what earlier lists did is not known). Asking for a wait marks
//!   it as recorded, so the caller must record it, or call [`Quiet::wrote`] if it could not.
//! * `fold` (`VICTORY_UAV_FOLD`): the UAV barriers of one title call (its own, and the wait for buffers the
//!   layer adds to a call that names one) become one on every resource, if a write was recorded since the last
//!   full wait; when none was, none is kept ([`fold_uavs`]). A call that has per-resource UAV barriers only,
//!   and names no buffer, keeps them as they are.
//! * `share` (`VICTORY_WAIT_SHARE`): only in a list whose calls are written down (`VICTORY_THIN=1`, where every
//!   call between two waits is seen): a full wait of a call that records nothing else is left out when the call
//!   recorded before it on the same host list was a full wait too, with only bindings since (pipeline, tables,
//!   views, constants, fixed function state): no shader ran that a second wait could order ([`Stream`]).
//!
//! What counts as a write is in [`Quiet::wrote`]'s callers: see `draw.rs` (`State::wrote`, `State::drew`,
//! `State::buffers_written`, `State::copied`) and [`note_write`].

use std::cell::Cell;
use std::sync::OnceLock;

/// One of the three switches: on if the variable is `1`, read once.
fn switch(name: &str, cache: &OnceLock<bool>, _which: usize) -> bool {
    // (In tests, a thread picks the switches itself: [`Rules`].)
    #[cfg(test)]
    if let Some(forced) = FORCED.get() {
        return forced[_which];
    }
    *cache.get_or_init(|| std::env::var_os(name).is_some_and(|v| v == "1"))
}

/// `VICTORY_QUIET_WAITS=1`: a full wait is left out when nothing that writes was recorded in the host list
/// since the last one (also the waits before and after the argument clamps).
pub(crate) fn quiet_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("VICTORY_QUIET_WAITS", &ON, 0)
}

/// `VICTORY_UAV_FOLD=1`: the UAV barriers of one title call fold into one on every resource when it has one
/// (or names a buffer), and none is kept when nothing that writes was recorded since the last full wait.
pub(crate) fn uav_fold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("VICTORY_UAV_FOLD", &ON, 1)
}

/// `VICTORY_WAIT_SHARE=1`: a title's full wait straight after another, with only bindings between, is left out.
pub(crate) fn wait_share() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    switch("VICTORY_WAIT_SHARE", &ON, 2)
}

#[cfg(test)]
thread_local! {
    static FORCED: Cell<Option<[bool; 3]>> = const { Cell::new(None) };
}

/// The three switches as a test on this thread has them (quiet waits, fold, share), until dropped.
#[cfg(test)]
pub(crate) struct Rules;

#[cfg(test)]
impl Rules {
    pub(crate) fn set(quiet: bool, fold: bool, share: bool) -> Rules {
        FORCED.set(Some([quiet, fold, share]));
        Rules
    }
}

#[cfg(test)]
impl Drop for Rules {
    fn drop(&mut self) {
        FORCED.set(None);
    }
}

/// Whether the follow-up of a written-down list's calls is kept (for `VICTORY_WAIT_SHARE`, or to count what
/// it would leave out under `VICTORY_BARRIER_STATS`).
fn follows_stream() -> bool {
    wait_share() || crate::barstat::on()
}

/// Whether a host list is followed for what was recorded in it since its last wait: a rule is on, or the
/// statistics count what each would leave out. With none of them, no host list is asked or marked and no
/// wait is changed.
pub(crate) fn tracking() -> bool {
    quiet_waits() || uav_fold() || follows_stream()
}

/// What a host list recorded since its last full wait, as far as the title's draw state follows it.
///
/// `quiet` is true from a full wait on, until something that writes is recorded. A fresh state is not quiet:
/// the first wait is kept.
#[derive(Default)]
pub(crate) struct Quiet {
    quiet: bool,
}

impl Quiet {
    /// Something that writes was recorded: a dispatch, a draw whose shaders store, a copy, a clear or a
    /// resolve, a pass of ours that does any of them.
    pub(crate) fn wrote(&mut self) {
        self.quiet = false;
    }

    /// A host list this state has not seen yet (a new one after a cut, or this one after its reset): what ran
    /// before it is not known, so the first wait in it is kept.
    pub(crate) fn fresh_list(&mut self) {
        self.quiet = false;
    }

    /// Whether anything that writes was recorded since the last full wait, without taking a wait.
    pub(crate) fn wrote_since_wait(&self) -> bool {
        !self.quiet
    }

    /// A full wait is asked for here: whether it has anything to wait for. It is then counted as recorded:
    /// if it is not, [`Quiet::wrote`].
    pub(crate) fn wait(&mut self) -> bool {
        let needed = !self.quiet;
        self.quiet = true;
        needed
    }

    /// A full wait of the title's was kept and recorded.
    pub(crate) fn waited(&mut self) {
        self.quiet = true;
    }
}

/// The marks a host list keeps for the rules (`HostList::quiet_marks`, cleared by its reset): its draw state
/// has asked for a wait in it; a write was noted in it.
#[cfg(windows)]
const SEEN: u8 = 1;
#[cfg(windows)]
const WROTE: u8 = 2;

/// Whether this is the first time since the list's reset that a draw state asks for a wait in `list`: what
/// ran in it before is not known, so the first wait is kept.
#[cfg(windows)]
pub(crate) fn first_look(list: &crate::host::HostList) -> bool {
    list.quiet_marks.fetch_or(SEEN, std::sync::atomic::Ordering::Relaxed) & SEEN == 0
}

/// Something that writes was recorded in `list` by code that has no title draw state in hand (a copy of ours
/// into a card copy, a texture moved to a state it is copied to, the hand-over of memory to another render
/// target): the draw state of the list takes it into account at its next wait ([`take_write`]).
#[cfg(windows)]
pub(crate) fn note_write(list: &crate::host::HostList) {
    if tracking() {
        list.quiet_marks.fetch_or(WROTE, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether [`note_write`] was called for `list` since the last time; the note is taken.
#[cfg(windows)]
pub(crate) fn take_write(list: &crate::host::HostList) -> bool {
    tracking() && list.quiet_marks.fetch_and(!WROTE, std::sync::atomic::Ordering::Relaxed) & WROTE != 0
}

/// Whether a resource state, as a texture is moved to it, is one of the copies' writes (or one this code does
/// not know to only read from or to be written by a draw or a dispatch): `COPY_DEST`, `RESOLVE_DEST`, stream
/// out and anything unknown. Render target, depth write and unordered access are written by draws and
/// dispatches, which mark themselves.
pub(crate) fn state_is_copy_write(state: u32) -> bool {
    // Vertex and constant buffer, index buffer, depth read, non-pixel and pixel shader resource, indirect
    // argument, copy source, resolve source, shading rate source.
    const READS: u32 = 0x1 | 0x2 | 0x20 | 0x40 | 0x80 | 0x200 | 0x800 | 0x2000 | 0x100_0000;
    // Render target, unordered access, depth write.
    const SHADERS_AND_DRAWS: u32 = 0x4 | 0x8 | 0x10;
    state & !(READS | SHADERS_AND_DRAWS) != 0
}

/// A UAV barrier in a list of host barriers, for [`fold_uavs`]: `None` for any other, else whether it is on
/// every resource.
pub(crate) type UavKind = Option<bool>;

/// Leaves out the UAV barriers of `items` that `wrote` (a shader, copy or clear since the last full wait) and
/// `all` (a wait for every resource asked for besides) make needless, keeping the rest in order at the front.
/// How many stay, and whether one on every resource goes after them.
///
/// * Nothing written (`!wrote`): every UAV barrier goes.
/// * Written, and `all` or a UAV barrier on every resource among them: every UAV barrier goes and one on
///   every resource is asked for.
/// * Written, and only barriers on single resources: they stay.
pub(crate) fn fold_uavs<T: Copy>(items: &mut [T], kind: impl Fn(&T) -> UavKind, wrote: bool, all: bool) -> (usize, bool) {
    let all = wrote && (all || items.iter().any(|b| kind(b) == Some(true)));
    let mut n = 0;
    for i in 0..items.len() {
        if kind(&items[i]).is_some() && (all || !wrote) {
            continue;
        }
        items[n] = items[i];
        n += 1;
    }
    (n, all)
}

thread_local! {
    /// While a written-down list is made with the share rule followed: the host list (its address) whose last
    /// recorded call was a full wait, 0 if the last was other work. `None` outside such a stream.
    static LAST: Cell<Option<usize>> = const { Cell::new(None) };
}

/// A stream of a written-down list being made, on this thread, with the share rule followed
/// ([`Stream::begin`]); ends when dropped, also if it unwinds.
pub(crate) struct Stream;

impl Stream {
    /// Starts to follow the calls of a stream: `None` if neither the rule nor the statistics ask for it.
    pub(crate) fn begin() -> Option<Stream> {
        Stream::begin_if(follows_stream())
    }

    fn begin_if(follow: bool) -> Option<Stream> {
        if !follow {
            return None;
        }
        LAST.set(Some(0));
        Some(Stream)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        LAST.set(None);
    }
}

/// A call that is not a binding and not a wait is made on this thread's stream (a draw, a dispatch, a copy, a
/// clear, work of ours): a wait after it is not the same wait as one before.
pub(crate) fn other_work() {
    if LAST.get().is_some() {
        LAST.set(Some(0));
    }
}

/// Whether a full wait on the host list at address `at` follows a full wait of the same list with nothing but
/// bindings between, in the stream being made. If not, and a stream is followed, the wait about to be recorded
/// is noted as the last.
pub(crate) fn shared(at: usize) -> bool {
    match LAST.get() {
        Some(last) if last == at => true,
        Some(_) => {
            LAST.set(Some(at));
            false
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kinds a call's host barriers can be, for the fold.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum B {
        Transition(u32),
        Global,
        On(u32),
    }

    fn kind(b: &B) -> UavKind {
        match b {
            B::Transition(_) => None,
            B::Global => Some(true),
            B::On(_) => Some(false),
        }
    }

    fn fold(items: &[B], wrote: bool, all: bool) -> (Vec<B>, bool) {
        let mut v = items.to_vec();
        let (n, all) = fold_uavs(&mut v, kind, wrote, all);
        v.truncate(n);
        (v, all)
    }

    #[test]
    fn the_first_wait_of_a_list_is_kept_and_a_wait_after_nothing_is_not() {
        let mut q = Quiet::default();
        assert!(q.wait(), "nothing is known of what ran before: kept");
        assert!(!q.wait(), "no write since the wait: left out");
        assert!(!q.wait(), "and again");
    }

    #[test]
    fn a_write_between_two_waits_keeps_the_second() {
        let mut q = Quiet::default();
        assert!(q.wait());
        q.wrote();
        assert!(q.wait(), "a write since the last wait");
        assert!(!q.wait(), "that wait covered it");
    }

    #[test]
    fn a_new_host_list_starts_with_a_wait_kept() {
        let mut q = Quiet::default();
        assert!(q.wait());
        assert!(!q.wrote_since_wait());
        q.fresh_list();
        assert!(q.wrote_since_wait(), "what ran before the new list is not known");
        assert!(q.wait());
    }

    #[test]
    fn a_wait_asked_for_and_not_recorded_must_be_taken_back() {
        let mut q = Quiet::default();
        // A clamp asked, and could not record its pass: it says so.
        assert!(q.wait());
        q.wrote();
        assert!(q.wait(), "the wait that was never recorded is asked for again");
    }

    #[test]
    fn asking_without_taking_a_wait_does_not_change_the_state() {
        let mut q = Quiet::default();
        assert!(q.wrote_since_wait());
        assert!(q.wrote_since_wait());
        q.waited();
        assert!(!q.wrote_since_wait());
        q.wrote();
        assert!(q.wrote_since_wait());
    }

    #[test]
    fn copies_clears_and_unknown_states_count_as_writes_and_draw_states_do_not() {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        const RESOLVE_DEST: u32 = 0x1000;
        const RENDER_TARGET: u32 = 0x4;
        const UNORDERED_ACCESS: u32 = 0x8;
        const DEPTH_WRITE: u32 = 0x10;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        assert!(state_is_copy_write(COPY_DEST));
        assert!(state_is_copy_write(RESOLVE_DEST));
        assert!(state_is_copy_write(0x100), "stream out");
        assert!(state_is_copy_write(0x4000_0000), "a bit nobody knows is unsure: a write");
        assert!(!state_is_copy_write(COPY_SOURCE));
        assert!(!state_is_copy_write(PIXEL_SHADER_RESOURCE | 0x40));
        for state in [RENDER_TARGET, UNORDERED_ACCESS, DEPTH_WRITE] {
            assert!(!state_is_copy_write(state), "{state:#x}: shaders and draws mark themselves");
        }
        assert!(!state_is_copy_write(0), "common");
    }

    #[test]
    fn nothing_written_leaves_no_uav_barrier() {
        let (kept, all) = fold(&[B::Transition(1), B::Global, B::On(7), B::Transition(2)], false, true);
        assert_eq!(kept, [B::Transition(1), B::Transition(2)]);
        assert!(!all, "no wait for every resource either");
        let (kept, all) = fold(&[B::On(7)], false, false);
        assert!(kept.is_empty() && !all);
    }

    #[test]
    fn several_uav_barriers_fold_into_one_on_every_resource() {
        let (kept, all) = fold(&[B::On(1), B::Transition(1), B::Global, B::On(2), B::Global], true, false);
        assert_eq!(kept, [B::Transition(1)], "every UAV barrier goes, the others stay in order");
        assert!(all, "one on every resource follows");
        // A wait the layer adds for buffers does the same to barriers on single resources.
        let (kept, all) = fold(&[B::On(1), B::On(2), B::Transition(9)], true, true);
        assert_eq!(kept, [B::Transition(9)]);
        assert!(all);
        // Only a wait for buffers: it stays, alone.
        let (kept, all) = fold(&[], true, true);
        assert!(kept.is_empty() && all);
    }

    #[test]
    fn barriers_on_single_resources_alone_are_not_made_global() {
        let (kept, all) = fold(&[B::On(1), B::Transition(3), B::On(2)], true, false);
        assert_eq!(kept, [B::On(1), B::Transition(3), B::On(2)], "scoped waits stay as the title scoped them");
        assert!(!all);
        let (kept, all) = fold(&[B::Transition(3)], true, false);
        assert_eq!(kept, [B::Transition(3)]);
        assert!(!all);
    }

    #[test]
    fn the_order_of_what_stays_is_kept() {
        let items = [B::Transition(1), B::Global, B::Transition(2), B::On(1), B::Transition(3)];
        let (kept, _) = fold(&items, true, false);
        assert_eq!(kept, [B::Transition(1), B::Transition(2), B::Transition(3)]);
    }

    /// The addresses of two host lists.
    const A: usize = 0x1000;
    const B_LIST: usize = 0x2000;

    #[test]
    fn a_wait_straight_after_a_wait_of_the_same_list_is_shared_and_other_work_ends_it() {
        // Not in a stream: nothing is shared.
        assert!(!shared(A));
        assert!(Stream::begin_if(false).is_none(), "neither the rule nor the statistics ask: nothing followed");
        assert!(!shared(A));
        let stream = Stream::begin_if(true);
        assert!(stream.is_some());
        assert!(!shared(A), "the first wait of the stream is recorded, and noted");
        assert!(shared(A), "the same list's next wait, with nothing between: left out");
        assert!(shared(A), "and the next");
        other_work();
        assert!(!shared(A), "something ran: this wait is recorded");
        assert!(shared(A));
        drop(stream);
        assert!(!shared(A), "outside a stream again");
    }

    #[test]
    fn waits_of_two_lists_do_not_share() {
        let _stream = Stream::begin_if(true);
        assert!(!shared(A));
        assert!(!shared(B_LIST), "another host list");
        assert!(!shared(A), "and back: the last wait is the other list's");
        assert!(shared(A));
    }

    #[test]
    fn a_stream_that_unwinds_ends_too() {
        let ended = std::panic::catch_unwind(|| {
            let _stream = Stream::begin_if(true);
            assert!(!shared(A));
            panic!("a call that panics");
        });
        assert!(ended.is_err());
        assert!(!shared(A), "the thread is out of the stream: nothing is shared with a wait of the dead one");
        assert_eq!(LAST.get(), None);
    }

    #[test]
    fn other_work_outside_a_stream_does_nothing() {
        LAST.set(None);
        other_work();
        assert_eq!(LAST.get(), None);
        assert!(!shared(A));
    }
}
