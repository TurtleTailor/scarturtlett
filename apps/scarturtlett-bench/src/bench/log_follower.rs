//! Follows the log file of a process while the process still writes it.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What a log folder held before the command was started. A file of the same
/// pid that is still as it was then belongs to an earlier process: Windows
/// hands out pids again, so a stale log can carry the pid of the new process.
#[derive(Debug, Default, Clone)]
pub struct LogSnapshot {
    files: HashMap<OsString, (u64, Option<SystemTime>)>,
}

impl LogSnapshot {
    /// Records the files of `dir`. A folder that does not exist yet is empty.
    pub fn take(dir: &Path) -> Self {
        let files = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                Some((entry.file_name(), (meta.len(), meta.modified().ok())))
            })
            .collect();
        Self { files }
    }

    /// True if the file is exactly as it was when the snapshot was taken.
    fn is_untouched(&self, name: &OsString, len: u64, modified: Option<SystemTime>) -> bool {
        self.files.get(name) == Some(&(len, modified))
    }
}

/// Reads the new lines of the log of one process.
///
/// The log is the newest file of the folder whose name holds `-<pid>.` (as in
/// `play-<date>-<pid>.log`) and that is not a leftover from before the start.
/// The process may create it late, so every [`poll`](Self::poll) looks again
/// until it is found; after that the follower stays with that file.
///
/// A layer that does not write a `play-<date>-<pid>.log` of its own is followed
/// through a named file instead ([`for_file`](Self::for_file)): the file its
/// log is appended to, or the one its standard error is redirected to.
#[derive(Debug)]
pub struct LogFollower {
    dir: PathBuf,
    pid: u32,
    before: LogSnapshot,
    /// The one file to follow, whatever its name; `dir`, `pid` and `before`
    /// are not used then.
    named: Option<PathBuf>,
    file: Option<File>,
    path: Option<PathBuf>,
    position: u64,
    /// Bytes after the last line break: a line the process is still writing.
    partial: Vec<u8>,
}

impl LogFollower {
    /// A follower for the log of process `pid` in `dir`.
    pub fn new(dir: PathBuf, before: LogSnapshot, pid: u32) -> Self {
        Self {
            dir,
            pid,
            before,
            named: None,
            file: None,
            path: None,
            position: 0,
            partial: Vec::new(),
        }
    }

    /// A follower for the file `path`, which may not exist yet. The caller
    /// starts the file empty, so nothing in it is older than the run.
    pub fn for_file(path: PathBuf) -> Self {
        Self {
            named: Some(path),
            ..Self::new(PathBuf::new(), LogSnapshot::default(), 0)
        }
    }

    /// The log being followed, once it has been found.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the complete lines written since the last call. A last line that
    /// is not finished yet is kept for the next call. A log that cannot be
    /// found or read yet gives no lines; the next call tries again.
    pub fn poll(&mut self) -> Vec<String> {
        if self.file.is_none() {
            self.find_log();
        }
        let Some(file) = self.file.as_mut() else {
            return Vec::new();
        };
        // A log that is shorter than what was read was started over.
        if file.metadata().is_ok_and(|meta| meta.len() < self.position)
            && file.seek(SeekFrom::Start(0)).is_ok()
        {
            self.position = 0;
            self.partial.clear();
        }
        let mut chunk = Vec::new();
        // On an error, `chunk` still holds what was read before it.
        let _ = file.read_to_end(&mut chunk);
        self.position += chunk.len() as u64;
        self.partial.extend_from_slice(&chunk);
        self.take_whole_lines()
    }

    /// Opens the log, if there is one.
    fn find_log(&mut self) {
        if let Some(path) = &self.named {
            // A file that cannot be opened yet is tried again on the next call.
            if let Ok(file) = File::open(path) {
                self.file = Some(file);
                self.path = Some(path.clone());
            }
            return;
        }
        let wanted = format!("-{}.", self.pid);
        let newest = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(&wanted))
            .filter_map(|entry| {
                let meta = entry.metadata().ok().filter(|meta| meta.is_file())?;
                let modified = meta.modified().ok();
                let untouched = self
                    .before
                    .is_untouched(&entry.file_name(), meta.len(), modified);
                (!untouched).then(|| (modified, entry.path()))
            })
            .max_by_key(|(modified, _)| *modified);
        // A file that cannot be opened yet is tried again on the next call.
        if let Some((_, path)) = newest
            && let Ok(file) = File::open(&path)
        {
            self.file = Some(file);
            self.path = Some(path);
        }
    }

    /// Removes the finished lines from the buffer and returns them.
    fn take_whole_lines(&mut self) -> Vec<String> {
        let Some(last_break) = self.partial.iter().rposition(|&byte| byte == b'\n') else {
            return Vec::new();
        };
        let whole: Vec<u8> = self.partial.drain(..=last_break).collect();
        String::from_utf8_lossy(&whole)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    fn follower(dir: &TempDir, pid: u32) -> LogFollower {
        LogFollower::new(dir.path().to_path_buf(), LogSnapshot::take(dir.path()), pid)
    }

    /// A follower that treats every file in the folder as new.
    fn follower_of_new_files(dir: &TempDir, pid: u32) -> LogFollower {
        LogFollower::new(dir.path().to_path_buf(), LogSnapshot::default(), pid)
    }

    fn append(path: &Path, text: &str) {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open log");
        file.write_all(text.as_bytes()).expect("write log");
    }

    // A file time is set from the wall clock: that is what a file time is.
    #[allow(clippy::disallowed_methods)]
    fn set_age(path: &Path, seconds_ago: u64) {
        let file = OpenOptions::new().write(true).open(path).expect("open");
        file.set_modified(SystemTime::now() - Duration::from_secs(seconds_ago))
            .expect("set modified time");
    }

    #[test]
    fn reads_whole_lines_and_keeps_a_partial_one() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("play-20261129-77.log");
        let mut follow = follower(&dir, 77);
        append(&log, "first\nsecond\nthi");
        assert_eq!(follow.poll(), ["first", "second"]);
        append(&log, "rd\nfou");
        assert_eq!(follow.poll(), ["third"]);
        assert_eq!(follow.poll(), Vec::<String>::new());
        append(&log, "rth\n");
        assert_eq!(follow.poll(), ["fourth"]);
        assert_eq!(follow.path(), Some(log.as_path()));
    }

    #[test]
    fn waits_for_a_log_that_appears_late() {
        let dir = TempDir::new().expect("tempdir");
        let mut follow = follower(&dir, 77);
        assert_eq!(follow.poll(), Vec::<String>::new());
        assert_eq!(follow.path(), None);
        append(&dir.path().join("play-20261129-77.log"), "late\n");
        assert_eq!(follow.poll(), ["late"]);
    }

    #[test]
    fn a_folder_that_does_not_exist_yet_is_not_an_error() {
        let dir = TempDir::new().expect("tempdir");
        let missing = dir.path().join("logs");
        let mut follow = LogFollower::new(missing.clone(), LogSnapshot::take(&missing), 77);
        assert_eq!(follow.poll(), Vec::<String>::new());
        fs::create_dir(&missing).expect("create dir");
        append(&missing.join("play-1-77.log"), "now\n");
        assert_eq!(follow.poll(), ["now"]);
    }

    #[test]
    fn only_the_log_of_the_pid_is_followed() {
        let dir = TempDir::new().expect("tempdir");
        for name in [
            "play-1-7.log",
            "play-1-170.log",
            "play-1-77.log",
            "other.log",
        ] {
            append(&dir.path().join(name), &format!("from {name}\n"));
        }
        assert_eq!(follower_of_new_files(&dir, 7).poll(), ["from play-1-7.log"]);
        assert_eq!(
            follower_of_new_files(&dir, 77).poll(),
            ["from play-1-77.log"]
        );
        assert_eq!(follower_of_new_files(&dir, 8).poll(), Vec::<String>::new());
    }

    #[test]
    fn the_newest_log_of_the_pid_wins() {
        let dir = TempDir::new().expect("tempdir");
        let old = dir.path().join("play-20261101-77.log");
        let new = dir.path().join("play-20261129-77.log");
        append(&old, "old\n");
        append(&new, "new\n");
        set_age(&old, 3600);
        assert_eq!(follower_of_new_files(&dir, 77).poll(), ["new"]);
    }

    #[test]
    fn a_log_that_was_there_before_the_start_is_not_followed() {
        let dir = TempDir::new().expect("tempdir");
        let stale = dir.path().join("play-20261101-77.log");
        append(&stale, "stale frame\n");
        let mut follow = follower(&dir, 77);
        assert_eq!(follow.poll(), Vec::<String>::new());
        assert_eq!(follow.path(), None);
        let fresh = dir.path().join("play-20261129-77.log");
        append(&fresh, "fresh\n");
        assert_eq!(follow.poll(), ["fresh"]);
    }

    #[test]
    fn a_stale_log_that_the_new_process_rewrites_is_followed() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("play-20261129-77.log");
        append(&log, "from the earlier process\n");
        set_age(&log, 3600);
        let mut follow = follower(&dir, 77);
        fs::write(&log, "from the new process\n").expect("rewrite");
        assert_eq!(follow.poll(), ["from the new process"]);
    }

    #[test]
    fn the_follower_stays_with_the_log_it_chose() {
        let dir = TempDir::new().expect("tempdir");
        let first = dir.path().join("play-20261129-77.log");
        let mut follow = follower(&dir, 77);
        append(&first, "one\n");
        assert_eq!(follow.poll(), ["one"]);
        append(&dir.path().join("play-20261130-77.log"), "elsewhere\n");
        append(&first, "two\n");
        assert_eq!(follow.poll(), ["two"]);
    }

    #[test]
    fn line_breaks_and_odd_bytes_are_handled() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("play-20261129-77.log");
        let mut follow = follower(&dir, 77);
        fs::write(&log, b"windows\r\nbad \xff byte\n\nlast\n").expect("write");
        assert_eq!(follow.poll(), ["windows", "bad \u{fffd} byte", "last"]);
    }

    #[test]
    fn a_log_that_shrinks_is_read_from_the_top() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("play-20261129-77.log");
        let mut follow = follower(&dir, 77);
        append(&log, "a long first line\nand a second long line\n");
        assert_eq!(follow.poll().len(), 2);
        fs::write(&log, "new\n").expect("truncate");
        assert_eq!(follow.poll(), ["new"]);
    }

    #[test]
    fn a_named_file_is_followed_whatever_its_name() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("layer.log");
        let mut follow = LogFollower::for_file(log.clone());
        // Not there yet: nothing to read, and no error.
        assert_eq!(follow.poll(), Vec::<String>::new());
        assert_eq!(follow.path(), None);
        append(&log, "one\ntw");
        assert_eq!(follow.poll(), ["one"]);
        append(&log, "o\n");
        assert_eq!(follow.poll(), ["two"]);
        assert_eq!(follow.path(), Some(log.as_path()));
    }

    #[test]
    fn a_named_file_that_is_started_over_is_read_from_the_top() {
        let dir = TempDir::new().expect("tempdir");
        let log = dir.path().join("layer.log");
        let mut follow = LogFollower::for_file(log.clone());
        append(&log, "a long first line\nand a second long line\n");
        assert_eq!(follow.poll().len(), 2);
        fs::write(&log, "new\n").expect("truncate");
        assert_eq!(follow.poll(), ["new"]);
    }

    #[test]
    fn a_snapshot_of_a_missing_folder_is_empty() {
        let dir = TempDir::new().expect("tempdir");
        assert!(LogSnapshot::take(&dir.path().join("nope")).files.is_empty());
    }
}
