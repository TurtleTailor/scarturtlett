//! `VICTORY_BARRIER_STATS=1`: what barriers the host lists record, per frame, and what the three rules for
//! full waits leave out of them (`crate::quiet`). Ported from the NVIDIA fork (see PORTS.md), in every build;
//! off by default, and then one cached flag read per `ResourceBarrier` call.
//!
//! Every `ResourceBarrier` the layer records goes through [`rb`] and is counted by kind. The rules' counters
//! ([`count`]) are kept all the time (one relaxed addition at a wait); they are said in the line of
//! `VICTORY_BARRIER_STATS=1`, and in a line of their own whenever a rule is on. With a rule off the line says
//! what it would leave out ("off: would be"): the same count, taken as the waits are asked for, with the
//! other rules' effects as they are.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::*;

/// Whether `VICTORY_BARRIER_STATS` is on (read once).
#[inline]
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BARRIER_STATS"))
}

/// What a counter counts.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Rule {
    /// `ResourceBarrier` calls.
    Calls,
    /// Their transition barriers, UAV barriers on every resource and on one, aliasing barriers.
    Transition,
    GlobalUav,
    ResourceUav,
    Aliasing,
    /// Enhanced `Barrier` calls, and the global, buffer and texture barriers in them.
    EnhancedCalls,
    EnhancedGlobal,
    EnhancedBuffer,
    EnhancedTexture,
    /// Full waits (UAV barriers) the title's calls asked of the rules: each UAV barrier of a call, the
    /// wait the layer adds for a barrier on a buffer, each pipeline sync and barrier group.
    Asked,
    /// Of them, the UAV barriers recorded.
    Recorded,
    /// Left out by `VICTORY_QUIET_WAITS`: nothing that writes was recorded since the last full wait.
    Quiet,
    /// Left out by `VICTORY_UAV_FOLD`: covered by another UAV barrier of the same call.
    Folded,
    /// Left out by `VICTORY_UAV_FOLD`: nothing that writes was recorded since the last full wait.
    FoldQuiet,
    /// Left out by `VICTORY_WAIT_SHARE`: straight after another full wait, only bindings between.
    Shared,
    /// Waits of the argument clamps' passes (before the dispatch, and after it in a single clamp's pass),
    /// and those left out by `VICTORY_QUIET_WAITS`.
    ClampAsked,
    ClampQuiet,
}

const SLOTS: usize = Rule::ClampQuiet as usize + 1;

static COUNT: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

/// Adds `n` to a counter.
#[inline]
pub(crate) fn count(what: Rule, n: u64) {
    COUNT[what as usize].fetch_add(n, Relaxed);
}

/// What a counter holds now (for tests).
#[cfg(test)]
pub(crate) fn counted(what: Rule) -> u64 {
    COUNT[what as usize].load(Relaxed)
}

/// Records `barriers` on `list`, counted by kind when the statistics are on.
///
/// # Safety
/// As `ID3D12GraphicsCommandList::ResourceBarrier`.
#[inline]
pub(crate) unsafe fn rb(list: &ID3D12GraphicsCommandList, barriers: &[D3D12_RESOURCE_BARRIER]) {
    if on() {
        count(Rule::Calls, 1);
        for b in barriers {
            match b.Type {
                D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => count(Rule::Transition, 1),
                D3D12_RESOURCE_BARRIER_TYPE_ALIASING => count(Rule::Aliasing, 1),
                D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                    // SAFETY: the type says which member is set.
                    if unsafe { &b.Anonymous.UAV }.pResource.is_none() {
                        count(Rule::GlobalUav, 1);
                    } else {
                        count(Rule::ResourceUav, 1);
                    }
                }
                _ => {}
            }
        }
    }
    // SAFETY: the caller's.
    unsafe { list.ResourceBarrier(barriers) };
}

/// An enhanced `Barrier` call with this many global, buffer and texture barriers.
pub(crate) fn enhanced(globals: usize, buffers: usize, textures: usize) {
    if on() {
        count(Rule::EnhancedCalls, 1);
        count(Rule::EnhancedGlobal, globals as u64);
        count(Rule::EnhancedBuffer, buffers as u64);
        count(Rule::EnhancedTexture, textures as u64);
    }
}

/// `on` or `off: would be`, for what a rule leaves out.
fn said(on: bool) -> &'static str {
    if on { "on" } else { "off: would be" }
}

/// What the rules left out, per frame, as the text of the lines.
fn rules_text(c: &[f64]) -> String {
    let at = |r: Rule| c[r as usize];
    format!(
        "full waits the title's calls asked for {:.0} (each UAV barrier of a call, the wait the layer adds for a barrier on \
         a buffer, each pipeline sync and barrier group): recorded {:.0}; left out ({}) by VICTORY_QUIET_WAITS \
         (nothing that writes since the last full wait) {:.0}, by VICTORY_UAV_FOLD ({}) {:.0} covered by another of \
         the same call and {:.0} with nothing written since the last, by VICTORY_WAIT_SHARE ({}) {:.0} (straight \
         after another full wait, only bindings between; needs VICTORY_THIN=1); the argument clamps' waits ({}): \
         {:.0} asked for, {:.0} left out",
        at(Rule::Asked),
        at(Rule::Recorded),
        said(crate::quiet::quiet_waits()),
        at(Rule::Quiet),
        said(crate::quiet::uav_fold()),
        at(Rule::Folded),
        at(Rule::FoldQuiet),
        said(crate::quiet::wait_share()),
        at(Rule::Shared),
        said(crate::quiet::quiet_waits()),
        at(Rule::ClampAsked),
        at(Rule::ClampQuiet),
    )
}

/// The lines of the frame-rate report: since the last, per frame. The statistics' own line with
/// `VICTORY_BARRIER_STATS=1`; the rules' alone when a rule is on and the statistics are not.
pub(crate) fn log(frames: f64) {
    let rules = crate::quiet::quiet_waits() || crate::quiet::uav_fold() || crate::quiet::wait_share();
    if !on() && !rules {
        return;
    }
    let c: Vec<f64> = COUNT.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
    if on() {
        tracing::info!("{}", stats_text(&c));
    } else {
        tracing::info!("waits per frame, {}", rules_text(&c));
    }
}

/// The statistics' line, from the counts per frame.
fn stats_text(c: &[f64]) -> String {
    let at = |r: Rule| c[r as usize];
    format!(
        "barrier stats per frame (VICTORY_BARRIER_STATS=1): ResourceBarrier calls {:.0} with barriers: transition {:.0}, \
         UAV on every resource {:.0}, UAV on one resource {:.0}, aliasing {:.0}; enhanced Barrier calls {:.0} with \
         global {:.0}, buffer {:.0}, texture {:.0}; {}",
        at(Rule::Calls),
        at(Rule::Transition),
        at(Rule::GlobalUav),
        at(Rule::ResourceUav),
        at(Rule::Aliasing),
        at(Rule::EnhancedCalls),
        at(Rule::EnhancedGlobal),
        at(Rule::EnhancedBuffer),
        at(Rule::EnhancedTexture),
        rules_text(c),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_says_what_each_rule_left_out() {
        let _rules = crate::quiet::Rules::set(false, false, false);
        let mut c = vec![0.0; SLOTS];
        c[Rule::Asked as usize] = 100.0;
        c[Rule::Recorded as usize] = 40.0;
        c[Rule::Quiet as usize] = 25.0;
        c[Rule::Folded as usize] = 12.0;
        c[Rule::FoldQuiet as usize] = 8.0;
        c[Rule::Shared as usize] = 15.0;
        c[Rule::ClampAsked as usize] = 30.0;
        c[Rule::ClampQuiet as usize] = 9.0;
        let text = rules_text(&c);
        for want in ["asked for 100", "recorded 40", "(nothing that writes since the last full wait) 25", "12 covered", "8 with nothing", "VICTORY_WAIT_SHARE (off: would be) 15", "30 asked for, 9 left out"] {
            assert!(text.contains(want), "{want:?} in {text:?}");
        }
    }

    #[test]
    fn the_statistics_line_says_each_kind_of_barrier() {
        let mut c = vec![0.0; SLOTS];
        c[Rule::Calls as usize] = 900.0;
        c[Rule::Transition as usize] = 700.0;
        c[Rule::GlobalUav as usize] = 150.0;
        c[Rule::ResourceUav as usize] = 20.0;
        c[Rule::Aliasing as usize] = 30.0;
        c[Rule::EnhancedCalls as usize] = 11.0;
        let text = stats_text(&c);
        for want in [
            "(VICTORY_BARRIER_STATS=1): ResourceBarrier calls 900 with barriers: transition 700",
            "UAV on every resource 150, UAV on one resource 20, aliasing 30",
            "enhanced Barrier calls 11 with global 0",
            "full waits the title's calls asked for 0",
        ] {
            assert!(text.contains(want), "{want:?} in {text:?}");
        }
    }

    #[test]
    fn counters_add_up() {
        // (Other tests count too, at the same time: at least what is added here.)
        let before = COUNT[Rule::EnhancedTexture as usize].load(Relaxed);
        count(Rule::EnhancedTexture, 3);
        count(Rule::EnhancedTexture, 4);
        assert!(COUNT[Rule::EnhancedTexture as usize].load(Relaxed) - before >= 7);
    }
}
