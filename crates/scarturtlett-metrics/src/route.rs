//! The keyboard steps of a route and the detector of the moment the scene
//! under test starts.

use crate::scarturtlett_log::FrameLine;

/// One keyboard step: a line to hand to the key sender at a time after the
/// scene started.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Seconds after the scene started at which the step is due.
    pub at_s: f64,
    /// The line to send, for example `W 1`.
    pub line: String,
}

/// Parses a route such as `95:S 3;101.59:D 0.25` into steps sorted by time.
///
/// Items are separated by `;` or by a line break, so a route may be written on
/// one long line or on one line per step. An item that is not `<seconds>:<line>`
/// with a finite, non-negative time and a non-empty line is ignored. Steps that
/// are due at the same time keep the order in which they were written.
pub fn parse_steps(text: &str) -> Vec<Step> {
    let mut steps: Vec<Step> = text
        .split([';', '\n', '\r'])
        .filter_map(parse_step)
        .collect();
    // A stable sort, so steps due at the same time stay in written order.
    steps.sort_by(|a, b| a.at_s.total_cmp(&b.at_s));
    steps
}

/// One `<seconds>:<line>` item, or `None` if it is malformed.
fn parse_step(item: &str) -> Option<Step> {
    let (at, line) = item.split_once(':')?;
    let at_s: f64 = at.trim().parse().ok()?;
    let line = line.trim();
    // `parse` accepts `NaN`, `inf` and signs; none of them is a time.
    if !at_s.is_finite() || at_s < 0.0 || line.is_empty() {
        return None;
    }
    Some(Step {
        at_s,
        line: line.to_owned(),
    })
}

/// Draws per frame from which a frame counts as part of the scene unless the
/// run says otherwise. It is the lower edge of the first draw-count band of a
/// run summary, and was chosen for the one title measured so far; `bench`
/// takes it as an option and writes the value used into the run header.
pub const DEFAULT_SCENE_DRAWS: u32 = 1000;
/// How many heavy frame lines in a row start the scene.
const HEAVY_FRAMES_IN_A_ROW: u32 = 2;

/// Detects the start of the scene: draws per frame stay at the heavy level for
/// two frame lines in a row. A single heavy frame is not enough, because a
/// loading screen can flash one.
#[derive(Debug)]
pub struct SceneDetector {
    heavy_draws: u32,
    heavy_in_a_row: u32,
}

impl Default for SceneDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneDetector {
    /// A detector that has seen no frame, with the default threshold
    /// ([`DEFAULT_SCENE_DRAWS`]).
    pub fn new() -> Self {
        Self::with_threshold(DEFAULT_SCENE_DRAWS)
    }

    /// A detector for which a frame is heavy from `heavy_draws` draws per
    /// frame.
    pub fn with_threshold(heavy_draws: u32) -> Self {
        Self {
            heavy_draws,
            heavy_in_a_row: 0,
        }
    }

    /// Feeds the next frame line. Returns `true` once the scene has started,
    /// and keeps returning `true` for every further heavy frame.
    pub fn feed(&mut self, f: &FrameLine) -> bool {
        if f.draws >= self.heavy_draws {
            self.heavy_in_a_row = self.heavy_in_a_row.saturating_add(1);
        } else {
            self.heavy_in_a_row = 0;
        }
        self.heavy_in_a_row >= HEAVY_FRAMES_IN_A_ROW
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(draws: u32) -> FrameLine {
        FrameLine {
            utc: "2026-11-29T03:42:07.120473Z".into(),
            fps: 30.0,
            frame_ms: 33.3,
            preparing_ms: 1.4,
            gpu_wait_ms: 0.0,
            copy_back_ms: 0.0,
            draws,
            dropped: 0,
            being_made: 0,
            textures_waiting: None,
        }
    }

    fn step(at_s: f64, line: &str) -> Step {
        Step {
            at_s,
            line: line.into(),
        }
    }

    #[test]
    fn steps_parse_and_sort() {
        assert_eq!(
            parse_steps("101.59:D 0.25;95:S 3"),
            [step(95.0, "S 3"), step(101.59, "D 0.25")]
        );
    }

    #[test]
    fn steps_skip_malformed() {
        assert_eq!(parse_steps("x:W;12:;7:W 1;;"), [step(7.0, "W 1")]);
    }

    #[test]
    fn scene_needs_two_consecutive_heavy_frames() {
        let mut detector = SceneDetector::new();
        let seen: Vec<bool> = [1200, 300, 1500, 1600]
            .into_iter()
            .map(|draws| detector.feed(&frame(draws)))
            .collect();
        assert_eq!(seen, [false, false, false, true]);
    }

    // Beyond the brief: the edges of the format and of the threshold.

    #[test]
    fn steps_accept_line_breaks_blanks_and_a_trailing_newline() {
        let text = " 2 : W 1 \r\n\r\n1:A\n3:S 2;\n";
        assert_eq!(
            parse_steps(text),
            [step(1.0, "A"), step(2.0, "W 1"), step(3.0, "S 2")]
        );
    }

    #[test]
    fn steps_with_a_non_finite_or_negative_time_are_ignored() {
        assert_eq!(parse_steps("NaN:W;inf:W;-1:W;-0.5:W;1e400:W"), []);
        assert_eq!(parse_steps("0:Enter"), [step(0.0, "Enter")]);
    }

    #[test]
    fn steps_that_are_due_together_keep_their_written_order() {
        assert_eq!(
            parse_steps("5:B;5:A;5:C"),
            [step(5.0, "B"), step(5.0, "A"), step(5.0, "C")]
        );
    }

    #[test]
    fn a_step_line_may_contain_a_colon() {
        assert_eq!(parse_steps("4:key a:b"), [step(4.0, "key a:b")]);
    }

    #[test]
    fn empty_text_has_no_steps() {
        assert_eq!(parse_steps(""), []);
        assert_eq!(parse_steps("  ;\n ;"), []);
    }

    #[test]
    fn the_heavy_threshold_is_one_thousand_draws() {
        let mut detector = SceneDetector::new();
        assert!(!detector.feed(&frame(999)));
        assert!(!detector.feed(&frame(999)));
        assert!(!detector.feed(&frame(1000)));
        assert!(detector.feed(&frame(1000)));
    }

    #[test]
    fn the_threshold_can_be_chosen() {
        let mut detector = SceneDetector::with_threshold(300);
        assert!(!detector.feed(&frame(299)));
        assert!(!detector.feed(&frame(300)));
        assert!(detector.feed(&frame(300)));
        assert_eq!(DEFAULT_SCENE_DRAWS, 1000);
    }

    #[test]
    fn the_detector_stays_on_while_the_frames_stay_heavy() {
        let mut detector = SceneDetector::new();
        assert!(!detector.feed(&frame(5000)));
        assert!(detector.feed(&frame(5000)));
        assert!(detector.feed(&frame(5000)));
    }

    #[test]
    fn a_light_frame_restarts_the_count() {
        let mut detector = SceneDetector::new();
        assert!(!detector.feed(&frame(4000)));
        assert!(!detector.feed(&frame(10)));
        assert!(!detector.feed(&frame(4000)));
        assert!(detector.feed(&frame(4000)));
    }
}
