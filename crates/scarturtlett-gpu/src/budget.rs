//! Following the budget the system gives the card (`VICTORY_FOLLOW_BUDGET=1`).
//!
//! The system's budget for the process is not fixed: another program that
//! takes card memory (a video in 4K) lowers it (seen: 5,233 MB to 4,842 MB)
//! while the layer's use stays where it was (5,335 MB, 500 MB over), and the
//! system then moves card memory into the PC's: GPU time per frame went from
//! 42-47 ms to 56-71 ms. Nothing in the layer looked at the budget falling
//! below its use: the texture queue counts the free parts of the texture
//! blocks as room, but those go back to the card only when a whole block is
//! empty.
//!
//! While the card's use is over its budget (as the system counts both, at the
//! cadence the tree already asks it: once a submission by the sweep, once a
//! second by the pool; the notification the system also offers for a budget
//! change would only tell the same a moment earlier):
//! - no new block of textures is made for a texture that can wait
//!   (`crate::resource::block_room`; one a draw reads now still gets its block,
//!   as with the gate, `crate::pool::gate`);
//! - the pool gives back all its empty blocks (`crate::pool::room`) and places
//!   pieces in the fullest block first, so that the emptiest block drains
//!   (`crate::pool::Ripe::now`);
//! - the sweep lets idle host copies go, those idle 1.5 s, as many bytes as
//!   the card is over plus a margin less what was given back a moment ago and
//!   rests in the blocks ([`rule`]; `crate::resource::let_go_idle` takes only
//!   copies no list and no slot holds, as always).
//!
//! What it did is counted ([`line`]). Off by default.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

const MB: u64 = 1 << 20;

/// How long a copy must have been idle to be let go for the budget (ms).
const IDLE_MS: u64 = 1_500;
/// Bytes let go beyond what the card is over: blocks go back whole, and the
/// copies given back that rest 2.5 s in the blocks are not counted twice.
const MARGIN: u64 = 128 * MB;
/// A budget that falls by this much between two looks is counted as a fall.
const FALL: u64 = 64 * MB;
/// The longest stretch between two looks that counts as time over the budget
/// (ms): the sweep looks once a submission, a longer gap is a hitch.
const LONGEST_GAP_MS: u64 = 2_000;

/// Whether the layer follows a falling budget (`VICTORY_FOLLOW_BUDGET=1`; off
/// unless set).
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FOLLOW_BUDGET").is_some_and(|v| v == "1"))
}

/// The bytes by which the card's use (`used`) is past the system's budget
/// for it; none without a budget.
pub(crate) fn over_by(budget: u64, used: u64) -> u64 {
    if budget == 0 { 0 } else { used.saturating_sub(budget) }
}

/// How many bytes of host copies the sweep should let go for a card that is
/// `over` its budget, with `resting` bytes of pieces given back that still
/// rest in the blocks (they count: the card's use does not show them yet).
pub(crate) fn sweep_need(over: u64, resting: u64) -> u64 {
    if over == 0 { 0 } else { (over + MARGIN).saturating_sub(resting) }
}

/// The sweep's rule (idle time of a copy that may go, bytes at most; see
/// `crate::host::vram_keep_below`) with `need` bytes to let go
/// ([`sweep_need`]): copies idle [`IDLE_MS`] go, at least that many bytes
/// (what the rule lets go anyway goes too). Returns the rule and whether it
/// was changed.
pub(crate) fn rule(rule: (u64, u64), need: u64) -> ((u64, u64), bool) {
    if need == 0 {
        return (rule, false);
    }
    let (idle_ms, most) = rule;
    // (`u64::MAX`: no limit on the bytes, only on the idle time.)
    let most = if most == u64::MAX { need } else { most.max(need) };
    ((idle_ms.min(IDLE_MS), most), true)
}

/// What the looks at the budget have found, since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    /// The budget at the last look, the lowest seen, and how many times it
    /// fell by [`FALL`] or more between two looks.
    pub budget: u64,
    pub lowest: u64,
    pub falls: u64,
    /// The bytes over the budget at the last look, the most, the times the
    /// card went over after being under, the looks that found it over, and
    /// the milliseconds spent over.
    pub over: u64,
    pub most_over: u64,
    pub episodes: u64,
    pub looks_over: u64,
    pub over_ms: u64,
    /// When the last look was (ms; 0: none yet).
    pub last_ms: u64,
}

impl Tally {
    /// A look at `budget` and `used` (the card's own memory as the system
    /// counts it) at `now` ms. The time since the last look counts as over
    /// the budget if that look found the card over it.
    pub(crate) fn look(&mut self, budget: u64, used: u64, now: u64) {
        let over = over_by(budget, used);
        if self.budget != 0 && budget + FALL <= self.budget {
            self.falls += 1;
        }
        self.budget = budget;
        self.lowest = if self.lowest == 0 { budget } else { self.lowest.min(budget) };
        if self.over > 0 && self.last_ms != 0 {
            self.over_ms += now.saturating_sub(self.last_ms).min(LONGEST_GAP_MS);
        }
        if over > 0 {
            if self.over == 0 {
                self.episodes += 1;
            }
            self.looks_over += 1;
            self.most_over = self.most_over.max(over);
        }
        self.over = over;
        self.last_ms = now;
    }
}

static TALLY: Mutex<Tally> = Mutex::new(Tally {
    budget: 0,
    lowest: 0,
    falls: 0,
    over: 0,
    most_over: 0,
    episodes: 0,
    looks_over: 0,
    over_ms: 0,
    last_ms: 0,
});

/// The bytes over at the last look, for the places that ask often.
static OVER: AtomicU64 = AtomicU64::new(0);

/// Since the start: looks of the sweep whose rule this changed, the host
/// copies they let go and their bytes; asks for a new block of textures
/// turned down while over.
pub(crate) static DONE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub(crate) const SWEEPS: usize = 0;
pub(crate) const COPIES: usize = 1;
pub(crate) const BYTES: usize = 2;
pub(crate) const NO_BLOCK: usize = 3;

/// A look at the card's memory (`memory` as `Host::video_memory` gives it).
/// Called where the tree already asks it: by the sweep and by the pool.
/// (Counts whether or not the layer follows the budget, so the line says what
/// the budget did in a run that did not.)
pub(crate) fn note(memory: Option<[u64; 4]>) {
    let Some([budget, used, ..]) = memory else { return };
    let tally = {
        let mut tally = TALLY.lock().unwrap_or_else(|e| e.into_inner());
        tally.look(budget, used, crate::host::now_ms());
        *tally
    };
    OVER.store(tally.over, Ordering::Relaxed);
}

/// Whether the layer follows the budget and the card was over it at the last
/// look.
pub(crate) fn following() -> bool {
    on() && OVER.load(Ordering::Relaxed) > 0
}

/// The log's line.
pub(crate) fn line() -> String {
    let t = *TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let [sweeps, copies, bytes, no_block] = DONE.each_ref().map(|n| n.load(Ordering::Relaxed));
    let back = crate::pool::fill()[11];
    let now = if t.budget == 0 {
        "the budget has not been looked at".to_owned()
    } else if t.over > 0 {
        format!("the budget is {} MB, {} MB over it", t.budget >> 20, t.over >> 20)
    } else {
        format!("the budget is {} MB, not over it", t.budget >> 20)
    };
    format!(
        "following the card's budget (VICTORY_FOLLOW_BUDGET{}): {now}; since the start the lowest budget seen {} MB, {} falls of 64 MB or \
         more between looks, {} times over it, at most {} MB over, {:.1} s over it in all ({} looks); {sweeps} looks of the sweep let go \
         {copies} host copies ({} MB) for it, {no_block} asks for a new block of textures turned down while over, {back} blocks given \
         back to the card while over",
        if on() { "=1" } else { ": off" },
        t.lowest >> 20,
        t.falls,
        t.episodes,
        t.most_over >> 20,
        t.over_ms as f64 / 1e3,
        t.looks_over,
        bytes >> 20
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_is_over_when_its_use_passes_the_budget() {
        assert_eq!(over_by(4842 * MB, 5335 * MB), 493 * MB);
        assert_eq!(over_by(5233 * MB, 5233 * MB), 0);
        assert_eq!(over_by(5233 * MB, 5214 * MB), 0);
        // No budget said: nothing is over.
        assert_eq!(over_by(0, 5335 * MB), 0);
    }

    #[test]
    fn the_sweep_lets_go_what_the_card_is_over_less_what_rests() {
        // Nothing over: nothing to let go, the rule stands.
        assert_eq!(sweep_need(0, 0), 0);
        assert_eq!(rule((600_000, u64::MAX), 0), ((600_000, u64::MAX), false));
        // 493 MB over: that and a margin, copies idle 1.5 s.
        let need = sweep_need(493 * MB, 0);
        assert_eq!(need, 493 * MB + MARGIN);
        assert_eq!(rule((600_000, u64::MAX), need), ((IDLE_MS, 493 * MB + MARGIN), true));
        // What was given back a moment ago and rests in the blocks counts.
        assert_eq!(sweep_need(493 * MB, 300 * MB), 193 * MB + MARGIN);
        assert_eq!(sweep_need(493 * MB, 2000 * MB), 0);
        // A rule with a shorter idle time and a larger limit keeps both.
        assert_eq!(rule((1_000, 900 * MB), need), ((1_000, 900 * MB), true));
        assert_eq!(rule((5_000, 100 * MB), need), ((IDLE_MS, 493 * MB + MARGIN), true));
    }

    #[test]
    fn a_budget_that_falls_below_the_use_is_counted() {
        let mut t = Tally::default();
        // Under: 5,233 MB of budget, 5,214 in use.
        t.look(5233 * MB, 5214 * MB, 1_000);
        assert_eq!((t.over, t.episodes, t.falls, t.over_ms), (0, 0, 0, 0));
        // Another program takes memory: the budget falls to 4,842 and the use stays.
        t.look(4842 * MB, 5335 * MB, 1_100);
        assert_eq!((t.over, t.episodes, t.falls, t.lowest), (493 * MB, 1, 1, 4842 * MB));
        assert_eq!(t.over_ms, 0, "the 100 ms before the fall were under it");
        // Two more looks over it: their time counts, the episode does not repeat.
        t.look(4842 * MB, 5335 * MB, 1_600);
        t.look(4842 * MB, 5100 * MB, 2_100);
        assert_eq!((t.over, t.episodes, t.looks_over, t.over_ms, t.most_over), (258 * MB, 1, 3, 1_000, 493 * MB));
        // Back under: the look that finds it is the end of the time over.
        t.look(4842 * MB, 4700 * MB, 2_600);
        assert_eq!((t.over, t.over_ms), (0, 1_500));
        t.look(4842 * MB, 4700 * MB, 3_100);
        assert_eq!(t.over_ms, 1_500, "under it, no time counts");
        // A second fall below the use is another episode; a long gap is a hitch.
        t.look(4600 * MB, 4700 * MB, 4_000);
        t.look(4600 * MB, 4700 * MB, 60_000);
        assert_eq!((t.episodes, t.falls, t.lowest), (2, 2, 4600 * MB));
        assert_eq!(t.over_ms, 1_500 + LONGEST_GAP_MS);
        // A small movement of the budget is no fall.
        t.look(4580 * MB, 4700 * MB, 60_100);
        assert_eq!(t.falls, 2);
    }
}
