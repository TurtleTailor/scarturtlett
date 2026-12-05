//! `VICTORY_SKIP_PIPELINES_FILE=<path>`: a file of shader hashes whose
//! pipelines are left out in every build, as `VICTORY_LEAVE_OUT` does for a
//! few. Off unless the variable is set: nothing is read, and a pipeline's
//! creation looks nothing up ([`names`] returns at once with no list).
//!
//! The file takes 16-digit hex hashes (the ones the log prints as `hash=`),
//! one to a line or several apart by commas or blanks; `#` starts a comment
//! to the end of the line. `scripts/rt-off-hashes.txt` is such a file: the
//! 1,034 programs of the title's ray-tracing resolve and traced shadows
//! (1,000 `CS_RaytracingResolve` and 34 traced-shadow programs, by the
//! launchers that carry the list).
//!
//! The lookup is made once, when the title creates the pipeline
//! ([`super::make::Pending::new`]), not at every draw: a pipeline that names a
//! listed hash is left out like the others `make::left_out` knows, never
//! queued or translated, and each draw or dispatch asked of it (indirect ones
//! too, all go through `make::ready`) is counted ([`line`]).
//! shortcut: what a left-out pass would have written stays as it was in the
//! title's memory and images; the lists of the forks that carry the list
//! (Dathinel/victory-4gb, washingtonrbo/ochin-nvidia) leave the same.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::pipeline::Shader;

/// Why a pipeline only the file leaves out is left out (diagnostics name it).
pub(crate) const REASON: &str = "named in VICTORY_SKIP_PIPELINES_FILE, left out";

/// The hashes of a file, and what its path and text left out.
pub(crate) struct List {
    hashes: HashSet<String>,
    path: String,
    /// Words of the text that are not 16-digit hex hashes.
    ignored: usize,
}

/// The 16-digit hex hashes of `text` (lower case) and how many other words
/// it has. Comments (`#` to the end of the line), commas and blanks only
/// separate.
pub(crate) fn parse(text: &str) -> (HashSet<String>, usize) {
    let mut hashes = HashSet::new();
    let mut ignored = 0;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default();
        for word in line.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
            if word.len() == 16 && word.bytes().all(|b| b.is_ascii_hexdigit()) {
                hashes.insert(word.to_ascii_lowercase());
            } else {
                ignored += 1;
            }
        }
    }
    (hashes, ignored)
}

/// The list in the file `path`, or `None` (said in the log) if it cannot be
/// read or has no hash.
fn load(path: &str) -> Option<List> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(error = %e, path, "VICTORY_SKIP_PIPELINES_FILE cannot be read: no pipeline is left out by it");
            return None;
        }
    };
    let (hashes, ignored) = parse(&text);
    if hashes.is_empty() {
        tracing::warn!(path, ignored, "VICTORY_SKIP_PIPELINES_FILE has no 16-digit hash: no pipeline is left out by it");
        return None;
    }
    tracing::info!(
        path,
        hashes = hashes.len(),
        ignored,
        "VICTORY_SKIP_PIPELINES_FILE: pipelines that name one of these shader hashes are left out"
    );
    Some(List { hashes, path: path.to_owned(), ignored })
}

fn list() -> Option<&'static List> {
    static LIST: OnceLock<Option<List>> = OnceLock::new();
    LIST.get_or_init(|| {
        let path = std::env::var("VICTORY_SKIP_PIPELINES_FILE").ok()?;
        let path = path.trim();
        (!path.is_empty()).then(|| load(path)).flatten()
    })
    .as_ref()
}

/// Whether one of `shaders` is in the file's list. False at once when
/// `VICTORY_SKIP_PIPELINES_FILE` is not set (or its file has no hash).
pub(crate) fn names(shaders: &[Arc<Shader>]) -> bool {
    list().is_some_and(|l| shaders.iter().any(|s| l.hashes.contains(s.hash.as_str())))
}

/// Pipelines created that name a hash of the list, those of them another
/// rule had left out already, and the draws or dispatches asked of the
/// ones only the file left out since the last [`line`].
static CREATED: AtomicU64 = AtomicU64::new(0);
static ALREADY: AtomicU64 = AtomicU64::new(0);
static ASKED: AtomicU64 = AtomicU64::new(0);

/// A pipeline that names a hash of the list was created; `already`: another
/// rule (`CS_RaytracingResolve` by name, `VICTORY_LEAVE_OUT`, ...) left it out
/// before the file did.
pub(crate) fn note_created(already: bool) {
    CREATED.fetch_add(1, Ordering::Relaxed);
    if already {
        ALREADY.fetch_add(1, Ordering::Relaxed);
    }
}

/// A draw or dispatch of a pipeline only the file left out was asked for.
pub(crate) fn note_asked() {
    ASKED.fetch_add(1, Ordering::Relaxed);
}

/// Asks counted since the last [`line`] (tests).
#[cfg(test)]
pub(super) fn asked() -> u64 {
    ASKED.load(Ordering::Relaxed)
}

/// The log's line about the list for the last `frames` frames; `None` when
/// `VICTORY_SKIP_PIPELINES_FILE` is not in use.
pub(crate) fn line(frames: f64) -> Option<String> {
    let l = list()?;
    let asked = ASKED.swap(0, Ordering::Relaxed);
    Some(said(
        l.hashes.len(),
        l.ignored,
        &l.path,
        [CREATED.load(Ordering::Relaxed), ALREADY.load(Ordering::Relaxed)],
        asked as f64 / frames.max(1.0),
    ))
}

fn said(hashes: usize, ignored: usize, path: &str, [created, already]: [u64; 2], a_frame: f64) -> String {
    format!(
        "VICTORY_SKIP_PIPELINES_FILE ({hashes} hashes from {path}, {ignored} other words ignored): the title created {created} \
         pipelines that name one, {already} of them left out already by another rule and {} by the file alone; draws and \
         dispatches (indirect too) asked of those {a_frame:.1} a frame in the last second",
        created.saturating_sub(already)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_16_hex_digits_in_any_case_apart_by_lines_commas_or_blanks() {
        let (hashes, ignored) = parse("0123456789ABCDEF\n0011223344556677,8899aabbccddeeff  00000000000000ff\r\n");
        assert_eq!(ignored, 0);
        let mut got: Vec<&str> = hashes.iter().map(String::as_str).collect();
        got.sort_unstable();
        assert_eq!(got, ["00000000000000ff", "0011223344556677", "0123456789abcdef", "8899aabbccddeeff"]);
    }

    #[test]
    fn comments_run_to_the_end_of_the_line_and_other_words_are_counted() {
        let text = "# a header with 0123456789abcdef in it\n\
                    0123456789abcdef # a hash, then a note ffffffffffffffff\n\
                    \n\
                    0123456789abcde\n\
                    xyz, 0123456789abcdefg\n\
                    # 0011223344556677\n";
        let (hashes, ignored) = parse(text);
        assert_eq!(hashes.len(), 1, "{hashes:?}");
        assert!(hashes.contains("0123456789abcdef"));
        // 15 digits, "xyz" and 17 characters.
        assert_eq!(ignored, 3);
    }

    #[test]
    fn the_same_hash_twice_is_one() {
        let (hashes, _) = parse("00112233445566aa 00112233445566AA, 00112233445566aa");
        assert_eq!(hashes.len(), 1);
    }

    #[test]
    fn nothing_is_in_a_text_without_hashes() {
        assert_eq!(parse("").0.len(), 0);
        assert_eq!(parse("# only a comment\n\n").0.len(), 0);
    }

    #[test]
    fn a_file_is_read_and_a_missing_or_empty_one_leaves_nothing_out() {
        let dir = std::env::temp_dir().join(format!("scarturtlett-skip-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        let full = dir.join("full.txt");
        std::fs::write(&full, "# list\n0123456789abcdef\n0011223344556677\n").expect("a file");
        let list = load(full.to_str().expect("a path")).expect("a list");
        assert_eq!(list.hashes.len(), 2);
        assert_eq!(list.ignored, 0);
        let empty = dir.join("empty.txt");
        std::fs::write(&empty, "# nothing\n").expect("a file");
        assert!(load(empty.to_str().expect("a path")).is_none());
        assert!(load(dir.join("missing.txt").to_str().expect("a path")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list the launcher passes (`-SkipRtList On`): 1,034 hashes, nothing else in it that is not a comment.
    #[test]
    fn the_repositorys_list_parses_to_1034_hashes_and_nothing_ignored() {
        // Read at run time: the list is the repository's launcher data and is not in the
        // import of this tree, where an `include_str!` of it stopped the tests from building.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/rt-off-hashes.txt");
        let Ok(text) = std::fs::read_to_string(path) else {
            eprintln!("skipped: {path} is not in this tree");
            return;
        };
        let (hashes, ignored) = parse(&text);
        assert_eq!(hashes.len(), 1034);
        assert_eq!(ignored, 0);
        // The five of them this PC's logs of 2026-11-28 made host pipelines for (the header names them).
        for hash in ["d2f4f8e0e2610d8c", "a1b20bc47e3c9597", "afeea48bbb9913ad", "e8c962358d862e3f", "17829ac71aab4e8d"] {
            assert!(hashes.contains(hash), "{hash}");
        }
    }

    #[test]
    fn the_line_says_what_the_file_alone_left_out() {
        let line = said(1034, 2, "C:\\x\\list.txt", [340, 335], 12.34);
        assert!(line.contains("1034 hashes from C:\\x\\list.txt, 2 other words ignored"), "{line}");
        assert!(line.contains("created 340 pipelines that name one, 335 of them left out already by another rule and 5 by the file alone"), "{line}");
        assert!(line.ends_with("12.3 a frame in the last second"), "{line}");
    }
}
