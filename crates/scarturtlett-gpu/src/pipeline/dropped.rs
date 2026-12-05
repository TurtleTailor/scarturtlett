//! Why draws and dispatches were not run, counted in every build for a log
//! line of its own beside the frame rate's. The reason of each pipeline
//! ([`super::note_drop`]) is in diagnostics builds only: a release run said
//! how many were dropped, 2,200 to 3,000 a frame in one stretch with no
//! pipeline being made (session play-20261128-042746), and not why.

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Why {
    /// No pipeline of the title's was bound.
    NoPipeline,
    LeftOut,
    BeingMade,
    NotTranslated,
    /// The host would not make it.
    Refused,
    /// A stage of the ray-tracing structure builder, which is off.
    BuilderOff,
    /// It has a host pipeline; what it reads could not be prepared.
    NotPrepared,
    /// Left out only by `VICTORY_SKIP_PIPELINES_FILE` (no other rule did).
    /// Counted where the pipeline is asked for (`make::ready`, so indirect
    /// draws too), not by [`super::count_not_run`].
    SkipFile,
}

/// How many [`Why`] there are.
const KINDS: usize = 8;

/// Each [`Why`], in its order, as the line says it.
const SAID: [&str; KINDS] = [
    "no pipeline bound",
    "pipeline left out on purpose",
    "pipeline still being made",
    "a shader does not translate",
    "the host refused the pipeline",
    "ray-tracing builder off",
    "its resources not prepared",
    "pipeline left out by the skip file (VICTORY_SKIP_PIPELINES_FILE)",
];

/// What a title pipeline says of itself when a draw of it is not run.
#[derive(Clone, Copy, Debug)]
pub(crate) struct State {
    pub(crate) left_out: bool,
    /// Left out by the skip file alone (`left_out` is true then too).
    pub(crate) by_file: bool,
    /// `None`: not made yet; else whether there is a host pipeline.
    pub(crate) made: Option<bool>,
    /// A shader of it did not translate.
    pub(crate) untranslated: bool,
}

/// Why a draw of `pipeline` (`None`: none bound) was not run.
pub(crate) fn why(pipeline: Option<State>) -> Why {
    match pipeline {
        None => Why::NoPipeline,
        Some(State { by_file: true, .. }) => Why::SkipFile,
        Some(State { left_out: true, .. }) => Why::LeftOut,
        Some(State { made: None, .. }) => Why::BeingMade,
        Some(State { made: Some(false), untranslated: true, .. }) => Why::NotTranslated,
        Some(State { made: Some(false), .. }) => Why::Refused,
        Some(State { made: Some(true), .. }) => Why::NotPrepared,
    }
}

static COUNTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
/// Of [`Why::NotPrepared`]: indexed draws whose index buffer has no host copy.
static NO_INDEX_COPY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn count(why: Why) {
    COUNTS[why as usize].fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn count_no_index_copy() {
    NO_INDEX_COPY.fetch_add(1, Ordering::Relaxed);
}

/// The line for `counts` over `frames` frames; `None` if nothing was dropped.
fn line(counts: [u64; KINDS], no_index_copy: u64, frames: f64) -> Option<String> {
    let frames = frames.max(1.0);
    let a_frame = |n: u64| n as f64 / frames;
    let reasons: Vec<String> = SAID
        .iter()
        .zip(counts)
        .filter(|&(_, n)| n > 0)
        .map(|(said, n)| format!("{said} {:.1}", a_frame(n)))
        .collect();
    if reasons.is_empty() {
        return None;
    }
    let mut line = format!("draws and dispatches not run, a frame, by why: {}", reasons.join(", "));
    if counts[Why::NotPrepared as usize] > 0 {
        line.push_str(&format!(
            " (of them indexed draws without a host copy of their index buffer: {:.1})",
            a_frame(no_index_copy)
        ));
    }
    Some(line)
}

/// [`line`] of what was counted since the last call.
pub(crate) fn take_line(frames: f64) -> Option<String> {
    let counts = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    line(counts, NO_INDEX_COPY.swap(0, Ordering::Relaxed), frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(left_out: bool, made: Option<bool>, untranslated: bool) -> Option<State> {
        Some(State { left_out, by_file: false, made, untranslated })
    }

    #[test]
    fn a_draw_not_run_is_counted_by_why() {
        assert_eq!(why(None), Why::NoPipeline);
        // Left out on purpose is never made: not "still being made".
        assert_eq!(why(state(true, None, false)), Why::LeftOut);
        assert_eq!(why(state(false, None, false)), Why::BeingMade);
        assert_eq!(why(state(false, Some(false), true)), Why::NotTranslated);
        assert_eq!(why(state(false, Some(false), false)), Why::Refused);
        assert_eq!(why(state(false, Some(true), false)), Why::NotPrepared);
    }

    /// What only the skip file left out has a reason of its own; one that
    /// another rule left out is "left out on purpose" as before, file or not.
    #[test]
    fn a_pipeline_the_skip_file_alone_left_out_is_told_apart() {
        let by_file = Some(State { left_out: true, by_file: true, made: None, untranslated: false });
        assert_eq!(why(by_file), Why::SkipFile);
        assert_eq!(why(state(true, None, false)), Why::LeftOut);
        // The reasons stay in the order of the line.
        assert_eq!(Why::SkipFile as usize, KINDS - 1);
        assert_eq!(SAID.len(), KINDS);
        assert_eq!(COUNTS.len(), KINDS);
    }

    #[test]
    fn the_line_says_each_reason_per_frame_and_nothing_without_drops() {
        assert_eq!(line([0; KINDS], 0, 10.0), None);
        let said = line([20, 0, 5, 0, 0, 0, 40, 0], 30, 10.0).expect("a line");
        assert_eq!(
            said,
            "draws and dispatches not run, a frame, by why: no pipeline bound 2.0, pipeline still being made 0.5, \
             its resources not prepared 4.0 (of them indexed draws without a host copy of their index buffer: 3.0)"
        );
        // Without the last reason the note on index buffers is not said.
        let said = line([10, 0, 0, 0, 0, 0, 0, 0], 0, 10.0).expect("a line");
        assert_eq!(said, "draws and dispatches not run, a frame, by why: no pipeline bound 1.0");
        // The skip file's own reason comes last.
        let said = line([0, 2, 0, 0, 0, 0, 0, 30], 0, 10.0).expect("a line");
        assert_eq!(
            said,
            "draws and dispatches not run, a frame, by why: pipeline left out on purpose 0.2, \
             pipeline left out by the skip file (VICTORY_SKIP_PIPELINES_FILE) 3.0"
        );
    }
}
