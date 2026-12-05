//! The allocator trim (`VICTORY_ALLOCATOR_TRIM=1`): the policy, the counters
//! and the log line. The D3D12 calls that follow from the policy are in
//! `host.rs` (`HostList::reset`, `HostList::prelude`, `give_chunks`) and
//! `list.rs` (`recycle`, `trim_idle`) and `list/thin.rs` (`trim_backs`).
//!
//! Why. A D3D12 command allocator never gives back the most its list ever
//! recorded into it, and creating one and its list costs the driver about
//! a megabyte of the PC's private memory before a command is recorded. A host
//! list that once took a loading frame's commands keeps that for the run.
//! With 1,513 host lists alive and 1,040 preludes made for them, a run of this
//! tree had grown 5,012 MB of private bytes while lists were made.
//!
//! The rules, which are the only ones in this tree that release an allocator
//! or a host list on purpose:
//!
//! 1. An allocator is replaced only inside a reset: [`crate::host::HostList::reset`]
//!    (which runs only after the list's last submission has finished: the
//!    title's reset of a list that was never submitted, and `list::recycle`
//!    after a flight has landed and the bury lag has passed) and the
//!    recording of a prelude (which runs only while the list's submission is
//!    being made, and its last one has finished). Nothing is replaced at a
//!    close, a submission or from a sweep.
//! 2. The allocator replaced is not dropped there: it goes through
//!    [`crate::host::retire`], which drops it once every submission that was
//!    started or queued by then has finished, and the bury lag after that.
//!    So even if a rule above were broken by a caller, the commands of a list
//!    that may still run are never in a freed allocator.
//! 3. A host list let go from the idle pool is let go the same way (retired),
//!    and only a host list that has been reset since it last ran can be in
//!    the pool. A thin recording's back list (`list/thin.rs`) holds a host list
//!    that was never submitted (a submission takes the host list away from the
//!    back list and leaves it a new one), so it is dropped at once.
//! 4. An allocator is replaced only when it is old (the switch's seconds) and
//!    its cycles recorded enough that it can hold more than the least memory
//!    ([`SMALL`]); otherwise `Reset` is the whole policy. A new allocator
//!    that cannot be made leaves the old one in use and is asked for again at
//!    the next reset after the same time.
//!
//! The age and size of an allocator are tracked in [`Age`]; nothing here
//! touches D3D12, so the policy is tested without a device.
//!
//! Taken from the NVIDIA fork's "allocator trim" (`host.rs`: `allocator_trim`,
//! `allocator_refresh`, `ALLOCATOR_TRIMS`, `Spare::trim`; `list.rs`:
//! `idle_trim`, `stale`), which credits skornuta/victory-memory-stack 57fb136
//! (GPL-3.0), patches 13 and 17: the switch, the seconds, the replacement at a
//! reset, the idle list's age and the spare chunks' low-water mark. Ours:
//! the size rule, the retired idle lists, the aged thin back lists, the warm
//! floor, the counters and this line (see `PORTS.md`).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The seconds an allocator is kept before a reset takes a new one, when the
/// switch gives none, and the least and most it may be set to.
pub(crate) const DEFAULT_S: u64 = 30;
pub(crate) const MIN_S: u64 = 5;
pub(crate) const MAX_S: u64 = 3600;

/// An allocator whose cycles recorded fewer commands than this holds little
/// (a few tens of kilobytes of command memory) and is not worth replacing:
/// the new one costs as much to make as the old one holds. Counted in title
/// calls recorded into a host list in one cycle between resets, and in
/// entries of a prelude's plan. A guess to be tuned from the counters of
/// allocators kept for being small, not a measurement.
pub(crate) const SMALL: u64 = 256;

/// Idle host lists the age rule never lets go, so that a pause of the title
/// (a menu, a load) does not leave the next frame to make hundreds.
pub(crate) const WARM: usize = 32;

/// The seconds from the two switches' values (`VICTORY_ALLOCATOR_TRIM`,
/// `VICTORY_ALLOCATOR_TRIM_S`); `None`: the trim is off. Only `1` turns it
/// on; seconds that are not a number are [`DEFAULT_S`], and are kept within
/// [`MIN_S`] and [`MAX_S`].
pub(crate) fn seconds_from(on: Option<&str>, secs: Option<&str>) -> Option<u64> {
    (on? == "1").then(|| {
        secs.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(DEFAULT_S).clamp(MIN_S, MAX_S)
    })
}

/// The seconds the process runs with, read once.
pub(crate) fn seconds() -> Option<u64> {
    static S: OnceLock<Option<u64>> = OnceLock::new();
    *S.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        seconds_from(var("VICTORY_ALLOCATOR_TRIM").as_deref(), var("VICTORY_ALLOCATOR_TRIM_S").as_deref())
    })
}

/// What a reset does with an allocator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// `Reset` it: the trim is off, or it is young.
    Keep,
    /// `Reset` it: it is old, but it recorded little.
    Small,
    /// Take a new one, and retire this one.
    Swap,
}

/// What a reset does with an allocator made at `born` (milliseconds,
/// [`crate::host::now_ms`]) that recorded `peak` commands in its busiest cycle,
/// at `now`, with the trim at `secs`.
pub(crate) fn verdict(secs: Option<u64>, born: u64, now: u64, peak: u64) -> Verdict {
    let Some(secs) = secs else {
        return Verdict::Keep;
    };
    if now.saturating_sub(born) < secs * 1000 {
        Verdict::Keep
    } else if peak < SMALL {
        Verdict::Small
    } else {
        Verdict::Swap
    }
}

/// When an allocator was made and the most it recorded in one cycle since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Age {
    born: u64,
    peak: u64,
}

impl Age {
    /// An allocator made at `now`.
    pub(crate) fn new(now: u64) -> Age {
        Age { born: now, peak: 0 }
    }

    /// A cycle that recorded `commands` ends in a reset at `now`: what the
    /// reset does. After a [`Verdict::Swap`] the age is that of a new
    /// allocator; after a [`Verdict::Small`] it is not renewed, so that the
    /// first big cycle swaps at once.
    pub(crate) fn reset(&mut self, secs: Option<u64>, now: u64, commands: u64) -> Verdict {
        self.peak = self.peak.max(commands);
        let verdict = verdict(secs, self.born, now, self.peak);
        if verdict == Verdict::Swap {
            *self = Age::new(now);
        }
        verdict
    }

    /// The new allocator could not be made: the old one serves on and is
    /// looked at again after the same time.
    pub(crate) fn failed(&mut self, now: u64) {
        self.born = now;
    }
}

/// How many of the oldest idle things, whose times of being put away are
/// `pushed_at` (oldest first), are let go at `now` when none is kept past
/// `secs` seconds: those strictly older than that, but never so many that
/// fewer than [`WARM`] remain.
pub(crate) fn let_go(pushed_at: impl ExactSizeIterator<Item = u64>, now: u64, secs: u64) -> usize {
    let len = pushed_at.len();
    let old = pushed_at.take_while(|&at| now.saturating_sub(at) > secs * 1000).count();
    old.min(len.saturating_sub(WARM))
}

/// What is counted, by place in [`counts`].
#[derive(Clone, Copy)]
pub(crate) enum Count {
    /// Allocators of host lists and of preludes taken anew.
    ListsRenewed,
    PreludesRenewed,
    /// Resets that kept an old allocator of a host list, of a prelude, because
    /// it recorded little.
    ListsSmall,
    PreludesSmall,
    /// Host lists let go from the idle pool, thin back lists let go.
    IdleLetGo,
    BacksLetGo,
    /// Bytes of spare scratch chunks let go.
    SpareBytes,
    /// New allocators the device would not make.
    Failed,
}

const COUNTS: usize = 8;
static COUNTERS: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what`.
pub(crate) fn count(what: Count, n: u64) {
    COUNTERS[what as usize].fetch_add(n, Relaxed);
}

/// Everything counted since the start, by [`Count`].
pub(crate) fn counts() -> [u64; COUNTS] {
    std::array::from_fn(|i| COUNTERS[i].load(Relaxed))
}

/// Host lists alive, and where the pools keep some of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Alive {
    pub(crate) lists: u64,
    /// In the pool of idle host lists (`list::recycle`).
    pub(crate) idle: u64,
    /// In thin recordings' back lists kept for the next recording.
    pub(crate) backs: u64,
}

/// The log line: what is alive, and what the trim did since the start and,
/// per second, since `before` (taken `window` seconds ago).
pub(crate) fn line_text(
    secs: Option<u64>,
    alive: &Alive,
    now: &[u64; COUNTS],
    before: &[u64; COUNTS],
    window: f64,
) -> String {
    let at = |c: Count| now[c as usize];
    // (Counted by threads that do not stop: a number is never taken from a
    // smaller one.)
    let rate = |c: Count| at(c).saturating_sub(before[c as usize]) as f64 / window.max(0.001);
    let elsewhere = alive.lists.saturating_sub(alive.idle + alive.backs);
    let state = match secs {
        Some(secs) => {
            format!("on (VICTORY_ALLOCATOR_TRIM=1: an allocator older than {secs} s is taken anew at a reset)")
        }
        None => "off (VICTORY_ALLOCATOR_TRIM=1 turns it on)".to_owned(),
    };
    format!(
        "host lists alive {} (idle pool {}, thin back lists {}, in the air, landed or held by title lists {elsewhere}); \
         allocator trim {state}: allocators taken anew since the start {} of host lists and {} of preludes ({:.1} and \
         {:.1} a second over the last {window:.0} s); old allocators kept as they recorded little {} and {}; idle host \
         lists let go since the start {} from the pool and {} back lists; spare scratch chunks trimmed {} MB; new \
         allocators the device would not make {}",
        alive.lists,
        alive.idle,
        alive.backs,
        at(Count::ListsRenewed),
        at(Count::PreludesRenewed),
        rate(Count::ListsRenewed),
        rate(Count::PreludesRenewed),
        at(Count::ListsSmall),
        at(Count::PreludesSmall),
        at(Count::IdleLetGo),
        at(Count::BacksLetGo),
        at(Count::SpareBytes) >> 20,
        at(Count::Failed),
    )
}

/// Said every five seconds, from the frame-rate line's five-second part: the
/// line of [`line_text`], over the time since the last one.
pub(crate) fn log(alive: Alive) {
    static LAST: Mutex<Option<(std::time::Instant, [u64; COUNTS])>> = Mutex::new(None);
    let now = counts();
    let (before, window) = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let taken = std::time::Instant::now();
        let before = last.replace((taken, now));
        match before {
            Some((at, counts)) => (counts, taken.duration_since(at).as_secs_f64()),
            None => ([0; COUNTS], crate::host::now_ms() as f64 / 1000.0),
        }
    };
    tracing::info!("{}", line_text(seconds(), &alive, &now, &before, window));
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Option<u64> = Some(30);

    #[test]
    fn only_a_one_turns_the_trim_on() {
        assert_eq!(seconds_from(None, None), None);
        assert_eq!(seconds_from(Some("0"), None), None);
        assert_eq!(seconds_from(Some("true"), Some("60")), None);
        assert_eq!(seconds_from(Some("2"), None), None);
        assert_eq!(seconds_from(Some("1"), None), Some(DEFAULT_S));
    }

    #[test]
    fn the_seconds_are_a_number_within_limits() {
        assert_eq!(seconds_from(Some("1"), Some("45")), Some(45));
        assert_eq!(seconds_from(Some("1"), Some(" 45 ")), Some(45));
        assert_eq!(seconds_from(Some("1"), Some("1")), Some(MIN_S));
        assert_eq!(seconds_from(Some("1"), Some("99999")), Some(MAX_S));
        assert_eq!(seconds_from(Some("1"), Some("thirty")), Some(DEFAULT_S));
        assert_eq!(seconds_from(Some("1"), Some("")), Some(DEFAULT_S));
        // Seconds alone, without the switch, do nothing.
        assert_eq!(seconds_from(None, Some("60")), None);
    }

    #[test]
    fn off_or_young_keeps_the_allocator() {
        assert_eq!(verdict(None, 0, u64::MAX, u64::MAX), Verdict::Keep, "the trim is off");
        assert_eq!(verdict(S, 1_000, 30_999, 10_000), Verdict::Keep, "29.999 s old");
        // The clock read before the allocator was made (two threads' reads of it).
        assert_eq!(verdict(S, 5_000, 4_000, 10_000), Verdict::Keep);
    }

    #[test]
    fn an_old_allocator_that_recorded_much_is_swapped() {
        assert_eq!(verdict(S, 1_000, 31_000, SMALL), Verdict::Swap, "exactly as old as the seconds");
        assert_eq!(verdict(S, 0, 600_000, 50_000), Verdict::Swap);
    }

    #[test]
    fn an_old_allocator_that_recorded_little_is_reset_only() {
        assert_eq!(verdict(S, 0, 600_000, 0), Verdict::Small);
        assert_eq!(verdict(S, 0, 600_000, SMALL - 1), Verdict::Small);
    }

    #[test]
    fn a_swap_makes_the_age_of_a_new_allocator() {
        let mut age = Age::new(0);
        assert_eq!(age.reset(S, 10_000, 5_000), Verdict::Keep, "10 s old");
        assert_eq!(age.reset(S, 31_000, 100), Verdict::Swap, "the busiest cycle counts, not this one");
        assert_eq!(age, Age::new(31_000));
        assert_eq!(age.reset(S, 31_001, 5_000), Verdict::Keep, "a new allocator is young");
        assert_eq!(age.reset(S, 61_000, 5_000), Verdict::Swap);
    }

    #[test]
    fn a_small_allocator_stays_old_so_the_first_big_cycle_swaps_it() {
        let mut age = Age::new(0);
        assert_eq!(age.reset(S, 40_000, 10), Verdict::Small);
        assert_eq!(age.reset(S, 50_000, 10), Verdict::Small);
        assert_eq!(age, Age { born: 0, peak: 10 });
        assert_eq!(age.reset(S, 51_000, 4_000), Verdict::Swap, "it was never made new");
    }

    #[test]
    fn the_peak_is_the_busiest_cycle_since_the_allocator_was_made() {
        let mut age = Age::new(0);
        age.reset(S, 1_000, 900);
        age.reset(S, 2_000, 20);
        assert_eq!(age.peak, 900);
        assert_eq!(age.reset(S, 90_000, 0), Verdict::Swap);
        assert_eq!(age.peak, 0);
    }

    #[test]
    fn with_the_trim_off_the_age_never_changes() {
        let mut age = Age::new(5);
        assert_eq!(age.reset(None, 1_000_000, 1_000_000), Verdict::Keep);
        assert_eq!(age.born, 5);
    }

    #[test]
    fn an_allocator_that_could_not_be_made_is_asked_for_again_later() {
        let mut age = Age::new(0);
        assert_eq!(age.reset(S, 31_000, 5_000), Verdict::Swap);
        // The device said no: the same allocator serves, as old as the failure.
        let mut age = Age { born: 0, peak: 5_000 };
        age.failed(31_000);
        assert_eq!(age.born, 31_000);
        assert_eq!(age.reset(S, 32_000, 5_000), Verdict::Keep, "not asked again at once");
        assert_eq!(age.reset(S, 61_000, 5_000), Verdict::Swap, "asked again after the same time");
    }

    #[test]
    fn idle_things_older_than_the_seconds_go_oldest_first_but_a_warm_few_stay() {
        // Put away at 0, 1, ... 99 seconds; it is second 90 and nothing stays past 30 s.
        let pushed: Vec<u64> = (0..100).map(|s| s * 1000).collect();
        // Strictly older than 30 s: those put away before second 60 (60 of them).
        assert_eq!(let_go(pushed.iter().copied(), 90_000, 30), 60);
        // Exactly 30 s old stays.
        let from_sixty: Vec<u64> = (60..100).map(|s| s * 1000).collect();
        assert_eq!(let_go(from_sixty.iter().copied(), 90_000, 30), 0);
        assert_eq!(let_go(std::iter::empty(), 90_000, 30), 0);
        assert_eq!(let_go(pushed.iter().copied(), 20_000, 30), 0, "nothing is 30 s old yet");
    }

    #[test]
    fn the_warm_floor_keeps_the_newest_few_however_old() {
        let pushed = vec![0u64; WARM + 10];
        assert_eq!(let_go(pushed.iter().copied(), 1_000_000, 30), 10);
        let few = vec![0u64; WARM - 1];
        assert_eq!(let_go(few.iter().copied(), 1_000_000, 30), 0);
        let exact = vec![0u64; WARM];
        assert_eq!(let_go(exact.iter().copied(), 1_000_000, 30), 0);
    }

    #[test]
    fn things_put_away_out_of_order_stop_the_count_at_the_first_young_one() {
        // The first that is young ends it: the rest are behind it in the pool.
        let pushed: Vec<u64> = std::iter::repeat_n(0, 40).chain([99_000]).chain(std::iter::repeat_n(0, 40)).collect();
        assert_eq!(let_go(pushed.iter().copied(), 100_000, 30), 40);
    }

    fn counted(lists: u64) -> [u64; COUNTS] {
        // The places of `Count`.
        [lists, 45, 3200, 40, 80, 12, 64 << 20, 2]
    }

    #[test]
    fn the_line_says_what_is_alive_and_what_the_trim_did() {
        let alive = Alive { lists: 1513, idle: 512, backs: 130 };
        let before = [60, 36, 3000, 30, 70, 10, 32 << 20, 2];
        assert_eq!(
            line_text(S, &alive, &counted(120), &before, 5.0),
            "host lists alive 1513 (idle pool 512, thin back lists 130, in the air, landed or held by title lists 871); \
             allocator trim on (VICTORY_ALLOCATOR_TRIM=1: an allocator older than 30 s is taken anew at a reset): \
             allocators taken anew since the start 120 of host lists and 45 of preludes (12.0 and 1.8 a second over \
             the last 5 s); old allocators kept as they recorded little 3200 and 40; idle host lists let go since the \
             start 80 from the pool and 12 back lists; spare scratch chunks trimmed 64 MB; new allocators the device \
             would not make 2"
        );
    }

    #[test]
    fn the_line_says_when_the_trim_is_off() {
        let alive = Alive { lists: 1513, idle: 600, backs: 0 };
        let line = line_text(None, &alive, &[0; COUNTS], &[0; COUNTS], 5.0);
        assert!(
            line.starts_with(
                "host lists alive 1513 (idle pool 600, thin back lists 0, in the air, landed or held by title lists 913); \
                 allocator trim off (VICTORY_ALLOCATOR_TRIM=1 turns it on): allocators taken anew since the start 0 of host lists"
            ),
            "{line}"
        );
    }

    #[test]
    fn the_places_the_pools_name_are_never_more_than_what_is_alive() {
        // Counted at different moments by threads that do not stop: no wrapped number.
        let alive = Alive { lists: 100, idle: 90, backs: 40 };
        let line = line_text(S, &alive, &[0; COUNTS], &[0; COUNTS], 5.0);
        assert!(line.contains("held by title lists 0)"), "{line}");
    }

    #[test]
    fn a_count_that_went_backwards_is_no_rate() {
        let alive = Alive::default();
        let line = line_text(S, &alive, &counted(10), &counted(50), 5.0);
        assert!(line.contains("(0.0 and 0.0 a second over the last 5 s)"), "{line}");
    }

    #[test]
    fn the_counters_add_up_by_place() {
        let before = counts();
        count(Count::ListsRenewed, 3);
        count(Count::SpareBytes, 1 << 20);
        let after = counts();
        assert!(after[Count::ListsRenewed as usize] >= before[Count::ListsRenewed as usize] + 3);
        assert!(after[Count::SpareBytes as usize] >= before[Count::SpareBytes as usize] + (1 << 20));
    }
}
