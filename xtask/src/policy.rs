//! Repository policy check (`cargo xtask policy`).
//!
//! The repository must never contain binaries, game files, text copied from
//! the console SDK documentation, or constants derived from a specific game.
//! [`check`] walks a directory tree and reports every file that breaks one of
//! those rules.
//!
//! The patterns below are assembled from fragments at run time. Spelling them
//! out as single literals would make this very file violate the policy.
//!
//! The check fails closed: whatever it cannot read or classify (a directory
//! entry, a file, a symbolic link) is a violation, never a silent skip.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Which policy rule a file broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Contains NUL bytes, is a symbolic link, or is an image in name only.
    BinaryFile,
    /// Could not be read or classified, so it could not be checked.
    Unreadable,
    /// Has an extension that only ever holds build output or archives.
    ForbiddenExtension,
    /// Looks like text copied from the console SDK documentation or headers.
    GdkText,
    /// Names the game executable or the game folder.
    GamePath,
    /// Holds a hexadecimal literal of 16 digits or more (a possible title
    /// hash), or an array of hexadecimal bytes or words that could spell a
    /// digest (see [`title_constant_details`]).
    TitleConstant,
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Rule::BinaryFile => "binary-file",
            Rule::Unreadable => "unreadable",
            Rule::ForbiddenExtension => "forbidden-extension",
            Rule::GdkText => "gdk-text",
            Rule::GamePath => "game-path",
            Rule::TitleConstant => "title-constant",
        })
    }
}

/// One broken rule in one file. `path` is relative to the checked root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub path: PathBuf,
    pub rule: Rule,
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: [{}] {}",
            self.path.display(),
            self.rule,
            self.detail
        )
    }
}

/// Directories skipped at any depth. Both are never published: `target/` is in
/// `.gitignore`, and git never tracks its own `.git`.
const SKIPPED_DIRS: [&str; 2] = ["target", ".git"];
/// The name of git's own entry. In a linked worktree it is a file (a single
/// `gitdir:` line), not a directory. Git never tracks it either way, so it is
/// skipped by name whatever it is.
const GIT_ENTRY: &str = ".git";
/// Private folders, skipped only directly under the root. Each one must be
/// listed in `.gitignore`: a test checks it, so a skipped folder can never be
/// committed unchecked.
const SKIPPED_ROOT_DIRS: [&str; 3] = [".superpowers", ".local", ".claude"];

const FORBIDDEN_EXTENSIONS: [&str; 8] = ["exe", "dll", "bin", "rpf", "pdb", "lib", "zip", "7z"];
/// Extensions whose files may hold NUL bytes when they live under `docs/`, as
/// long as they start like the image format they claim to be.
const DOC_IMAGE_EXTENSIONS: [&str; 2] = ["png", "jpg"];
/// Files that hold long hexadecimal digests on purpose.
const DIGEST_FILES: [&str; 1] = ["Cargo.lock"];

/// How much of a file is inspected for NUL bytes.
const BINARY_SNIFF_LEN: usize = 8 * 1024;
/// The least number of hexadecimal digits that makes a token a possible hash.
const HEX_CONSTANT_DIGITS: usize = 16;
/// The number of digits of a hexadecimal byte value (`0x12`).
const BYTE_DIGITS: usize = 2;
/// The number of digits of a hexadecimal word of 16 bits (`0x1234`).
const HALF_DIGITS: usize = 4;
/// The numbers of digits of the hexadecimal words that may spell a digest: the
/// 32-bit and the 64-bit ones.
const WORD_DIGITS: [usize; 2] = [8, 16];
/// The least number of consecutive byte values that could be a digest.
const DIGEST_BYTES: usize = 8;
/// The least number of consecutive words of 16 bits that could be a digest.
const DIGEST_HALVES: usize = 8;
/// The least number of consecutive words that could be a digest.
const DIGEST_WORDS: usize = 2;
/// The length of a git object id: a commit id in a document is not a hash of
/// the title.
const GIT_ID_DIGITS: usize = 40;

/// Lowercase markers of text copied from the SDK documentation or headers.
fn gdk_markers() -> Vec<String> {
    vec![
        ["ms", ".topic:"].concat(),
        ["ms", ".author:"].concat(),
        ["permissioned", "-type:"].concat(),
        ["include\\microsoft", " gdk"].concat(),
        ["include/microsoft", " gdk"].concat(),
        ["copyright (c)", " microsoft"].concat(),
        ["microsoft corporation.", " all rights reserved"].concat(),
        ["microsoft", " confidential"].concat(),
    ]
}

/// Lowercase spellings of the game executable and of the game folder, as they
/// are written once every run of `\` and `/` has become one `/`.
fn game_path_markers() -> Vec<String> {
    vec![
        ["game_", "scarlett", "_master"].concat(),
        ["c:/dev", "/game"].concat(),
        ["/c/dev", "/game"].concat(),
    ]
}

/// A line that carries this marker is not checked for hexadecimal literals. It
/// says that the literal is not data of the title. For an array of bytes or
/// words the marker covers the whole literal, see [`title_constant_details`].
fn not_title_data_marker() -> String {
    ["policy:", " not-title-data"].concat()
}

/// The lines of `text` (counted from 1) that carry the not-title-data marker
/// with no reason after it. The marker is followed by a colon and a reason with
/// at least one letter or digit in it, so that a bare marker cannot be pasted
/// next to a literal to silence the check. A test runs it over the whole
/// repository.
#[cfg(test)]
fn bare_marker_lines(text: &str) -> Vec<usize> {
    let marker = not_title_data_marker();
    text.lines()
        .enumerate()
        .filter(|(_, line)| {
            let lower = line.to_ascii_lowercase();
            let starts: Vec<usize> = lower.match_indices(&marker).map(|(at, _)| at).collect();
            starts.iter().enumerate().any(|(index, &start)| {
                // The reason ends where the next marker on the line begins.
                let end = starts.get(index + 1).copied().unwrap_or(lower.len());
                let after = lower[start + marker.len()..end].trim_start();
                let reason = after.strip_prefix(':').unwrap_or("");
                !reason.chars().any(char::is_alphanumeric)
            })
        })
        .map(|(index, _)| index + 1)
        .collect()
}

/// Walks `root` and returns every policy violation, in a deterministic order.
///
/// Fails closed: a directory, entry or file that cannot be read is reported as
/// a [`Rule::Unreadable`] violation, and a symbolic link as a
/// [`Rule::BinaryFile`] one, instead of being skipped silently.
pub fn check(root: &Path) -> Vec<Violation> {
    let mut files = Vec::new();
    let mut violations = Vec::new();
    collect_files(root, Path::new(""), &mut files, &mut violations);
    for rel in files {
        check_file(root, &rel, &mut violations);
    }
    violations
}

fn unreadable(rel: &Path, err: &std::io::Error) -> Violation {
    Violation {
        path: rel.to_path_buf(),
        rule: Rule::Unreadable,
        detail: format!("could not be read ({err}); treated as unverifiable"),
    }
}

/// What a directory entry is, for the walk.
#[derive(Debug)]
enum EntryKind {
    Dir,
    File,
    /// A symbolic link or a junction: not followed, so not checked.
    Link,
    /// Neither (a device, a socket), or its type could not be read.
    Other(std::io::Error),
}

/// `file_type` does not follow symlinks, so links are never traversed; they
/// are reported instead.
fn entry_kind(kind: std::io::Result<fs::FileType>) -> EntryKind {
    match kind {
        Ok(kind) if kind.is_symlink() => EntryKind::Link,
        Ok(kind) if kind.is_dir() => EntryKind::Dir,
        Ok(kind) if kind.is_file() => EntryKind::File,
        Ok(_) => EntryKind::Other(std::io::Error::other("not a regular file or directory")),
        Err(err) => EntryKind::Other(err),
    }
}

/// Collects the relative paths of all regular files below `root/rel`, sorted.
fn collect_files(
    root: &Path,
    rel: &Path,
    files: &mut Vec<PathBuf>,
    violations: &mut Vec<Violation>,
) {
    let entries = match fs::read_dir(root.join(rel)) {
        Ok(entries) => entries,
        Err(err) => {
            violations.push(unreadable(rel, &err));
            return;
        }
    };
    let mut listed: Vec<(OsString, EntryKind)> = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => listed.push((entry.file_name(), entry_kind(entry.file_type()))),
            // The name is not known, so the folder is what is reported.
            Err(err) => violations.push(unreadable(rel, &err)),
        }
    }
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, kind) in listed {
        let child = rel.join(&name);
        match kind {
            EntryKind::Dir => {
                if !is_skipped_dir(&name, rel) {
                    collect_files(root, &child, files, violations);
                }
            }
            // The `.git` file of a linked worktree: never read, never listed.
            EntryKind::File if name.eq_ignore_ascii_case(GIT_ENTRY) => {}
            EntryKind::File => files.push(child),
            EntryKind::Link => violations.push(Violation {
                path: child,
                rule: Rule::BinaryFile,
                detail: "symbolic link, not checked".to_string(),
            }),
            EntryKind::Other(err) => violations.push(unreadable(&child, &err)),
        }
    }
}

/// The Slim-origin tree, exempted from this check by the maintainer (on 2026-12-01
/// as `imported/slim-shady`, and since 2026-12-02 where the code now lives):
/// the nine crates and the command line of the VIctory-Slim_Shady core, taken
/// whole as the runtime, and its `scripts/` folder (the origin keeps launcher
/// data there, among it a list of title shader hashes). It holds title
/// constants and must be cleaned before the repository is published; the debt
/// is recorded in `PROVENANCE.md`. Each entry is a folder path from the root,
/// with `/` separators, matched whole and without regard to case: a folder of
/// the same name elsewhere, or a neighbour such as `apps/scarturtlett-bench`,
/// is checked. A test checks that every entry exists.
const EXEMPT_SLIM_ORIGIN: [&str; 11] = [
    "crates/scarturtlett-core",
    "crates/scarturtlett-formats",
    "crates/scarturtlett-game",
    "crates/scarturtlett-gpu",
    "crates/scarturtlett-hle",
    "crates/scarturtlett-loader",
    "crates/scarturtlett-pe",
    "crates/scarturtlett-pipeline",
    "crates/scarturtlett-shader",
    "apps/scarturtlett",
    "scripts",
];

fn is_skipped_dir(name: &OsStr, parent: &Path) -> bool {
    let matches = |list: &[&str]| list.iter().any(|d| name.eq_ignore_ascii_case(d));
    matches(&SKIPPED_DIRS)
        || (parent.as_os_str().is_empty() && matches(&SKIPPED_ROOT_DIRS))
        || is_exempt_slim_origin(&parent.join(name))
}

/// True if `rel`, the path of a folder from the checked root, is one of the
/// exempt folders of [`EXEMPT_SLIM_ORIGIN`].
fn is_exempt_slim_origin(rel: &Path) -> bool {
    let rel = slash_path(rel);
    EXEMPT_SLIM_ORIGIN
        .iter()
        .any(|exempt| rel.eq_ignore_ascii_case(exempt))
}

/// The relative path with `/` separators, for prefix tests.
fn slash_path(rel: &Path) -> String {
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    parts.join("/")
}

fn extension_of(rel: &Path) -> Option<String> {
    rel.extension()
        .and_then(OsStr::to_str)
        .map(str::to_ascii_lowercase)
}

/// True if `head` starts the way a file of the image type `ext` does.
fn has_image_magic(ext: &str, head: &[u8]) -> bool {
    match ext {
        "png" => head.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" => head.starts_with(b"\xff\xd8\xff"),
        _ => false,
    }
}

fn check_file(root: &Path, rel: &Path, out: &mut Vec<Violation>) {
    let violation = |rule, detail: String| Violation {
        path: rel.to_path_buf(),
        rule,
        detail,
    };
    let ext = extension_of(rel);
    let ext = ext.as_deref().unwrap_or("");

    if FORBIDDEN_EXTENSIONS.contains(&ext) {
        out.push(violation(
            Rule::ForbiddenExtension,
            format!("files with extension .{ext} are not allowed"),
        ));
        return;
    }

    let (bytes, binary) = match read_sniffed(&root.join(rel)) {
        Ok(read) => read,
        Err(err) => {
            out.push(unreadable(rel, &err));
            return;
        }
    };

    if binary {
        let may_be_image =
            slash_path(rel).starts_with("docs/") && DOC_IMAGE_EXTENSIONS.contains(&ext);
        if !may_be_image {
            out.push(violation(
                Rule::BinaryFile,
                "contains NUL bytes".to_string(),
            ));
        } else if !has_image_magic(ext, &bytes) {
            out.push(violation(
                Rule::BinaryFile,
                format!("named .{ext} but does not start like a .{ext} image"),
            ));
        }
        return;
    }

    let text = String::from_utf8_lossy(&bytes);
    let name = rel.file_name().and_then(OsStr::to_str).unwrap_or("");
    check_text(rel, ext, DIGEST_FILES.contains(&name), &text, out);
}

/// Reads a file, but only past the first [`BINARY_SNIFF_LEN`] bytes when those
/// hold no NUL byte, so a huge binary is never loaded whole. Returns the bytes
/// read and whether the file looks binary.
fn read_sniffed(path: &Path) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(BINARY_SNIFF_LEN as u64)
        .read_to_end(&mut bytes)?;
    let binary = bytes.contains(&0);
    if !binary {
        file.read_to_end(&mut bytes)?;
    }
    Ok((bytes, binary))
}

/// `text` with every run of `\` and `/` turned into one `/`, so that the
/// spellings of a path (`C:\x`, `C:\\x`, `C:/x`, `/c/x`, `C:\/x`) are one.
fn normalise_separators(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_separators = false;
    for c in text.chars() {
        if c == '\\' || c == '/' {
            if !in_separators {
                out.push('/');
            }
            in_separators = true;
        } else {
            out.push(c);
            in_separators = false;
        }
    }
    out
}

fn check_text(rel: &Path, ext: &str, digest_file: bool, text: &str, out: &mut Vec<Violation>) {
    let violation = |rule, detail: String| Violation {
        path: rel.to_path_buf(),
        rule,
        detail,
    };
    let lower = text.to_ascii_lowercase();

    if let Some(marker) = gdk_markers()
        .into_iter()
        .find(|marker| lower.contains(marker.as_str()))
    {
        out.push(violation(
            Rule::GdkText,
            format!("contains SDK documentation marker `{marker}`"),
        ));
    }

    let normalised = normalise_separators(&lower);
    if let Some(marker) = game_path_markers()
        .into_iter()
        .find(|m| normalised.contains(m.as_str()))
    {
        out.push(violation(
            Rule::GamePath,
            format!("names the game executable or folder (`{marker}`)"),
        ));
    }

    if !digest_file {
        out.extend(
            title_constant_details(text, ext)
                .into_iter()
                .map(|detail| violation(Rule::TitleConstant, detail)),
        );
    }
}

/// What the title-constant rule reports for `text`, in the order of the file:
/// at most one long literal, then one entry per digest literal. `ext` is the
/// lowercase extension of the file, which says how its comments are written.
///
/// # Long literals
///
/// A word of hexadecimal digits (either case, an optional `0x` in front and an
/// integer suffix after, `_` between digits allowed) that has
/// [`HEX_CONSTANT_DIGITS`] digits or more, at least one letter and at least one
/// decimal digit, and is not part of a longer word. A line that carries the
/// not-title-data marker is skipped. In Markdown, a lowercase word of exactly
/// [`GIT_ID_DIGITS`] digits is a git commit id and is allowed. Only the first
/// such literal of a file is reported.
///
/// # Digest literals
///
/// A digest is often written as an array of bytes or of words, which no single
/// token gives away. So a *run* of values is reported when it is long enough
/// to hold one:
///
/// - A value is a hexadecimal integer literal: `0x` (either case), digits with
///   optional `_`, an optional integer suffix, and nothing else in the word. It
///   is a *byte* with 2 digits, a *half word* with 4 and a *word* with 8 or 16.
///   Two more spellings are bytes: a byte escape in a string or a character
///   (`\x` and two digits: `b"\x12\x34"`, `b'\x12'`), and a *bare* value, two
///   hexadecimal digits with no prefix (`de`, `07`, as in `"de ad be ef"` or a
///   TOML array of `"de"`). A bare value counts only inside a string, or
///   anywhere in a file that is not source code (data, configuration, text,
///   Markdown), and only when the run it ends up in holds a letter and a digit
///   among its bare values: prose (`be ad fe`) and lists of numbers (`10 20`)
///   are not digests. In source code outside strings `ab` is a name and `10` a
///   number.
/// - A run is a sequence of values of the same kind with nothing between them
///   but whitespace (line breaks included), commas, quotes, backticks and
///   comments (`//` and `/* */` in code, `#` in configuration files); a
///   backslash before a line break, which continues a string, is nothing too.
///   A name, a decimal number, a bracket, `;`, `=`, any other escape or a value
///   of another width ends it. Hexadecimal text inside a comment is not part of
///   a run.
/// - A run of [`DIGEST_BYTES`] bytes or more, of [`DIGEST_HALVES`] half words or
///   more, or of [`DIGEST_WORDS`] words or more, is a digest literal. A run of
///   words owns its 16-digit values: the long-literal check skips them, so
///   nothing is reported twice and nothing falls between the two rules.
/// - The literal *starts* on the line of its opening bracket. When the bracket
///   is itself directly inside brackets of the same kind (a table of rows) the
///   outermost of them is the start, so the table is one literal. A run that
///   is not inside any bracket starts on the line of its first value, and so
///   does one in a string inside braces (statements, a module, an object).
///
/// The not-title-data marker covers a digest literal when it is on the line
/// where the literal starts or on the line directly above it, however many rows
/// the literal has: `// policy: not-title-data: <reason>` above `const T: [u8;
/// 64] = [` covers all 64 values. A marker two lines above, or on one row only,
/// covers nothing; a marker on every line that holds a value covers it too, as
/// it always did for long literals.
///
/// A report names the line where the literal starts and the number of values,
/// never the values.
///
/// # What no rule can see
///
/// A single image offset or size (a number such as `0x123abc`) looks like any
/// other constant, and so does the name of a pass, a scene or a resource. The
/// rule cannot tell them from the generic ones, so they stay a duty of whoever
/// writes or reviews the change; the import tasks removed those they found and
/// listed them. Nor does the rule read a long decimal integer (a 64-bit hash
/// written in base 10): one would have to be marked in the places where
/// generic constants of that size are written out (a linear congruential
/// generator, a nanosecond count).
///
/// # Markers
///
/// A marker must carry its reason, `policy: not-title-data: <reason>`; the
/// tests of this module fail on one that does not, and on a repository that
/// breaks the rule it describes.
fn title_constant_details(text: &str, ext: &str) -> Vec<String> {
    let scan = Scanner::new(text, comment_style(ext), ext == "md").scan();
    let marker = not_title_data_marker();
    let marked: Vec<bool> = text
        .lines()
        .map(|line| line.to_ascii_lowercase().contains(&marker))
        .collect();
    let is_marked = |line: usize| {
        line.checked_sub(1)
            .and_then(|index| marked.get(index))
            .copied()
            .unwrap_or(false)
    };
    let owned: HashSet<usize> = scan
        .runs
        .iter()
        .flat_map(|run| run.members.iter().filter_map(|member| member.long_hex))
        .collect();

    let mut details = Vec::new();
    let first_long = scan
        .long_hex
        .iter()
        .enumerate()
        .find(|(index, hex)| !owned.contains(index) && !is_marked(hex.line));
    if let Some((_, hex)) = first_long {
        details.push(format!(
            "line {} holds a hexadecimal literal of {HEX_CONSTANT_DIGITS} digits or more \
             (`{}`); if it is not data of the title, mark the line with `{marker}`",
            hex.line, hex.token
        ));
    }

    // Rows of one table are separate runs that share a start line: one report.
    let mut literals: Vec<(usize, Width, usize)> = Vec::new();
    for run in &scan.runs {
        let covered = is_marked(run.start_line)
            || is_marked(run.start_line - 1)
            || run.members.iter().all(|member| is_marked(member.line));
        if covered {
            continue;
        }
        let count = run.members.len();
        match literals
            .iter_mut()
            .find(|(line, width, _)| *line == run.start_line && *width == run.width)
        {
            Some((_, _, total)) => *total += count,
            None => literals.push((run.start_line, run.width, count)),
        }
    }
    for (line, width, count) in literals {
        details.push(format!(
            "line {line} starts a literal of {count} consecutive hexadecimal {} (a possible \
             digest; {} or more are reported); if it is not data of the title, mark that \
             line or the one above it with `{marker}`",
            width.describe(),
            width.threshold()
        ));
    }
    details
}

/// The hexadecimal integer literals that make a run: 2 digits for a byte, 4 for
/// a word of 16 bits, 8 or 16 for a longer word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Width {
    Byte,
    Half,
    Word,
}

impl Width {
    fn of(digits: usize) -> Option<Self> {
        match digits {
            BYTE_DIGITS => Some(Self::Byte),
            HALF_DIGITS => Some(Self::Half),
            _ if WORD_DIGITS.contains(&digits) => Some(Self::Word),
            _ => None,
        }
    }

    /// The least number of values in a run of this kind that is reported.
    fn threshold(self) -> usize {
        match self {
            Self::Byte => DIGEST_BYTES,
            Self::Half => DIGEST_HALVES,
            Self::Word => DIGEST_WORDS,
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Byte => "byte values",
            Self::Half => "words of 4 digits",
            Self::Word => "words of 8 or 16 digits",
        }
    }
}

/// How a kind of file writes the comments that may sit between the rows of a
/// table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comments {
    /// `//` to the end of the line, and `/* ... */`.
    C,
    /// `#` to the end of the line.
    Hash,
    /// Prose or data: nothing is a comment (a glob such as `a/**/*.rs` must
    /// not swallow the text after it).
    None,
}

fn comment_style(ext: &str) -> Comments {
    match ext {
        "rs" | "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "inl" | "hlsl" | "hlsli"
        | "glsl" | "js" | "ts" | "cs" | "java" | "go" => Comments::C,
        "toml" | "yml" | "yaml" | "py" | "sh" | "ps1" => Comments::Hash,
        _ => Comments::None,
    }
}

/// A long literal of the old rule, kept until it is known whether a run of
/// words owns it.
struct LongHex {
    line: usize,
    token: String,
}

/// What a bare value (two hexadecimal digits and no prefix) is made of.
#[derive(Debug, Clone, Copy)]
struct Bare {
    letter: bool,
    digit: bool,
}

/// One value of a run.
struct Member {
    line: usize,
    /// The index of the [`LongHex`] this value is, if it is one.
    long_hex: Option<usize>,
    /// `Some` for a bare value (`de`, `07`), which says nothing about being a
    /// number itself; `None` for one that does (`0x12`, `\x12`).
    bare: Option<Bare>,
}

/// Consecutive values of one kind that are long enough to be reported.
struct Run {
    width: Width,
    /// The line where the literal that holds the run starts.
    start_line: usize,
    members: Vec<Member>,
}

#[derive(Default)]
struct Scan {
    long_hex: Vec<LongHex>,
    runs: Vec<Run>,
}

/// An opening bracket that has not been closed yet.
struct Bracket {
    closer: u8,
    line: usize,
}

/// A single pass over a file that finds long literals and runs of values. It
/// never fails: whatever it cannot make sense of (an unterminated comment or
/// string, brackets that do not match) is read as plain text.
struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    comments: Comments,
    markdown: bool,
    /// True while the text of a string literal is read.
    in_string: bool,
    pos: usize,
    line: usize,
    brackets: Vec<Bracket>,
    run: Option<Run>,
    found: Scan,
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str, comments: Comments, markdown: bool) -> Self {
        Self {
            text,
            bytes: text.as_bytes(),
            comments,
            markdown,
            in_string: false,
            pos: 0,
            line: 1,
            brackets: Vec::new(),
            run: None,
            found: Scan::default(),
        }
    }

    fn scan(mut self) -> Scan {
        self.range(self.bytes.len(), true);
        self.end_run();
        self.found
    }

    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.pos + ahead).copied()
    }

    /// Reads up to `end`. Inside a string (`code` is false) brackets and
    /// comment marks mean nothing, but its values still count.
    fn range(&mut self, end: usize, code: bool) {
        let comments = if code { self.comments } else { Comments::None };
        while self.pos < end {
            match self.bytes[self.pos] {
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                // Between the values of a run.
                b' ' | b'\t' | b'\r' | b',' | b'`' => self.pos += 1,
                b'"' | b'\'' if !code => self.pos += 1,
                b'"' => self.string(),
                b'\'' => self.quote(),
                b'/' if comments == Comments::C && self.peek(1) == Some(b'/') => {
                    self.line_comment();
                }
                b'/' if comments == Comments::C && self.peek(1) == Some(b'*') => {
                    self.block_comment();
                }
                b'#' if comments == Comments::Hash => self.line_comment(),
                b @ (b'[' | b'(' | b'{') if code => {
                    self.end_run();
                    self.open(b);
                    self.pos += 1;
                }
                b @ (b']' | b')' | b'}') if code => {
                    self.end_run();
                    self.close(b);
                    self.pos += 1;
                }
                b if is_word_byte(b) => self.word(true),
                b'\\' => self.escape(),
                // Anything else is not part of an array of values.
                _ => {
                    self.end_run();
                    self.pos += 1;
                }
            }
        }
    }

    /// A string that closes on its own line, or on a later one when each line
    /// before it ends in a backslash, is read inside; a lone quote is just a
    /// filler.
    fn string(&mut self) {
        let mut at = self.pos + 1;
        let close = loop {
            match self.bytes.get(at) {
                Some(b'"') => break Some(at),
                // A backslash and a line break (CR LF or LF) go together.
                Some(b'\\') if self.bytes.get(at + 1..at + 3) == Some(&b"\r\n"[..]) => at += 3,
                Some(b'\\') => at += 2,
                Some(b'\n') | None => break None,
                Some(_) => at += 1,
            }
        };
        self.pos += 1;
        if let Some(close) = close {
            let outer = std::mem::replace(&mut self.in_string, true);
            self.range(close, false);
            self.in_string = outer;
            self.pos = close + 1;
        }
    }

    /// A character literal such as `'['` is one element that ends a run and
    /// must not count as a bracket, except `'\x12'`, which spells a byte like
    /// any other escape. Any other `'` (a lifetime, an apostrophe, a quote
    /// around a value) is a filler.
    fn quote(&mut self) {
        match self.char_literal_len() {
            Some(len) => {
                if len == 6 && self.byte_escape_at(self.pos + 1) {
                    self.add(Width::Byte, None, None);
                } else {
                    self.end_run();
                }
                self.pos += len;
            }
            None => self.pos += 1,
        }
    }

    /// True if a byte escape (`\x`, then two hexadecimal digits) starts at `at`.
    fn byte_escape_at(&self, at: usize) -> bool {
        matches!(
            self.bytes.get(at..at + 4),
            Some([b'\\', b'x', high, low]) if high.is_ascii_hexdigit() && low.is_ascii_hexdigit()
        )
    }

    /// A backslash, in a string or in the text of a byte string that its
    /// quotes did not hold (one that does not close on its own line). A byte
    /// escape is a value; a backslash before a line break goes on over it, as
    /// in a string that is continued, and ends nothing; any other escape ends a
    /// run, and `\\` is read as one escape, so that the `x12` after it is
    /// plain text.
    fn escape(&mut self) {
        if self.byte_escape_at(self.pos) {
            self.add(Width::Byte, None, None);
            self.pos += 4;
            return;
        }
        match (self.peek(1), self.peek(2)) {
            (Some(b'\n'), _) | (Some(b'\r'), Some(b'\n')) => self.pos += 1,
            (Some(b'\\'), _) => {
                self.end_run();
                self.pos += 2;
            }
            _ => {
                self.end_run();
                self.pos += 1;
            }
        }
    }

    fn char_literal_len(&self) -> Option<usize> {
        let rest = self.text.get(self.pos + 1..)?;
        let mut chars = rest.chars();
        match chars.next()? {
            // `'\n'`, `'\x5b'`, `'\u{1f600}'`: the closing quote is close by.
            '\\' => rest
                .bytes()
                .enumerate()
                .take(12)
                .skip(2)
                .find(|&(_, b)| b == b'\'' || b == b'\n')
                .filter(|&(_, b)| b == b'\'')
                .map(|(index, _)| index + 2),
            c if c != '\'' && c != '\n' && chars.next() == Some('\'') => Some(c.len_utf8() + 2),
            _ => None,
        }
    }

    fn line_comment(&mut self) {
        let end = self.bytes[self.pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(self.bytes.len(), |at| self.pos + at);
        self.comment(end);
    }

    fn block_comment(&mut self) {
        let end = self.text[self.pos + 2..]
            .find("*/")
            .map_or(self.bytes.len(), |at| self.pos + 2 + at + 2);
        self.comment(end);
    }

    /// Reads a comment up to `end`. A comment sits between values without
    /// ending the run, and its words are never values; but a long literal in
    /// a comment is still a long literal.
    fn comment(&mut self, end: usize) {
        while self.pos < end {
            match self.bytes[self.pos] {
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b if is_word_byte(b) => self.word(false),
                _ => self.pos += 1,
            }
        }
    }

    fn open(&mut self, opener: u8) {
        let closer = match opener {
            b'[' => b']',
            b'(' => b')',
            _ => b'}',
        };
        self.brackets.push(Bracket {
            closer,
            line: self.line,
        });
    }

    /// Closes the innermost bracket of this kind; a stray closer is ignored.
    fn close(&mut self, closer: u8) {
        if let Some(index) = self.brackets.iter().rposition(|b| b.closer == closer) {
            self.brackets.truncate(index);
        }
    }

    /// The line where the literal around the current position starts.
    fn literal_start(&self) -> usize {
        let Some(mut index) = self.brackets.len().checked_sub(1) else {
            return self.line;
        };
        // A string inside braces is not a table of values: the braces around
        // statements, a module or an object must not move its start away.
        if self.in_string && self.brackets[index].closer == b'}' {
            return self.line;
        }
        while index > 0 && self.brackets[index - 1].closer == self.brackets[index].closer {
            index -= 1;
        }
        self.brackets[index].line
    }

    /// Reads one word. In code it is a value, or it ends the run.
    fn word(&mut self, in_code: bool) {
        let text = self.text;
        let start = self.pos;
        while self.peek(0).is_some_and(is_word_byte) {
            self.pos += 1;
        }
        let word = &text[start..self.pos];
        let long_hex = is_hex_constant(word, self.markdown).then(|| {
            self.found.long_hex.push(LongHex {
                line: self.line,
                token: word.to_string(),
            });
            self.found.long_hex.len() - 1
        });
        if !in_code {
            return;
        }
        if let Some(width) = hex_literal_digits(word).and_then(Width::of) {
            self.add(width, long_hex, None);
        } else if let Some(bare) = self.bare_byte(word) {
            self.add(Width::Byte, long_hex, Some(bare));
        } else if word == "b" && !self.in_string && self.peek(0) == Some(b'\'') {
            // The `b` of a byte character such as `b'\x12'`.
        } else {
            self.end_run();
        }
    }

    /// A word of exactly two hexadecimal digits and no prefix, where it may be
    /// a byte: inside a string, and anywhere in a data or text file. In source
    /// code outside strings it is a name or a decimal number (`ab`, `10`).
    fn bare_byte(&self, word: &str) -> Option<Bare> {
        let digits = word.as_bytes();
        let may_be_a_byte = self.in_string || self.comments != Comments::C;
        (may_be_a_byte && digits.len() == BYTE_DIGITS && digits.iter().all(u8::is_ascii_hexdigit))
            .then(|| Bare {
                letter: digits.iter().any(u8::is_ascii_alphabetic),
                digit: digits.iter().any(u8::is_ascii_digit),
            })
    }

    fn add(&mut self, width: Width, long_hex: Option<usize>, bare: Option<Bare>) {
        let member = Member {
            line: self.line,
            long_hex,
            bare,
        };
        if let Some(run) = self.run.as_mut()
            && run.width == width
        {
            run.members.push(member);
            return;
        }
        self.end_run();
        self.run = Some(Run {
            width,
            start_line: self.literal_start(),
            members: vec![member],
        });
    }

    /// Closes the run. Bare values are counted only when the run holds a letter
    /// and a digit among them (`de`, `07`): a line of prose (`be ad fe`) or a
    /// list of decimal numbers (`10 20 30`) is not a digest.
    fn end_run(&mut self) {
        let Some(mut run) = self.run.take() else {
            return;
        };
        let bare: Vec<Bare> = run.members.iter().filter_map(|m| m.bare).collect();
        let (letter, digit) = (bare.iter().any(|b| b.letter), bare.iter().any(|b| b.digit));
        if !bare.is_empty() && !(letter && digit) {
            run.members.retain(|member| member.bare.is_none());
        }
        if run.members.len() >= run.width.threshold() {
            self.found.runs.push(run);
        }
    }
}

/// `word` without its `0x` prefix, if it has one.
fn strip_hex_prefix(word: &str) -> Option<&str> {
    word.strip_prefix("0x").or_else(|| word.strip_prefix("0X"))
}

/// The digits (and `_`) at the start of `body`, if all that follows them is an
/// integer suffix (`u8`, `i64`, `usize`, or the `u` and `l` of C).
fn split_hex_body(body: &str) -> Option<&str> {
    let end = body
        .find(|c: char| !(c.is_ascii_hexdigit() || c == '_'))
        .unwrap_or(body.len());
    let (digits, suffix) = body.split_at(end);
    let c_suffix = suffix.len() <= 3 && suffix.bytes().all(|b| b"uUlL".contains(&b));
    let rust_suffix = matches!(
        suffix.strip_prefix(['u', 'i']),
        Some("8" | "16" | "32" | "64" | "128" | "size")
    );
    (suffix.is_empty() || c_suffix || rust_suffix).then_some(digits)
}

/// The number of digits of `word` if it is a hexadecimal integer literal.
fn hex_literal_digits(word: &str) -> Option<usize> {
    let digits = split_hex_body(strip_hex_prefix(word)?)?;
    let count = digits.bytes().filter(|&b| b != b'_').count();
    (count > 0).then_some(count)
}

fn is_hex_constant(token: &str, markdown: bool) -> bool {
    let (body, prefixed) = match strip_hex_prefix(token) {
        Some(body) => match split_hex_body(body) {
            Some(digits) => (digits, true),
            None => return false,
        },
        None => (token, false),
    };
    if !body.bytes().all(|b| b.is_ascii_hexdigit() || b == b'_') {
        return false;
    }
    let digits: Vec<u8> = body.bytes().filter(|&b| b != b'_').collect();
    if digits.len() < HEX_CONSTANT_DIGITS
        || !digits.iter().any(u8::is_ascii_digit)
        || !digits
            .iter()
            .any(|b| matches!(b, b'a'..=b'f' | b'A'..=b'F'))
    {
        return false;
    }
    let git_id = markdown
        && !prefixed
        && body.len() == GIT_ID_DIGITS
        && body.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    !git_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    // The forbidden strings are assembled at run time on purpose: if this file
    // spelled them out, the policy check would flag its own test code.
    fn gdk_front_matter_key() -> String {
        ["ms", ".topic:"].concat()
    }

    fn gdk_header_path_backslash() -> String {
        ["include\\Microsoft", " GDK"].concat()
    }

    fn gdk_header_path_slash() -> String {
        ["include/Microsoft", " GDK"].concat()
    }

    fn game_executable_name() -> String {
        format!("game_{}_master", "scarlett")
    }

    /// The folder in the spellings a file can use: single backslashes, escaped
    /// backslashes (as in JSON or a Rust string), forward slashes, the form of
    /// a POSIX shell on Windows, and a mix.
    fn game_folder_spellings() -> Vec<String> {
        let tail = ["dev", "game"];
        vec![
            format!("C:\\{}\\{}", tail[0], tail[1]),
            format!("C:\\\\{}\\\\{}", tail[0], tail[1]),
            format!("C:/{}/{}", tail[0], tail[1]),
            format!("/c/{}/{}", tail[0], tail[1]),
            format!("c:\\/{}\\/{}", tail[0], tail[1]),
        ]
    }

    // Synthetic 16-digit hex value; deliberately not taken from any real title.
    fn sixteen_hex() -> String {
        ["01234567", "89abcdef"].concat()
    }

    fn write(root: &Path, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn rules(violations: &[Violation]) -> Vec<Rule> {
        violations.iter().map(|v| v.rule).collect()
    }

    fn rules_of(rel: &str, body: impl AsRef<[u8]>) -> Vec<Rule> {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), rel, body);
        rules(&check(dir.path()))
    }

    #[test]
    fn clean_tree_has_no_violations() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "src/lib.rs",
            "pub fn add(a: u32, b: u32) -> u32 { a + b }\n",
        );
        write(dir.path(), "README.md", "# Title\n\nPlain prose.\n");
        write(dir.path(), "docs/notes.md", "More plain prose.\n");
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn dll_is_forbidden_extension() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "x/streamline.dll", "not really a library");
        let violations = check(dir.path());
        assert_eq!(rules(&violations), vec![Rule::ForbiddenExtension]);
        assert_eq!(violations[0].path, Path::new("x").join("streamline.dll"));
    }

    #[test]
    fn nul_bytes_make_a_binary_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.dat", b"\0\x01");
        assert_eq!(rules(&check(dir.path())), vec![Rule::BinaryFile]);
    }

    #[test]
    fn gdk_front_matter_is_gdk_text() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!("---\n{} reference\n---\n", gdk_front_matter_key());
        write(dir.path(), "notes.md", body);
        assert_eq!(rules(&check(dir.path())), vec![Rule::GdkText]);
    }

    #[test]
    fn gdk_header_path_is_gdk_text() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "a.md",
            format!("see C:\\x\\{}\\d3d12.h\n", gdk_header_path_backslash()),
        );
        write(
            dir.path(),
            "b.md",
            format!("see /x/{}/d3d12.h\n", gdk_header_path_slash()),
        );
        assert_eq!(
            rules(&check(dir.path())),
            vec![Rule::GdkText, Rule::GdkText]
        );
    }

    #[test]
    fn a_pasted_sdk_header_banner_is_gdk_text() {
        for banner in [
            [
                "// Copyright (c)",
                " Microsoft Corporation.  All rights reserved.",
            ]
            .concat(),
            ["Microsoft Corporation.", " All Rights Reserved"].concat(),
            ["// Microsoft", " Confidential"].concat(),
        ] {
            assert_eq!(
                rules_of("notes/pasted.txt", format!("{banner}\nstruct X;\n")),
                vec![Rule::GdkText],
                "{banner}"
            );
        }
    }

    #[test]
    fn game_executable_name_is_game_path() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!("const EXE: &str = \"{}.exe\";\n", game_executable_name());
        write(dir.path(), "src/lib.rs", body);
        assert_eq!(rules(&check(dir.path())), vec![Rule::GamePath]);
    }

    #[test]
    fn sixteen_hex_literal_in_rust_is_title_constant() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!("const HASH: &str = \"{}\";\n", sixteen_hex());
        write(dir.path(), "src/lib.rs", body);
        assert_eq!(rules(&check(dir.path())), vec![Rule::TitleConstant]);
    }

    #[test]
    fn target_and_git_dirs_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "target/x.dll", "build output");
        write(dir.path(), ".git/x", b"\0\x01");
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn game_folder_is_game_path_in_every_spelling() {
        for spelling in game_folder_spellings() {
            // Rust source, JSON and prose: the spelling is what matters.
            for rel in ["src/a.rs", "data/run.json", "docs/a.md"] {
                assert_eq!(
                    rules_of(rel, format!("run it from {spelling}\n")),
                    vec![Rule::GamePath],
                    "{rel}: {spelling}"
                );
            }
        }
    }

    #[test]
    fn game_folder_is_found_in_a_json_string_with_escaped_separators() {
        let [escaped, mixed] = [
            ["C:\\\\dev", "\\\\game\\\\run"].concat(),
            ["C:\\/dev", "\\/game"].concat(),
        ];
        let body = format!("{{\"command\":[\"{escaped}\"],\"path\":\"{mixed}\"}}");
        assert_eq!(
            rules_of("docs/perf/log/header.json", body),
            vec![Rule::GamePath]
        );
    }

    #[test]
    fn a_folder_with_a_similar_name_elsewhere_is_not_the_game_folder() {
        assert_eq!(
            rules_of("a.md", "C:\\dev\\scarturtlett and C:\\dev\\tools\n"),
            vec![]
        );
    }

    #[test]
    fn the_planning_documents_follow_the_same_rules() {
        let dir = tempfile::tempdir().unwrap();
        let prose = format!(
            "The executable is {}.exe in {}\n",
            game_executable_name(),
            game_folder_spellings()[0]
        );
        write(dir.path(), "docs/superpowers/plans/plan.md", &prose);
        write(
            dir.path(),
            "docs/superpowers/plans/notes.txt",
            format!("hash \"{}\"\n", sixteen_hex()),
        );
        write(
            dir.path(),
            "docs/superpowers/specs/pasted.md",
            format!("The rule matches `{}` anywhere.\n", gdk_front_matter_key()),
        );
        assert_eq!(
            rules(&check(dir.path())),
            vec![Rule::TitleConstant, Rule::GamePath, Rule::GdkText]
        );
        // Anywhere else too.
        write(dir.path(), "docs/other.md", &prose);
        assert!(rules(&check(dir.path())).contains(&Rule::GamePath));
    }

    // The tests below cover rule details the brief states but does not name.

    #[test]
    fn game_folder_path_is_game_path() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "a.md",
            format!("run it from {}\n", game_folder_spellings()[0]),
        );
        assert_eq!(rules(&check(dir.path())), vec![Rule::GamePath]);
    }

    #[test]
    fn extension_check_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "Tool.EXE", "x");
        assert_eq!(rules(&check(dir.path())), vec![Rule::ForbiddenExtension]);
    }

    #[test]
    fn images_under_docs_may_contain_nul_bytes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "docs/shot.png", b"\x89PNG\r\n\x1a\n\0\0");
        write(dir.path(), "docs/photo.jpg", b"\xff\xd8\xff\xe0\0\0");
        assert_eq!(check(dir.path()), vec![]);

        write(dir.path(), "assets/shot.png", b"\x89PNG\r\n\x1a\n\0\0");
        assert_eq!(rules(&check(dir.path())), vec![Rule::BinaryFile]);
    }

    #[test]
    fn a_binary_that_is_named_like_an_image_is_not_one() {
        let dir = tempfile::tempdir().unwrap();
        // An executable header, and a JPEG body in a .png.
        write(dir.path(), "docs/shot.png", b"MZ\x90\0\x03\0\0\0");
        write(dir.path(), "docs/photo.jpg", b"\x89PNG\r\n\x1a\n\0\0");
        write(dir.path(), "docs/empty-ish.png", b"\0\0\0\0");
        let violations = check(dir.path());
        assert_eq!(
            rules(&violations),
            vec![Rule::BinaryFile, Rule::BinaryFile, Rule::BinaryFile]
        );
        assert!(violations[0].detail.contains("does not start like"));
    }

    #[test]
    fn hex_literals_of_sixteen_digits_or_more_count_in_every_spelling() {
        let hex = sixteen_hex();
        let spellings = [
            format!("\"{hex}\""),
            format!("'{hex}'"),
            format!("0x{hex}"),
            format!("0X{}", hex.to_uppercase()),
            hex.to_uppercase(),
            hex.clone(),
            format!(
                "0x{}_{}_{}_{}",
                &hex[..4],
                &hex[4..8],
                &hex[8..12],
                &hex[12..]
            ),
            format!("\"{hex}{hex}\""),
            format!("{hex}{hex}{hex}{}", &hex[..8]),
        ];
        for spelling in spellings {
            for rel in [
                "src/lib.rs",
                "data/profile.json",
                "docs/notes.md",
                "a.csv",
                "b.yaml",
            ] {
                assert_eq!(
                    rules_of(rel, format!("value: {spelling}\n")),
                    vec![Rule::TitleConstant],
                    "{rel}: {spelling}"
                );
            }
        }
    }

    #[test]
    fn short_or_plain_tokens_are_not_title_constants() {
        let hex = sixteen_hex();
        let body = [
            format!("short {}", &hex[..15]),
            // Only digits, or only letters, are not a hash.
            "1234567890123456".to_string(),
            "abcdefabcdefabcdef".to_string(),
            // A longer word that happens to hold hex digits.
            format!("word {hex}g and g{hex} and {hex}_x"),
            // A float and a long decimal with separators.
            "0.333_333_333_333_336 and 1_000_000_000_000_000".to_string(),
        ]
        .join("\n");
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn a_line_with_the_marker_is_not_checked_for_hex_literals() {
        let marker = not_title_data_marker();
        let hex = sixteen_hex();
        let body = format!("const ID: u64 = 0x{hex}; // {marker}\nconst OTHER: u64 = 0x{hex};\n");
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/lib.rs", body);
        let violations = check(dir.path());
        assert_eq!(rules(&violations), vec![Rule::TitleConstant]);
        assert!(violations[0].detail.contains("line 2"), "{}", violations[0]);
    }

    #[test]
    fn git_commit_ids_pass_in_documents_but_not_in_code() {
        // A synthetic 40-digit value, not a real commit.
        let hex = sixteen_hex();
        let id = format!("{hex}{hex}{}", &hex[..8]);
        assert_eq!(id.len(), 40);
        for rel in ["PROVENANCE.md", "docs/superpowers/plans/plan.md"] {
            assert_eq!(
                rules_of(rel, format!("| src | origin | {id} | GPL |\n")),
                vec![],
                "{rel}"
            );
            assert_eq!(
                rules_of(rel, format!("at commit `{id}`.\n")),
                vec![],
                "{rel}"
            );
        }
        // Not 40 lowercase digits, or not a document: still flagged.
        for (rel, token) in [
            ("a.md", id.to_uppercase()),
            ("a.md", format!("0x{id}")),
            ("a.md", format!("{id}0")),
            ("a.md", id[..39].to_string()),
            ("src/lib.rs", id.to_string()),
            ("data/ids.json", id.to_string()),
        ] {
            assert_eq!(
                rules_of(rel, format!("commit {token}\n")),
                vec![Rule::TitleConstant],
                "{rel}: {token}"
            );
        }
    }

    #[test]
    fn digest_files_are_not_checked_for_hex_literals() {
        let digest = sixteen_hex().repeat(4);
        assert_eq!(
            rules_of("Cargo.lock", format!("checksum = \"{digest}\"\n")),
            vec![]
        );
        assert_eq!(
            rules_of("Cargo.toml", format!("checksum = \"{digest}\"\n")),
            vec![Rule::TitleConstant]
        );
    }

    #[test]
    fn a_text_file_with_a_made_up_extension_is_still_checked() {
        assert_eq!(
            rules_of("notes/profile.dat2", format!("id = {}\n", sixteen_hex())),
            vec![Rule::TitleConstant]
        );
    }

    #[test]
    fn local_and_scratch_dirs_at_the_root_are_skipped_but_not_elsewhere() {
        let prose = format!("path {}\n", game_folder_spellings()[0]);
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".local/paths.md", &prose);
        write(dir.path(), ".superpowers/sdd/brief.md", &prose);
        write(dir.path(), ".superpowers/sdd/blob.dat", b"\0");
        assert_eq!(check(dir.path()), vec![]);

        // The same text anywhere else is a violation.
        write(dir.path(), "docs/.local/paths.md", &prose);
        write(dir.path(), "paths.md", &prose);
        write(dir.path(), "docs/.superpowers/x.md", &prose);
        assert_eq!(
            rules(&check(dir.path())),
            vec![Rule::GamePath, Rule::GamePath, Rule::GamePath]
        );
    }

    #[test]
    fn every_skipped_directory_is_listed_in_gitignore() {
        // Git never tracks its own folder, so `.gitignore` need not list it.
        const NEVER_TRACKED_DIRS: [&str; 1] = [".git"];
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let gitignore = fs::read_to_string(root.join(".gitignore")).expect("read .gitignore");
        let entries: Vec<&str> = gitignore.lines().map(str::trim).collect();
        let lists = |dir: &str, anywhere: bool| {
            // `dir/` and `dir` match at any depth; a leading slash anchors at
            // the root, which is enough for a folder skipped at the root only.
            entries.contains(&format!("{dir}/").as_str())
                || entries.contains(&dir)
                || (!anywhere
                    && (entries.contains(&format!("/{dir}/").as_str())
                        || entries.contains(&format!("/{dir}").as_str())))
        };
        for dir in SKIPPED_DIRS {
            assert!(
                NEVER_TRACKED_DIRS.contains(&dir) || lists(dir, true),
                "{dir}/ is skipped by the policy at any depth but not listed in .gitignore"
            );
        }
        for dir in SKIPPED_ROOT_DIRS {
            assert!(
                lists(dir, false),
                "{dir}/ is skipped by the policy but not listed in .gitignore"
            );
        }
    }

    #[test]
    fn superpowers_docs_still_reject_binaries_and_forbidden_extensions() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "docs/superpowers/a.dll", "x");
        write(dir.path(), "docs/superpowers/b.dat", b"\0");
        assert_eq!(
            rules(&check(dir.path())),
            vec![Rule::ForbiddenExtension, Rule::BinaryFile]
        );
    }

    #[test]
    fn unreadable_root_is_reported_instead_of_passing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert_eq!(rules(&check(&missing)), vec![Rule::Unreadable]);
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_a_violation_not_a_skip() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "locked.md", "plain prose\n");
        // Held open with no sharing, so the check's own open fails.
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.path().join("locked.md"))
            .unwrap();
        let violations = check(dir.path());
        assert_eq!(rules(&violations), vec![Rule::Unreadable]);
        assert_eq!(violations[0].path, Path::new("locked.md"));
    }

    #[test]
    fn an_entry_that_cannot_be_classified_is_unreadable() {
        let broken = entry_kind(Err(std::io::Error::other("no type")));
        assert!(matches!(broken, EntryKind::Other(_)), "{broken:?}");
        let real = |path: &Path| entry_kind(fs::symlink_metadata(path).map(|m| m.file_type()));
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "f.txt", "x");
        assert!(matches!(real(dir.path()), EntryKind::Dir));
        assert!(matches!(real(&dir.path().join("f.txt")), EntryKind::File));
    }

    #[test]
    fn a_link_is_reported_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let outside = dir.path().join("outside");
        write(
            &outside,
            "secret.md",
            format!("x {}\n", game_folder_spellings()[0]),
        );
        fs::create_dir_all(&root).unwrap();
        // A junction needs no privilege; a symbolic link may not be allowed.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(&outside)
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
            || std::os::windows::fs::symlink_dir(&outside, root.join("link")).is_ok();
        if !made {
            eprintln!("cannot make a junction or symbolic link here; skipped");
            return;
        }
        let violations = check(&root);
        assert_eq!(rules(&violations), vec![Rule::BinaryFile]);
        assert_eq!(violations[0].path, Path::new("link"));
        assert!(violations[0].detail.contains("symbolic link"));
    }

    // Digest literals: arrays of hexadecimal bytes and words. Every value is
    // synthetic and built at run time, so this file passes its own rule.

    /// `count` two-digit hexadecimal byte tokens, in no meaningful order.
    fn byte_tokens(count: usize) -> Vec<String> {
        (0..count)
            .map(|i| format!("0x{:02x}", (i * 29 + 7) % 256))
            .collect()
    }

    /// `count` hexadecimal words of 8 digits, as in an array of `u32`.
    fn word_tokens(count: usize) -> Vec<String> {
        (0..count)
            .map(|i| format!("0x{:08x}", 0x0123_4567_u32.wrapping_mul(i as u32 + 1)))
            .collect()
    }

    /// `tokens` as source rows of `per_row` tokens, each row ending in a comma.
    fn rows(tokens: &[String], per_row: usize) -> String {
        tokens
            .chunks(per_row)
            .map(|row| format!("    {},\n", row.join(", ")))
            .collect()
    }

    fn violations_of(rel: &str, body: impl AsRef<[u8]>) -> Vec<Violation> {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), rel, body);
        check(dir.path())
    }

    /// The only violation of `rel`, which must be a title constant.
    fn only_title_constant(rel: &str, body: impl AsRef<[u8]>) -> String {
        let violations = violations_of(rel, body);
        assert_eq!(
            rules(&violations),
            vec![Rule::TitleConstant],
            "{violations:?}"
        );
        violations[0].detail.clone()
    }

    #[test]
    fn sixteen_bytes_on_one_line_are_a_title_constant() {
        let body = format!("const D: [u8; 16] = [{}];\n", byte_tokens(16).join(", "));
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.starts_with("line 1 "), "{detail}");
        assert!(detail.contains("of 16 "), "{detail}");
        assert!(
            !detail.contains("0x"),
            "the values must not be echoed: {detail}"
        );
    }

    #[test]
    fn thirty_two_bytes_over_several_lines_are_one_title_constant() {
        let body = format!(
            "// A table.\npub static D: [u8; 32] = [\n{}];\n",
            rows(&byte_tokens(32), 8)
        );
        let detail = only_title_constant("src/lib.rs", body);
        // The literal starts where its opening bracket is, not at its first row.
        assert!(detail.starts_with("line 2 "), "{detail}");
        assert!(detail.contains("of 32 "), "{detail}");
        assert!(
            !detail.contains("0x"),
            "the values must not be echoed: {detail}"
        );
    }

    #[test]
    fn every_shape_of_byte_literal_is_covered() {
        let bytes = byte_tokens(16).join(", ");
        for shape in [
            format!("const D: [u8; 16] = [{bytes}];"),
            format!("static D: &[u8] = &[{bytes}];"),
            format!("const D: &[u8; 16] = &[{bytes}];"),
            format!("let d = vec![{bytes}];"),
            format!("let d: [u8; 16] = [\n    {bytes},\n];"),
            format!("let d = Digest::new(&[{bytes}]);"),
            format!("unsigned char d[16] = {{{bytes}}};"),
            format!("call({bytes})"),
        ] {
            assert_eq!(
                rules_of("src/lib.rs", format!("{shape}\n")),
                vec![Rule::TitleConstant],
                "{shape}"
            );
        }
    }

    #[test]
    fn eight_bytes_is_the_threshold() {
        for (count, flagged) in [(7, false), (8, true), (9, true)] {
            let body = format!("const D: [u8; 9] = [{}];\n", byte_tokens(count).join(", "));
            assert_eq!(
                rules_of("src/lib.rs", body).len(),
                usize::from(flagged),
                "{count} bytes"
            );
        }
    }

    #[test]
    fn seven_bytes_twice_are_not_one_literal() {
        let seven = byte_tokens(7).join(", ");
        let body = format!("const A: [u8; 7] = [{seven}];\nconst B: [u8; 7] = [{seven}];\n");
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // Nor is one broken by a value that is not a byte.
        let body = format!("const C: [u8; 15] = [{seven}, 99, {seven}];\n");
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // Nor by a hexadecimal value of another width.
        let body = format!("const C: [u16; 15] = [{seven}, 0x1234, {seven}];\n");
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn a_marker_on_the_line_where_the_literal_starts_covers_it() {
        let marker = not_title_data_marker();
        let bytes = byte_tokens(16);
        let one_line = format!(
            "const D: [u8; 16] = [{}]; // {marker}: checksum table\n",
            bytes.join(", ")
        );
        assert_eq!(rules_of("src/lib.rs", one_line), vec![]);
        let several = format!(
            "const D: [u8; 16] = [ // {marker}: checksum table\n{}];\n",
            rows(&bytes, 8)
        );
        assert_eq!(rules_of("src/lib.rs", several), vec![]);
    }

    #[test]
    fn a_marker_on_the_line_above_covers_the_whole_multi_line_literal() {
        let marker = not_title_data_marker();
        let body = format!(
            "// {marker}: checksum table\nconst D: [u8; 64] = [\n{}];\n",
            rows(&byte_tokens(64), 8)
        );
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn a_marker_covers_a_nested_table_as_one_literal() {
        let marker = not_title_data_marker();
        let table = |marker_line: &str| {
            let inner: String = byte_tokens(24)
                .chunks(8)
                .map(|row| format!("    [{}],\n", row.join(", ")))
                .collect();
            format!("{marker_line}const T: [[u8; 8]; 3] = [\n{inner}];\n")
        };
        assert_eq!(
            rules_of("src/lib.rs", table(&format!("// {marker}: tables\n"))),
            vec![]
        );
        // Unmarked, the three rows are one literal and one violation.
        let detail = only_title_constant("src/lib.rs", table(""));
        assert!(detail.starts_with("line 1 "), "{detail}");
        assert!(detail.contains("of 24 "), "{detail}");
    }

    #[test]
    fn a_marker_two_lines_above_does_not_cover_the_literal() {
        let marker = not_title_data_marker();
        let body = format!(
            "// {marker}: checksum table\n\nconst D: [u8; 16] = [\n{}];\n",
            rows(&byte_tokens(16), 8)
        );
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.starts_with("line 3 "), "{detail}");
        // A comment line in between does not carry it down either.
        let body = format!(
            "// {marker}: checksum table\n// about the table\nconst D: [u8; 16] = [{}];\n",
            byte_tokens(16).join(", ")
        );
        only_title_constant("src/lib.rs", body);
    }

    #[test]
    fn a_marker_below_the_start_covers_only_when_every_row_has_one() {
        let marker = not_title_data_marker();
        let bytes = byte_tokens(16);
        let marked_rows = |marked: &[bool]| {
            let body: String = bytes
                .chunks(8)
                .zip(marked)
                .map(|(row, &mark)| {
                    let tail = if mark {
                        format!(" // {marker}: table")
                    } else {
                        String::new()
                    };
                    format!("    {},{tail}\n", row.join(", "))
                })
                .collect();
            format!("const D: [u8; 16] = [\n{body}];\n")
        };
        only_title_constant("src/lib.rs", marked_rows(&[false, true]));
        only_title_constant("src/lib.rs", marked_rows(&[true, false]));
        assert_eq!(rules_of("src/lib.rs", marked_rows(&[true, true])), vec![]);
    }

    #[test]
    fn two_or_more_u32_words_are_a_title_constant() {
        for (count, flagged) in [(1, false), (2, true), (4, true)] {
            let body = format!("const D: [u32; 4] = [{}];\n", word_tokens(count).join(", "));
            let violations = violations_of("src/lib.rs", body);
            assert_eq!(violations.len(), usize::from(flagged), "{count} words");
            if flagged {
                let detail = &violations[0].detail;
                assert!(detail.starts_with("line 1 "), "{detail}");
                assert!(detail.contains(&format!("of {count} ")), "{detail}");
                assert!(!detail.contains("0x"), "{detail}");
            }
        }
        let body = format!("const D: [u32; 4] = [\n{}];\n", rows(&word_tokens(4), 2));
        only_title_constant("src/lib.rs", body);
    }

    #[test]
    fn a_single_u32_word_or_a_word_among_other_values_is_not_a_digest() {
        let word = &word_tokens(1)[0];
        assert_eq!(
            rules_of("src/lib.rs", format!("const W: u32 = {word};\n")),
            vec![]
        );
        let body = format!("const T: [u32; 5] = [{word}, 1, {word}, 2, {word}];\n");
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn mixed_case_prefixes_and_digit_separators_are_all_counted() {
        // Every spelling of the prefix and the digits, from the plain tokens.
        let respelled = |plain: Vec<String>| -> Vec<String> {
            plain
                .iter()
                .enumerate()
                .map(|(i, token)| {
                    let digits = &token[2..];
                    let (head, tail) = digits.split_at(1);
                    match i % 4 {
                        0 => format!("0x{}", digits.to_uppercase()),
                        1 => format!("0X{digits}"),
                        2 => format!("0x_{head}_{}", tail.to_uppercase()),
                        _ => format!("0X{head}_{tail}"),
                    }
                })
                .collect()
        };
        let bytes = respelled(byte_tokens(8));
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u8; 8] = [{}];\n", bytes.join(", ")),
        );
        let words = respelled(word_tokens(3));
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u32; 3] = [{}];\n", words.join(", ")),
        );
        // Integer suffixes belong to the token.
        let suffixed: Vec<String> = byte_tokens(8).iter().map(|b| format!("{b}u8")).collect();
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u8; 8] = [{}];\n", suffixed.join(", ")),
        );
        let suffixed: Vec<String> = byte_tokens(8).iter().map(|b| format!("{b}_u8")).collect();
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u8; 8] = [{}];\n", suffixed.join(", ")),
        );
        let suffixed: Vec<String> = word_tokens(2).iter().map(|w| format!("{w}u32")).collect();
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u32; 2] = [{}];\n", suffixed.join(", ")),
        );
    }

    #[test]
    fn decimal_and_symbolic_arrays_are_not_digests() {
        let decimal: Vec<String> = (0..32).map(|i| (i * 7 + 100).to_string()).collect();
        let body = format!("const D: [u8; 32] = [{}];\n", decimal.join(", "));
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // Names between the values break the run: these are not an array.
        let variants: Vec<String> = byte_tokens(12)
            .iter()
            .enumerate()
            .map(|(i, b)| format!("    V{i} = {b},\n"))
            .collect();
        let body = format!("enum Op {{\n{}}}\n", variants.concat());
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // So do statement ends.
        let statements: Vec<String> = byte_tokens(12)
            .iter()
            .enumerate()
            .map(|(i, b)| format!("let v{i} = {b};\n"))
            .collect();
        assert_eq!(rules_of("src/lib.rs", statements.concat()), vec![]);
    }

    #[test]
    fn a_file_with_two_literals_reports_both() {
        let body = format!(
            "const A: [u8; 16] = [{}];\n\nconst B: [u32; 4] = [\n{}];\nconst C: [u8; 3] = [1, 2, 3];\n",
            byte_tokens(16).join(", "),
            rows(&word_tokens(4), 2)
        );
        let violations = violations_of("src/lib.rs", body);
        assert_eq!(rules(&violations), vec![Rule::TitleConstant; 2]);
        assert!(
            violations[0].detail.starts_with("line 1 "),
            "{}",
            violations[0]
        );
        assert!(
            violations[1].detail.starts_with("line 3 "),
            "{}",
            violations[1]
        );
        // A marker covers the literal it belongs to and no other.
        let marker = not_title_data_marker();
        let body = format!(
            "// {marker}: table\nconst A: [u8; 16] = [{}];\nconst B: [u8; 16] = [{}];\n",
            byte_tokens(16).join(", "),
            byte_tokens(16).join(", ")
        );
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.starts_with("line 3 "), "{detail}");
    }

    #[test]
    fn comments_between_rows_do_not_split_a_literal() {
        // Rows of four: no row alone reaches the threshold.
        let rows = |sep: &str| {
            byte_tokens(16)
                .chunks(4)
                .map(|row| format!("    {},{sep}\n", row.join(", ")))
                .collect::<Vec<_>>()
        };
        let line_comments = rows(" // row").join("    // between the rows\n");
        let body = format!("const D: [u8; 16] = [\n{line_comments}];\n");
        let detail = only_title_constant("src/lib.rs", body);
        assert!(
            detail.starts_with("line 1 ") && detail.contains("of 16 "),
            "{detail}"
        );

        let block_comments = rows(" /* row */").join("    /* a\n       longer note */\n");
        let body = format!("const D: [u8; 16] = [\n{block_comments}];\n");
        let detail = only_title_constant("src/lib.rs", body);
        assert!(
            detail.starts_with("line 1 ") && detail.contains("of 16 "),
            "{detail}"
        );
    }

    #[test]
    fn hex_values_inside_a_comment_do_not_join_a_literal() {
        // Seven bytes, a comment that lists more, then one more byte.
        let seven = byte_tokens(7).join(", ");
        let note = byte_tokens(8).join(" ");
        let body = format!("const D: [u8; 8] = [{seven}, // {note}\n    0x01];\n");
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.contains("of 8 "), "{detail}");
        let body = format!(
            "const D: [u8; 7] = [{seven}]; // {}\n",
            byte_tokens(8).join(", ")
        );
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn brackets_in_strings_and_chars_do_not_move_the_start_of_a_literal() {
        let marker = not_title_data_marker();
        let body = format!(
            "fn open(c: char) -> bool {{ c == '[' || c == '{{' }}\n\
             const A: &str = \"{{{{ [ (\";\n\
             // {marker}: table\n\
             const D: [u8; 16] = [\n{}];\n",
            rows(&byte_tokens(16), 8)
        );
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn a_literal_that_never_ends_is_still_checked_and_never_panics() {
        let bytes = byte_tokens(8).join(", ");
        for body in [
            format!("const D: [u8; 8] = [{bytes},"),
            format!("const D: [u8; 8] = [{bytes}"),
            format!("const D: [u8; 8] = [{bytes}, // trailing"),
            format!("const D: [u8; 8] = [{bytes}, /* never closed"),
            format!("const D: &str = \"[{bytes}"),
            format!("[[[[{bytes}"),
            format!("{bytes}]]]]"),
        ] {
            let violations = violations_of("src/lib.rs", &body);
            assert_eq!(rules(&violations), vec![Rule::TitleConstant], "{body}");
        }
        // Seven bytes, or only the start of a token, at the end of the file.
        let seven = byte_tokens(7).join(", ");
        for body in [
            format!("const D: [u8; 8] = [{seven},"),
            format!("const D: [u8; 8] = [{seven}, 0x"),
            format!("const D: [u8; 8] = [{seven}, 0"),
            "/*".to_string(),
            "[".to_string(),
            "'".to_string(),
            "\"".to_string(),
            "0x".to_string(),
        ] {
            assert_eq!(rules_of("src/lib.rs", &body), vec![], "{body}");
        }
    }

    #[test]
    fn digest_literals_are_checked_in_every_text_file_but_the_lock_file() {
        let body = format!("bytes: {}\n", byte_tokens(16).join(" "));
        for rel in ["src/lib.rs", "docs/notes.md", "data/table.txt", "x.toml"] {
            only_title_constant(rel, &body);
        }
        assert_eq!(rules_of("Cargo.lock", &body), vec![]);
    }

    #[test]
    fn hexadecimal_bytes_inside_a_string_are_counted_once() {
        let body = format!("const D: &str = \"{}\";\n", byte_tokens(16).join(", "));
        only_title_constant("src/lib.rs", body);
        // A long hexadecimal string is the other rule's: one violation, not two.
        let hex = sixteen_hex();
        only_title_constant("src/lib.rs", format!("const D: &str = \"{hex}{hex}\";\n"));
    }

    #[test]
    fn sixteen_digit_words_in_an_array_are_reported_once() {
        let hex = sixteen_hex();
        let one_line = format!("const K: [u64; 2] = [0x{hex}, 0x{hex}];\n");
        only_title_constant("src/lib.rs", one_line);
        let several =
            format!("const K: [u64; 3] = [\n    0x{hex},\n    0x{hex},\n    0x{hex},\n];\n");
        let detail = only_title_constant("src/lib.rs", several);
        assert!(
            detail.starts_with("line 1 ") && detail.contains("of 3 "),
            "{detail}"
        );
        // A lone one is still the old rule's, on its own line.
        let lone = format!("const K: u64 = 0x{hex};\n");
        let detail = only_title_constant("src/lib.rs", lone);
        assert!(detail.contains(&hex), "{detail}");
    }

    #[test]
    fn sixteen_digit_words_leave_no_gap() {
        // The old rule needs a letter and a digit; a run of words does not.
        let plain = ["1".repeat(16), "2".repeat(16)];
        let body = format!("const K: [u64; 2] = [0x{}, 0x{}];\n", plain[0], plain[1]);
        only_title_constant("src/lib.rs", body);
        // Mixed with 32-bit words: one run.
        let hex = sixteen_hex();
        let body = format!("const K: [u64; 2] = [{}, 0x{hex}];\n", word_tokens(1)[0]);
        only_title_constant("src/lib.rs", body);
    }

    #[test]
    fn a_marker_covers_a_table_of_sixteen_digit_words() {
        let marker = not_title_data_marker();
        let hex = sixteen_hex();
        let table =
            format!("const K: [u64; 3] = [\n    0x{hex},\n    0x{hex},\n    0x{hex},\n];\n");
        assert_eq!(
            rules_of(
                "src/lib.rs",
                format!("// {marker}: hash constants\n{table}")
            ),
            vec![]
        );
        // The marker on every row is the old way and still works.
        let rows = format!("    0x{hex}, // {marker}: hash constants\n").repeat(3);
        assert_eq!(
            rules_of("src/lib.rs", format!("const K: [u64; 3] = [\n{rows}];\n")),
            vec![]
        );
    }

    // Byte strings, bare hexadecimal bytes and 16-bit words. Every value is
    // synthetic and built at run time, so this file passes its own rule.

    /// `count` byte escapes as a string holds them: a backslash, `x`, two digits.
    fn escape_tokens(count: usize) -> Vec<String> {
        byte_tokens(count)
            .iter()
            .map(|token| format!("\\x{}", &token[2..]))
            .collect()
    }

    /// `count` bare two-digit values, in the order of [`byte_tokens`]: from the
    /// fourth on, the first eight hold both letters and digits.
    fn bare_tokens(count: usize) -> Vec<String> {
        byte_tokens(count)
            .iter()
            .map(|token| token[2..].to_string())
            .collect()
    }

    /// `count` hexadecimal words of 4 digits, as in an array of `u16`.
    fn half_tokens(count: usize) -> Vec<String> {
        (0..count)
            .map(|i| format!("0x{:04x}", (i * 0x1111 + 0x0123) & 0xffff))
            .collect()
    }

    /// Every detail must name a line and a count, and never echo a value.
    fn assert_names_no_value(detail: &str) {
        assert!(detail.starts_with("line "), "{detail}");
        for echo in ["0x", "\\x"] {
            assert!(
                !detail.contains(echo),
                "the values must not be echoed: {detail}"
            );
        }
    }

    #[test]
    fn eight_escaped_bytes_in_a_string_are_a_title_constant() {
        for (count, flagged) in [(7, false), (8, true), (9, true), (16, true)] {
            let escapes = escape_tokens(count).concat();
            for shape in [
                format!("const D: &[u8] = b\"{escapes}\";"),
                format!("const D: &str = \"{escapes}\";"),
                format!("let d = b\"{escapes}\".to_vec();"),
                format!("static D: &[u8; 16] = &*b\"{escapes}\";"),
                format!("let d = concat!(\"{escapes}\", \"\");"),
            ] {
                let violations = violations_of("src/lib.rs", format!("{shape}\n"));
                assert_eq!(violations.len(), usize::from(flagged), "{count}: {shape}");
                if flagged {
                    let detail = &violations[0].detail;
                    assert_names_no_value(detail);
                    assert!(detail.starts_with("line 1 "), "{detail}");
                    assert!(detail.contains(&format!("of {count} ")), "{detail}");
                }
            }
        }
    }

    #[test]
    fn escaped_bytes_are_counted_in_every_kind_of_file() {
        let escapes = escape_tokens(16).concat();
        for (rel, body) in [
            ("a.c", format!("unsigned char d[] = \"{escapes}\";")),
            ("a.py", format!("D = b\"{escapes}\"")),
            ("a.toml", format!("digest = \"{escapes}\"")),
            ("a.json", format!("{{\"digest\": \"{escapes}\"}}")),
            ("a.md", format!("The bytes are `{escapes}`.")),
            ("a.txt", escapes.clone()),
        ] {
            let detail = only_title_constant(rel, body);
            assert_names_no_value(&detail);
        }
    }

    #[test]
    fn a_string_continued_over_lines_is_one_literal() {
        let escapes = escape_tokens(16);
        // 6, 6 and 4 escapes: no line reaches the threshold alone.
        for line_end in ["\n", "\r\n"] {
            let body = format!(
                "const D: &[u8] = b\"{}\\{line_end}    {}\\{line_end}    {}\";{line_end}",
                escapes[..6].concat(),
                escapes[6..12].concat(),
                escapes[12..].concat()
            );
            let detail = only_title_constant("src/lib.rs", body);
            assert!(
                detail.starts_with("line 1 ") && detail.contains("of 16 "),
                "{detail}"
            );
        }
    }

    #[test]
    fn an_escaped_backslash_or_another_escape_is_not_a_byte() {
        let escapes = escape_tokens(8);
        // `\\x12` is a backslash and the word x12, eight times.
        let body = format!("const D: &str = \"{}\";\n", "\\\\x12".repeat(8));
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // Anything else between two groups breaks the run: 4 and 4 are not 8.
        for separator in ["\\n", "\\\\", "\\u{12}", "\\x1", "\\xg1", "-", "zz", "."] {
            let body = format!(
                "const D: &[u8] = b\"{}{separator}{}\";\n",
                escapes[..4].concat(),
                escapes[4..].concat()
            );
            assert_eq!(rules_of("src/lib.rs", body), vec![], "{separator}");
        }
        // Filler does not: whitespace, commas and a quote.
        for filler in [" ", ", ", "\" \"", "\\\n"] {
            let body = format!(
                "const D: &[u8] = concat!(\"{}{filler}{}\");\n",
                escapes[..4].concat(),
                escapes[4..].concat()
            );
            let detail = only_title_constant("src/lib.rs", body);
            assert!(detail.contains("of 8 "), "{filler:?}: {detail}");
        }
    }

    #[test]
    fn byte_characters_with_escapes_are_counted() {
        let chars = |count: usize| {
            escape_tokens(count)
                .iter()
                .map(|escape| format!("b'{escape}'"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        for (count, flagged) in [(7, false), (8, true)] {
            let body = format!("const D: [u8; 8] = [{}];\n", chars(count));
            assert_eq!(rules_of("src/lib.rs", body).len(), usize::from(flagged));
        }
        // Ordinary characters and other escapes still end a run.
        let plain = ["b'a'", "b'b'", "b'\\n'", "b'\\\\'"].repeat(4).join(", ");
        assert_eq!(
            rules_of("src/lib.rs", format!("const D: [u8; 16] = [{plain}];\n")),
            vec![]
        );
    }

    #[test]
    fn a_marker_covers_an_escaped_byte_string() {
        let marker = not_title_data_marker();
        let escapes = escape_tokens(16).concat();
        let one_line = format!("const D: &[u8] = b\"{escapes}\"; // {marker}: checksum table\n");
        assert_eq!(rules_of("src/lib.rs", one_line), vec![]);
        let above = format!("// {marker}: checksum table\nconst D: &[u8] = b\"{escapes}\";\n");
        assert_eq!(rules_of("src/lib.rs", above), vec![]);
        // Two lines above covers nothing.
        let far = format!("// {marker}: checksum table\n\nconst D: &[u8] = b\"{escapes}\";\n");
        only_title_constant("src/lib.rs", far);
    }

    #[test]
    fn eight_bare_hexadecimal_bytes_in_a_string_are_a_title_constant() {
        for (count, flagged) in [(7, false), (8, true), (9, true)] {
            let words = bare_tokens(count);
            let quoted: Vec<String> = words.iter().map(|word| format!("\"{word}\"")).collect();
            for (rel, body) in [
                (
                    "src/lib.rs",
                    format!("const D: &str = \"{}\";", words.join(" ")),
                ),
                (
                    "src/lib.rs",
                    format!("const D: &str = \"{}\";", words.join(", ")),
                ),
                (
                    "src/lib.rs",
                    format!("const D: [&str; 9] = [{}];", quoted.join(", ")),
                ),
                ("a.toml", format!("digest = [{}]", quoted.join(", "))),
                ("a.toml", format!("digest = \"{}\"", words.join(" "))),
                ("a.py", format!("DIGEST = [{}]", quoted.join(", "))),
                ("a.json", format!("{{\"digest\": [{}]}}", quoted.join(", "))),
            ] {
                let violations = violations_of(rel, format!("{body}\n"));
                assert_eq!(
                    violations.len(),
                    usize::from(flagged),
                    "{count}: {rel}: {body}"
                );
                if flagged {
                    let detail = &violations[0].detail;
                    assert_names_no_value(detail);
                    assert!(detail.contains(&format!("of {count} ")), "{detail}");
                }
            }
        }
    }

    #[test]
    fn bare_hexadecimal_bytes_are_counted_in_data_and_text_files_without_quotes() {
        let words = bare_tokens(16);
        for (rel, body) in [
            ("a.toml", format!("digest = [{}]", words.join(", "))),
            ("a.yaml", format!("digest: [{}]", words.join(", "))),
            ("a.py", format!("DIGEST = [{}]", words.join(", "))),
            ("a.md", format!("The digest is {}.", words.join(" "))),
            ("a.txt", words.join(" ")),
            ("a.csv", words.join(",")),
        ] {
            let detail = only_title_constant(rel, body);
            assert_names_no_value(&detail);
            assert!(detail.contains("of 16 "), "{rel}: {detail}");
        }
    }

    #[test]
    fn bare_hexadecimal_bytes_are_not_counted_in_source_code_outside_strings() {
        let words = bare_tokens(16);
        for rel in ["src/lib.rs", "a.c", "a.hlsl", "a.js"] {
            let body = format!("int d[] = {{{}}};\n", words.join(", "));
            assert_eq!(rules_of(rel, body), vec![], "{rel}");
        }
        // Nor in a comment of a data file, nor in a comment of source code.
        assert_eq!(
            rules_of("a.toml", format!("# {}\n", words.join(" "))),
            vec![]
        );
        assert_eq!(
            rules_of("src/lib.rs", format!("// {}\n", words.join(" "))),
            vec![]
        );
        assert_eq!(
            rules_of("src/lib.rs", format!("/* {} */\n", words.join(" "))),
            vec![]
        );
    }

    #[test]
    fn prose_and_decimal_numbers_are_not_bare_hexadecimal_bytes() {
        // Words made of letters a to f only: no digit anywhere.
        let letters = ["be", "ad", "fe", "ed", "ba", "fa", "ee", "ab", "ac", "ae"].join(" ");
        // Two-digit decimal numbers: no letter anywhere.
        let numbers = ["10", "20", "30", "40", "50", "60", "70", "80", "90", "11"].join(" ");
        for rel in ["a.md", "a.txt", "a.toml", "a.csv"] {
            assert_eq!(rules_of(rel, format!("{letters}\n")), vec![], "{rel}");
            assert_eq!(rules_of(rel, format!("{numbers}\n")), vec![], "{rel}");
            assert_eq!(rules_of(rel, format!("\"{letters}\"\n")), vec![], "{rel}");
            assert_eq!(rules_of(rel, format!("\"{numbers}\"\n")), vec![], "{rel}");
        }
        for text in [&letters, &numbers] {
            let body = format!("const D: &str = \"{text}\";\n");
            assert_eq!(rules_of("src/lib.rs", body), vec![]);
        }
        // Sentences are broken up by words that are not two hexadecimal digits:
        // the runs here hold 2, 4, 5, 1 and 3 values.
        let prose =
            "to be or not to be, ad hoc, fe fa ed be and ad ba ee ab 10 so a1 on 11 22 33\n";
        assert_eq!(rules_of("a.md", prose), vec![]);
    }

    #[test]
    fn a_letter_and_a_digit_may_come_from_different_values() {
        let mut words: Vec<String> = ["10", "20", "30", "40", "50", "60", "70"]
            .iter()
            .map(|word| (*word).to_string())
            .collect();
        words.push("ad".to_string());
        let detail = only_title_constant("a.txt", words.join(" "));
        assert!(detail.contains("of 8 "), "{detail}");
        // The same eight in a string of source code.
        only_title_constant(
            "src/lib.rs",
            format!("const D: &str = \"{}\";\n", words.join(" ")),
        );
        // Seven numbers and a word of three digits: seven values, and the
        // word is not one.
        words[7] = "ad1".to_string();
        assert_eq!(rules_of("a.txt", words.join(" ")), vec![]);
    }

    #[test]
    fn prefixed_bytes_need_no_letter_and_no_digit() {
        let zeros: Vec<String> = (0..8).map(|i| format!("0x{i:02}")).collect();
        let detail = only_title_constant(
            "src/lib.rs",
            format!("const D: [u8; 8] = [{}];\n", zeros.join(", ")),
        );
        assert!(detail.contains("of 8 "), "{detail}");
        let letters: Vec<String> = (0..8).map(|i| format!("0x{:02x}", 0xa0 + i)).collect();
        only_title_constant(
            "src/lib.rs",
            format!("const D: [u8; 8] = [{}];\n", letters.join(", ")),
        );
        // The same escapes.
        let escapes: Vec<String> = (0..8).map(|i| format!("\\x{i:02}")).collect();
        only_title_constant(
            "src/lib.rs",
            format!("const D: &[u8] = b\"{}\";\n", escapes.concat()),
        );
    }

    #[test]
    fn bare_values_that_do_not_make_a_digest_do_not_hide_the_prefixed_ones() {
        // Eight prefixed bytes then two numbers: the numbers have no letter, so
        // they are not counted, and the eight are.
        let body = format!("const D: &str = \"{} 10 20\";\n", byte_tokens(8).join(" "));
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.contains("of 8 "), "{detail}");
        // With a letter among them the whole run is one literal.
        let body = format!("const D: &str = \"{} 10 ad\";\n", byte_tokens(8).join(" "));
        let detail = only_title_constant("src/lib.rs", body);
        assert!(detail.contains("of 10 "), "{detail}");
    }

    #[test]
    fn one_literal_in_several_spellings_is_reported_once() {
        // Three escapes, five bare values, three prefixed bytes: one run.
        let body = format!(
            "const D: &str = \"{} {} {}\";\n",
            escape_tokens(3).concat(),
            bare_tokens(5).join(" "),
            byte_tokens(3).join(" ")
        );
        let detail = only_title_constant("src/lib.rs", body);
        assert!(
            detail.starts_with("line 1 ") && detail.contains("of 11 "),
            "{detail}"
        );
        // A literal over several lines, in a table of strings: one report.
        let quoted: Vec<String> = bare_tokens(8).iter().map(|w| format!("\"{w}\"")).collect();
        let body = format!(
            "digest = [\n    {},\n    {},\n]\n",
            quoted[..4].join(", "),
            quoted[4..].join(", ")
        );
        let detail = only_title_constant("a.toml", body);
        assert!(
            detail.starts_with("line 1 ") && detail.contains("of 8 "),
            "{detail}"
        );
    }

    #[test]
    fn a_string_inside_braces_starts_on_its_own_line() {
        let marker = not_title_data_marker();
        let words = bare_tokens(16).join(" ");
        let escapes = escape_tokens(16).concat();
        // Braces around a module and a function must not move the start up.
        for text in [words.as_str(), escapes.as_str()] {
            let body =
                format!("mod t {{\n    fn f() {{\n        let d = \"{text}\";\n    }}\n}}\n");
            let detail = only_title_constant("src/lib.rs", body);
            assert!(detail.starts_with("line 3 "), "{detail}");
            // So the marker goes on the line above it, or on its own line.
            let above = format!(
                "mod t {{\n    fn f() {{\n        // {marker}: a table\n        let d = \"{text}\";\n    }}\n}}\n"
            );
            assert_eq!(rules_of("src/lib.rs", above), vec![]);
        }
        // An object of a data file: the line of the value.
        let body = format!("{{\n  \"digest\": \"{words}\"\n}}\n");
        let detail = only_title_constant("a.json", body);
        assert!(detail.starts_with("line 2 "), "{detail}");
    }

    #[test]
    fn a_long_literal_inside_a_run_of_bare_bytes_is_reported_by_the_old_rule_only() {
        // The long word is not a byte: the two runs of four are too short, and
        // the long literal is reported once, as before.
        let words = bare_tokens(8);
        let body = format!(
            "const D: &str = \"{} {} {}\";\n",
            words[..4].join(" "),
            sixteen_hex(),
            words[4..].join(" ")
        );
        let detail = only_title_constant("src/lib.rs", body);
        assert!(
            detail.contains("hexadecimal literal of 16 digits"),
            "{detail}"
        );
    }

    #[test]
    fn a_marker_covers_bare_bytes_and_sixteen_bit_words() {
        let marker = not_title_data_marker();
        let words = bare_tokens(16);
        let body = format!(
            "digest = \"{}\" # {marker}: checksum table\n",
            words.join(" ")
        );
        assert_eq!(rules_of("a.toml", body), vec![]);
        let body = format!(
            "# {marker}: checksum table\ndigest = \"{}\"\n",
            words.join(" ")
        );
        assert_eq!(rules_of("a.toml", body), vec![]);
        // In Markdown the marker is a plain line above.
        let body = format!("{marker}: checksum table\n{}\n", words.join(" "));
        assert_eq!(rules_of("a.md", body), vec![]);
        // A marker two lines above covers nothing.
        let body = format!(
            "# {marker}: checksum table\n\ndigest = \"{}\"\n",
            words.join(" ")
        );
        only_title_constant("a.toml", body);
        // The same for words of 4 digits.
        let table = format!(
            "const T: [u16; 8] = [{}]; // {marker}: opcode table\n",
            half_tokens(8).join(", ")
        );
        assert_eq!(rules_of("src/lib.rs", table), vec![]);
    }

    #[test]
    fn eight_words_of_four_digits_are_a_title_constant() {
        for (count, flagged) in [(7, false), (8, true), (20, true)] {
            let body = format!("const D: [u16; 8] = [{}];\n", half_tokens(count).join(", "));
            let violations = violations_of("src/lib.rs", body);
            assert_eq!(violations.len(), usize::from(flagged), "{count} words");
            if flagged {
                let detail = &violations[0].detail;
                assert_names_no_value(detail);
                assert!(detail.contains(&format!("of {count} ")), "{detail}");
                assert!(detail.contains("4 digits"), "{detail}");
            }
        }
        // Another width ends the run: four of 16 bits and four of 32 bits.
        let body = format!(
            "const D: [u32; 8] = [{}, {}];\n",
            half_tokens(4).join(", "),
            word_tokens(1).join(", ")
        );
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
        // A value of 4 digits is not a byte: seven bytes and a half do not add up.
        let body = format!(
            "const D: [u8; 8] = [{}, 0x1234];\n",
            byte_tokens(7).join(", ")
        );
        assert_eq!(rules_of("src/lib.rs", body), vec![]);
    }

    #[test]
    fn a_marker_with_no_reason_is_found() {
        let marker = not_title_data_marker();
        let upper = marker.to_uppercase();
        let body = format!(
            "a // {marker}\n\
             b // {marker}:\n\
             c // {marker}:   \n\
             d // {marker}: a reason\n\
             e /* {marker}: */\n\
             f // {upper}\n\
             g // {marker} because\n\
             h // {marker}:a reason without a space\n\
             i // {marker}: x // {marker}\n"
        );
        assert_eq!(bare_marker_lines(&body), vec![1, 2, 3, 5, 6, 7, 9]);
        assert_eq!(bare_marker_lines("no marker here\n"), Vec::<usize>::new());
    }

    /// Every text file of `root`, with its path relative to `root`.
    fn text_files(root: &Path) -> Vec<(PathBuf, String)> {
        let (mut files, mut violations) = (Vec::new(), Vec::new());
        collect_files(root, Path::new(""), &mut files, &mut violations);
        assert_eq!(violations, vec![], "the tree could not be walked");
        files
            .into_iter()
            .filter_map(|rel| {
                let (bytes, binary) = read_sniffed(&root.join(&rel)).ok()?;
                (!binary).then(|| (rel, String::from_utf8_lossy(&bytes).into_owned()))
            })
            .collect()
    }

    /// Files that still hold a marker with no reason, which this change was not
    /// allowed to edit. The list must shrink to nothing: the file is fixed by
    /// adding `: <reason>` to its marker and deleting the entry.
    const BARE_MARKERS_STILL_TO_FIX: [&str; 0] = [];

    #[test]
    fn every_marker_in_the_repository_has_a_reason() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut bare = Vec::new();
        for (rel, text) in text_files(root) {
            let slash = slash_path(&rel);
            if BARE_MARKERS_STILL_TO_FIX.contains(&slash.as_str()) {
                continue;
            }
            bare.extend(
                bare_marker_lines(&text)
                    .into_iter()
                    .map(|line| format!("{slash}:{line}")),
            );
        }
        assert!(
            bare.is_empty(),
            "a marker needs `: <reason>` after it, so a bare one cannot be pasted: {bare:?}"
        );
    }

    #[test]
    fn the_listed_files_with_a_bare_marker_still_have_one() {
        // Keeps the list honest: a fixed file must leave it.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for rel in BARE_MARKERS_STILL_TO_FIX {
            let text = fs::read_to_string(root.join(rel)).expect("read the listed file");
            assert!(
                !bare_marker_lines(&text).is_empty(),
                "{rel} has no bare marker now: delete it from BARE_MARKERS_STILL_TO_FIX"
            );
        }
    }

    #[test]
    fn the_repository_passes_its_own_policy() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let violations = check(root);
        assert!(
            violations.is_empty(),
            "{} violation(s):\n{}",
            violations.len(),
            violations
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    // The `.git` of a worktree is a file, not a directory.

    #[test]
    fn the_git_file_of_a_worktree_is_not_checked() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/lib.rs", "pub fn f() {}\n");
        write(
            dir.path(),
            ".git",
            "gitdir: ../main/.git/worktrees/feature\n",
        );
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn a_git_file_is_skipped_by_name_at_any_depth() {
        // Content that would be a violation if the file were read.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".git", b"\0\x01");
        write(dir.path(), "sub/.git", format!("hash {}\n", sixteen_hex()));
        write(dir.path(), "sub/deeper/.GIT", b"\0");
        assert_eq!(check(dir.path()), vec![]);
        // Its neighbours are still checked.
        write(
            dir.path(),
            "sub/.gitignore",
            format!("hash {}\n", sixteen_hex()),
        );
        assert_eq!(rules(&check(dir.path())), vec![Rule::TitleConstant]);
    }

    #[test]
    fn git_entries_are_skipped_whether_they_are_files_or_directories() {
        // A directory of that name is skipped as before; a file needs no walk.
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a/.git/config", b"\0");
        write(dir.path(), "b/.git", b"\0");
        assert_eq!(check(dir.path()), vec![]);
    }

    // The Slim-origin tree is exempt (PROVENANCE.md), and only that tree.

    /// Content that breaks the title-constant rule.
    fn a_title_constant() -> String {
        format!("hash {}\n", sixteen_hex())
    }

    #[test]
    fn the_slim_origin_tree_is_not_checked() {
        let dir = tempfile::tempdir().unwrap();
        for exempt in EXEMPT_SLIM_ORIGIN {
            write(
                dir.path(),
                &format!("{exempt}/src/a.rs"),
                a_title_constant(),
            );
            // A forbidden extension and a NUL byte would be violations elsewhere.
            write(dir.path(), &format!("{exempt}/src/tables.bin"), b"\0\x01");
        }
        write(dir.path(), "scripts/rt-off-hashes.txt", a_title_constant());
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn the_exemption_names_each_slim_origin_folder_and_nothing_near_it() {
        let nine = [
            "core", "formats", "game", "gpu", "hle", "loader", "pe", "pipeline", "shader",
        ];
        let mut expected: Vec<String> = nine
            .iter()
            .map(|name| format!("crates/scarturtlett-{name}"))
            .collect();
        expected.push("apps/scarturtlett".to_string());
        expected.push("scripts".to_string());
        let mut listed: Vec<String> = EXEMPT_SLIM_ORIGIN.iter().map(|d| d.to_string()).collect();
        expected.sort();
        listed.sort();
        assert_eq!(listed, expected);
    }

    #[test]
    fn our_own_crates_and_the_folders_beside_the_exempt_ones_are_checked() {
        for rel in [
            "crates/scarturtlett-metrics",
            "crates/scarturtlett",
            "crates/scarturtlett-gpu-extra",
            "apps/scarturtlett-bench",
            "apps/scarturtlett-gpu",
            "crates/other",
            "tests/fixtures/hle-probe",
            "xtask",
            "docs",
        ] {
            assert_eq!(
                rules_of(&format!("{rel}/src/a.rs"), a_title_constant()),
                vec![Rule::TitleConstant],
                "{rel} must be checked"
            );
        }
    }

    #[test]
    fn the_exemption_holds_only_at_its_own_place_in_the_tree() {
        for rel in [
            "docs/scripts",
            "tests/scripts",
            "other/crates/scarturtlett-gpu",
            "other/apps/scarturtlett",
            "apps/crates/scarturtlett-core",
        ] {
            assert_eq!(
                rules_of(&format!("{rel}/a.rs"), a_title_constant()),
                vec![Rule::TitleConstant],
                "{rel} must be checked"
            );
        }
    }

    #[test]
    fn everything_below_an_exempt_folder_is_skipped_with_it() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "crates/scarturtlett-gpu/src/deeper/still/a.rs",
            a_title_constant(),
        );
        write(
            dir.path(),
            "apps/scarturtlett/tests/a.rs",
            a_title_constant(),
        );
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn the_exemption_ignores_the_case_of_a_folder_name() {
        // Windows folders do not tell `Scripts` from `scripts`.
        assert_eq!(rules_of("Scripts/a.rs", a_title_constant()), vec![]);
        assert_eq!(
            rules_of("Crates/Scarturtlett-GPU/a.rs", a_title_constant()),
            vec![]
        );
    }

    #[test]
    fn every_exempt_folder_exists_in_the_repository() {
        // An entry that names nothing is a stale exemption.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for exempt in EXEMPT_SLIM_ORIGIN {
            assert!(
                root.join(exempt).is_dir(),
                "{exempt} is exempt from the policy but is not a folder of the repository"
            );
        }
    }

    // The root marker `scarturtlett-core` looks for.

    #[test]
    fn the_root_marker_file_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".scarturtlett-root", "");
        write(
            dir.path(),
            "other/.scarturtlett-root",
            "# marks the source tree root\n",
        );
        assert_eq!(check(dir.path()), vec![]);
    }

    #[test]
    fn the_repository_has_the_root_marker_that_scarturtlett_core_looks_for() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        assert!(
            root.join(".scarturtlett-root").is_file(),
            "`.scarturtlett-root` is missing at the workspace root"
        );
    }
}
