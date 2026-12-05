//! Parser for the log lines written by the scarturtlett runtime.
//!
//! Three kinds of line matter for measurement: the frame summary (a mean over
//! about five seconds), the texture queue's room report, and the
//! `# console=... switches:` header. Each is recognised by fixed text anchors,
//! not by a regular expression. A line that lacks any mandatory field (for
//! instance because it was cut off when the process was killed) yields `None`;
//! the parser never panics. Terminal colour codes (`ESC [ ... m`) are removed
//! before the line is read, so a log written with colours still parses. A log
//! in UTF-16 (what a PowerShell `*>` redirection writes) does not, and the line
//! reader of the caller has to say so: see `docs/perf/method.md`.
//!
//! [`FrameLine`] is the shape of one frame summary in the log of a runtime that
//! is measured from outside (the `scarturtlett` binary, or any other layer
//! whose log is read). Per-frame metrics that a runtime records itself need a
//! record of their own and must not be added here.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// One frame summary line. The layers write it about every five seconds; its
/// frame time is the mean over that interval, and `draws` is the mean number
/// of draw calls per frame over it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameLine {
    /// Timestamp at the start of the line, as written (a label only).
    pub utc: String,
    /// Frames per second.
    pub fps: f64,
    /// Mean frame time in milliseconds.
    pub frame_ms: f64,
    /// Milliseconds per frame spent preparing the frame.
    pub preparing_ms: f64,
    /// Milliseconds per frame spent waiting on the GPU.
    pub gpu_wait_ms: f64,
    /// Milliseconds per frame spent copying results back.
    pub copy_back_ms: f64,
    /// Draw calls per frame.
    pub draws: u32,
    /// Draws dropped for lack of a host pipeline.
    pub dropped: u32,
    /// Host pipelines currently being made.
    pub being_made: u32,
    /// Textures waiting in the upload queue; `None` when the line has no
    /// texture tail.
    pub textures_waiting: Option<u32>,
}

/// One report of the texture queue's room against its budget.
///
/// The figures are the layer's own. `in_use_mb` is the first term of the sum
/// that the layer builds (`688 MB in use - 33 MB free ... + ... = 2763 MB`), and
/// during a scene it follows the layer's reading of its video memory use; it
/// is not "the queue's room in use". The quantity that the layer itself tests
/// against its line is the sum, `committed_mb`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomLine {
    /// Timestamp at the start of the line, as written (a label only).
    pub utc: String,
    /// The first figure of the line, `N MB in use`, in megabytes.
    pub in_use_mb: u32,
    /// The sum that the layer compares with its line (the number before
    /// `MB against a line of`), in megabytes; `None` if the line does not
    /// carry it in the expected place.
    #[serde(default)]
    pub committed_mb: Option<u32>,
    /// Megabytes of the line the queue may not cross.
    pub line_mb: u32,
    /// Megabytes of the whole budget printed on this line. The budget moves
    /// during a run (it is what Windows offers at that moment).
    pub budget_mb: u32,
    /// Whether the layer says that it still has room (`room`, as against
    /// `no room`).
    pub has_room: bool,
}

/// The `# console=... build=... switches: ...` header line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwitchesLine {
    /// Console profile name.
    pub console: String,
    /// Build kind.
    pub build: String,
    /// Environment switches as `(name, value)` pairs, in the order written.
    pub switches: Vec<(String, String)>,
}

/// A recognised log line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LogEvent {
    /// Frame summary (about five seconds).
    Frame(FrameLine),
    /// Texture queue room report.
    Room(RoomLine),
    /// Switches header.
    Switches(SwitchesLine),
}

/// Parses one log line. Returns `None` for lines of other kinds and for lines
/// that lack a mandatory field, such as a line cut off mid-write.
///
/// The parser looks for fixed text anchors and never indexes by position, so
/// no input can make it panic.
pub fn parse_line(line: &str) -> Option<LogEvent> {
    let line = strip_colour_codes(line);
    let line = line.trim();
    if line.starts_with(SWITCHES_PREFIX) {
        parse_switches(line).map(LogEvent::Switches)
    } else if line.contains(ROOM_ANCHOR) {
        parse_room(line).map(LogEvent::Room)
    } else if line.contains(FPS_ANCHOR) {
        parse_frame(line).map(LogEvent::Frame)
    } else {
        None
    }
}

/// `line` without terminal control sequences (`ESC [ parameters letter`, such
/// as the colour codes that a layer writes to a terminal). A sequence that is
/// cut off by the end of the line is dropped with what it had.
fn strip_colour_codes(line: &str) -> Cow<'_, str> {
    if !line.contains('\u{1b}') {
        return Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
        } else if chars.peek() == Some(&'[') {
            chars.next();
            // Parameters and intermediates, then one final byte `@` to `~`.
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        }
        // An escape that does not start a sequence is dropped alone.
    }
    Cow::Owned(out)
}

const SWITCHES_PREFIX: &str = "# console=";
const ROOM_ANCHOR: &str = "the texture queue's room:";
const FPS_ANCHOR: &str = " fps, ";

/// Walks a line from anchor to anchor. Each [`Cursor::take_until`] returns the
/// text before the next occurrence of an anchor and moves past the anchor.
struct Cursor<'a> {
    rest: &'a str,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self { rest: text }
    }

    fn take_until(&mut self, anchor: &str) -> Option<&'a str> {
        let at = self.rest.find(anchor)?;
        let head = &self.rest[..at];
        self.rest = &self.rest[at + anchor.len()..];
        Some(head)
    }
}

/// The last whitespace-separated token of `text`, if any.
fn last_token(text: &str) -> Option<&str> {
    text.split_whitespace().next_back()
}

/// A finite, non-negative decimal number; `NaN`, infinities and signs are
/// rejected so that garbled input can never put a non-number in a record.
fn number(text: &str) -> Option<f64> {
    let text = text.trim();
    if !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn count(text: &str) -> Option<u32> {
    let text = text.trim();
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The timestamp at the start of a log line: the first token, which must look
/// like `2026-11-29T03:42:07.120473Z`.
fn utc_of(head: &str) -> Option<String> {
    let token = head.split_whitespace().next()?;
    let plausible = token.starts_with(|c: char| c.is_ascii_digit())
        && token.contains('T')
        && token.ends_with('Z');
    plausible.then(|| token.to_owned())
}

fn parse_frame(line: &str) -> Option<FrameLine> {
    let mut at = Cursor::new(line);
    let head = at.take_until(FPS_ANCHOR)?;
    let utc = utc_of(head)?;
    let fps = number(last_token(head)?)?;
    let frame_ms = number(at.take_until(" ms/frame (")?)?;
    let preparing_ms = number(at.take_until(" preparing")?)?;
    let gpu_wait_ms = number(last_token(at.take_until(" on the GPU")?)?)?;
    let copy_back_ms = number(last_token(at.take_until(" copying back")?)?)?;
    let draws = count(last_token(at.take_until(" draws/frame")?)?)?;
    at.take_until("dropped ")?;
    let made = at.take_until(" being made)")?;
    let dropped = count(made.split_whitespace().next()?)?;
    let being_made = count(last_token(made)?.trim_start_matches('('))?;
    // The texture tail is optional: a frame line without it is still a frame.
    let textures_waiting = at
        .take_until(" waiting")
        .and_then(last_token)
        .and_then(count);
    Some(FrameLine {
        utc,
        fps,
        frame_ms,
        preparing_ms,
        gpu_wait_ms,
        copy_back_ms,
        draws,
        dropped,
        being_made,
        textures_waiting,
    })
}

fn parse_room(line: &str) -> Option<RoomLine> {
    let mut at = Cursor::new(line);
    let utc = utc_of(at.take_until(ROOM_ANCHOR)?)?;
    let in_use_mb = count(at.take_until(" in use")?.trim().strip_suffix(" MB")?)?;
    // The sum before `against a line of`: `... = 2763 MB `.
    let committed_mb = count_before_mb(at.take_until("against a line of ")?);
    let line_mb = count(at.take_until(" MB")?)?;
    at.take_until("budget of ")?;
    let budget_mb = count(at.take_until(" MB)")?)?;
    let verdict = at.rest.trim().strip_prefix(':')?.trim();
    let has_room = match verdict.strip_prefix("no room") {
        Some(after) if word_ends(after) => false,
        _ => match verdict.strip_prefix("room") {
            Some(after) if word_ends(after) => true,
            _ => return None,
        },
    };
    Some(RoomLine {
        utc,
        in_use_mb,
        committed_mb,
        line_mb,
        budget_mb,
        has_room,
    })
}

/// The whole number in front of the closing ` MB` of `text` (which may have
/// blanks around it), if `text` ends that way.
fn count_before_mb(text: &str) -> Option<u32> {
    count(last_token(text.trim().strip_suffix(" MB")?)?)
}

/// True if `after` does not continue a word, so `room` does not match `roomy`.
fn word_ends(after: &str) -> bool {
    !after.starts_with(|c: char| c.is_alphanumeric())
}

fn parse_switches(line: &str) -> Option<SwitchesLine> {
    let mut at = Cursor::new(line.strip_prefix(SWITCHES_PREFIX)?);
    let console = at.take_until(" build=")?.trim();
    // The header must be followed by the `switches:` marker; a line cut off
    // before it is incomplete.
    let build = at.take_until(" switches:")?.trim();
    let one_token = |text: &str| !text.is_empty() && !text.contains(char::is_whitespace);
    if !one_token(console) || !one_token(build) {
        return None;
    }
    let switches = at
        .rest
        .split_whitespace()
        .filter_map(|pair| pair.split_once('='))
        .filter(|(name, _)| !name.is_empty())
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    Some(SwitchesLine {
        console: console.to_owned(),
        build: build.to_owned(),
        switches,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: &str = "2026-11-29T03:42:07.120473Z  INFO scarturtlett_gpu::host: 30.0 fps, 33.3 ms/frame (1.4 preparing: copies 0.1 ms 0.0 MB, textures 1.4 ms 14.4 MB; 0.0 on the GPU; 0.0 copying back 0.0 MB), 4 draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose: ray-tracing passes without the structure builder); heap buffers 0.0 passes 0.0 ms; texture slots written so far: 1408 placed, 8679 of objects; textures picked by index: 662 uploaded so far (227 MB), 572 waiting, 21 passed over unmapped";
    const ROOM: &str = "2026-11-29T03:42:02.053127Z  INFO scarturtlett_gpu::host: the texture queue's room: 688 MB in use - 33 MB free in texture blocks + 767 MB kept for card copies of title buffers + 1341 MB kept for render targets = 2763 MB against a line of 4709 MB (90.0 % of a budget of 5233 MB): room";
    const SWITCHES: &str = "# console=series-s build=release switches: VICTORY_AMBIENT=1.35 VICTORY_DLSS=1 VICTORY_DLSS_MODE=performance";

    /// `text` cut right after the first occurrence of `marker`.
    fn cut_after<'a>(text: &'a str, marker: &str) -> &'a str {
        let at = text.find(marker).expect("marker is in the text") + marker.len();
        &text[..at]
    }

    fn frame(line: &str) -> FrameLine {
        match parse_line(line) {
            Some(LogEvent::Frame(frame)) => frame,
            other => panic!("expected a frame line, got {other:?}"),
        }
    }

    fn room(line: &str) -> RoomLine {
        match parse_line(line) {
            Some(LogEvent::Room(room)) => room,
            other => panic!("expected a room line, got {other:?}"),
        }
    }

    #[test]
    fn frame_line_fields() {
        let f = frame(FRAME);
        assert_eq!(f.utc, "2026-11-29T03:42:07.120473Z");
        assert_eq!(f.fps, 30.0);
        assert_eq!(f.frame_ms, 33.3);
        assert_eq!(f.preparing_ms, 1.4);
        assert_eq!(f.gpu_wait_ms, 0.0);
        assert_eq!(f.copy_back_ms, 0.0);
        assert_eq!(f.draws, 4);
        assert_eq!(f.dropped, 0);
        assert_eq!(f.being_made, 0);
        assert_eq!(f.textures_waiting, Some(572));
    }

    #[test]
    fn frame_line_without_texture_tail_has_no_waiting() {
        let cut = cut_after(FRAME, "draws/frame");
        let line = format!("{cut}, dropped 0 without a host pipeline (0 being made)");
        let f = frame(&line);
        assert_eq!(f.draws, 4);
        assert_eq!(f.being_made, 0);
        assert_eq!(f.textures_waiting, None);
    }

    #[test]
    fn room_line_fields() {
        let r = room(ROOM);
        assert_eq!(r.utc, "2026-11-29T03:42:02.053127Z");
        assert_eq!(r.in_use_mb, 688);
        assert_eq!(r.committed_mb, Some(2763));
        assert_eq!(r.line_mb, 4709);
        assert_eq!(r.budget_mb, 5233);
        assert!(r.has_room);
    }

    #[test]
    fn room_line_no_room() {
        let base = ROOM
            .strip_suffix(": room")
            .expect("the line ends in `: room`");
        let r = room(&format!("{base}: no room"));
        assert!(!r.has_room);
        assert_eq!(r.in_use_mb, 688);
    }

    #[test]
    fn switches_line_fields() {
        let Some(LogEvent::Switches(s)) = parse_line(SWITCHES) else {
            panic!("expected a switches line");
        };
        assert_eq!(s.console, "series-s");
        assert_eq!(s.build, "release");
        assert_eq!(s.switches.len(), 3);
        assert_eq!(s.switches[0], ("VICTORY_AMBIENT".into(), "1.35".into()));
        assert_eq!(
            s.switches[2],
            ("VICTORY_DLSS_MODE".into(), "performance".into())
        );
    }

    #[test]
    fn unrelated_line_is_none() {
        let line = "2026-11-29T03:42:07.120473Z  INFO scarturtlett_hle: something else";
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn truncated_frame_line_is_none() {
        let line = cut_after(FRAME, "33.3 ms/fr");
        assert_eq!(parse_line(line), None);
    }

    #[test]
    fn garbage_is_none() {
        assert_eq!(parse_line(""), None);
        assert_eq!(parse_line("\u{0}\u{1}"), None);
        assert_eq!(parse_line(&"a".repeat(10_000)), None);
    }

    // Beyond the brief: cut-off lines and odd bytes are the Review Focus here.

    /// Every proper prefix of `text`, cut on character boundaries.
    fn prefixes(text: &str) -> impl Iterator<Item = &str> {
        text.char_indices().map(|(at, _)| &text[..at])
    }

    #[test]
    fn frame_line_cut_before_the_being_made_field_is_none() {
        let end = FRAME.find(" being made)").expect("anchor is present");
        for prefix in prefixes(FRAME).filter(|p| p.len() <= end) {
            assert_eq!(parse_line(prefix), None, "prefix: {prefix:?}");
        }
    }

    #[test]
    fn room_line_cut_anywhere_is_none() {
        for prefix in prefixes(ROOM) {
            assert_eq!(parse_line(prefix), None, "prefix: {prefix:?}");
        }
    }

    #[test]
    fn switches_line_cut_before_the_anchor_is_none() {
        let end = SWITCHES.find(" switches:").expect("anchor is present");
        for prefix in prefixes(SWITCHES).filter(|p| p.len() <= end) {
            assert_eq!(parse_line(prefix), None, "prefix: {prefix:?}");
        }
    }

    #[test]
    fn every_prefix_of_every_line_parses_without_panicking() {
        for text in [FRAME, ROOM, SWITCHES] {
            for prefix in prefixes(text) {
                let _ = parse_line(prefix);
            }
        }
    }

    #[test]
    fn multibyte_text_around_the_anchors_is_none_not_a_panic() {
        let line = FRAME.replace(" fps, ", " fpsé, ").replace("33.3", "3é3");
        assert_eq!(parse_line(&line), None);
        assert_eq!(parse_line("é é é fps, é ms/frame (é preparing"), None);
        assert_eq!(parse_line("é the texture queue's room: é in use é"), None);
    }

    #[test]
    fn non_finite_or_negative_numbers_are_none() {
        for bad in ["NaN", "inf", "-1.0"] {
            let line = FRAME.replace("33.3 ms/frame", &format!("{bad} ms/frame"));
            assert_eq!(parse_line(&line), None, "value: {bad}");
        }
    }

    #[test]
    fn a_trailing_line_break_is_ignored() {
        assert_eq!(frame(&format!("{FRAME}\r\n")).textures_waiting, Some(572));
        assert!(room(&format!("{ROOM}\r\n")).has_room);
    }

    #[test]
    fn switches_line_without_switches_has_an_empty_list() {
        let Some(LogEvent::Switches(s)) = parse_line("# console=series-s build=debug switches:")
        else {
            panic!("expected a switches line");
        };
        assert_eq!(s.build, "debug");
        assert!(s.switches.is_empty());
    }

    #[test]
    fn the_sum_that_the_layer_tests_is_read_apart_from_the_first_figure() {
        // `688 in use - 33 + 767 + 1341 = 2763` against a line of 4709.
        let r = room(ROOM);
        assert_eq!(
            (r.in_use_mb, r.committed_mb, r.line_mb),
            (688, Some(2763), 4709)
        );
        // A line that does not carry the sum where it is expected still parses.
        let without = ROOM.replace("= 2763 MB against", "against");
        let r = room(&without);
        assert_eq!(r.committed_mb, None);
        assert_eq!(r.line_mb, 4709);
    }

    #[test]
    fn a_room_record_saved_before_the_sum_was_read_still_loads() {
        let json = r#"{"utc":"u","in_use_mb":1,"line_mb":2,"budget_mb":3,"has_room":true}"#;
        let r: RoomLine = serde_json::from_str(json).expect("old record");
        assert_eq!(r.committed_mb, None);
    }

    #[test]
    fn lines_with_terminal_colour_codes_parse_like_plain_ones() {
        let coloured_frame = format!("\u{1b}[2m{FRAME}\u{1b}[0m").replace(
            "  INFO scarturtlett_gpu",
            "  \u{1b}[32m INFO\u{1b}[0m \u{1b}[1;34mscarturtlett_gpu\u{1b}[0m",
        );
        assert_eq!(parse_line(&coloured_frame), parse_line(FRAME));
        let coloured_room = format!("\u{1b}[33m{ROOM}\u{1b}[0m");
        assert_eq!(parse_line(&coloured_room), parse_line(ROOM));
        let coloured_switches = format!("\u{1b}[1m{SWITCHES}\u{1b}[0m");
        assert_eq!(parse_line(&coloured_switches), parse_line(SWITCHES));
        assert!(parse_line(&coloured_frame).is_some());
    }

    #[test]
    fn a_colour_code_cut_off_by_the_end_of_the_line_does_not_panic() {
        for tail in ["\u{1b}", "\u{1b}[", "\u{1b}[3", "\u{1b}[38;5;"] {
            assert!(parse_line(&format!("{FRAME}{tail}")).is_some(), "{tail:?}");
            assert_eq!(parse_line(&format!("not a log line{tail}")), None);
        }
        // Escapes that do not start a sequence are dropped, and the text stays.
        assert_eq!(strip_colour_codes("a\u{1b}b"), "ab");
        assert_eq!(strip_colour_codes("\u{1b}[1mx\u{1b}[0m"), "x");
        assert_eq!(strip_colour_codes("plain"), "plain");
    }

    #[test]
    fn events_round_trip_through_json_with_a_type_tag() {
        let event = parse_line(FRAME).expect("frame line");
        let json = serde_json::to_string(&event).expect("serialize");
        assert!(json.contains("\"type\":\"frame\""), "json: {json}");
        let back: LogEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, event);
    }
}
