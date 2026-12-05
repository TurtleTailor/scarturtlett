//! Writes the run record, one flushed line per record.

use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use scarturtlett_metrics::{Record, RunHeader, SwitchesLine, write_record};

/// Writes a run file. The header is the first record, but it can only say which
/// switches the process was started with once the process has logged them, so
/// it is held back until the first thing that follows it is written.
#[derive(Debug)]
pub struct Recorder<W: Write> {
    out: W,
    header: Option<RunHeader>,
    switches_seen: bool,
}

impl<W: Write> Recorder<W> {
    /// A recorder that writes `header` before the first other record.
    pub fn new(out: W, header: RunHeader) -> Self {
        Self {
            out,
            header: Some(header),
            switches_seen: false,
        }
    }

    /// Notes the switches line the process logged. It goes into the header if
    /// the header has not been written yet, which writes it now: the switches
    /// line is the first line of a log, so nothing else is missing. If other
    /// records were written first, the header is already out and is not
    /// written twice: the line is written as a `Switches` record instead.
    /// Later switches lines are ignored.
    pub fn switches(&mut self, line: SwitchesLine) -> io::Result<()> {
        if self.switches_seen {
            return Ok(());
        }
        self.switches_seen = true;
        match &mut self.header {
            Some(header) => {
                header.switches = Some(line);
                self.write_header()
            }
            None => write_record(&mut self.out, &Record::Switches(line)),
        }
    }

    /// Writes `record` as one flushed line, after the header.
    pub fn write(&mut self, record: Record) -> io::Result<()> {
        self.write_header()?;
        write_record(&mut self.out, &record)
    }

    fn write_header(&mut self) -> io::Result<()> {
        match self.header.take() {
            Some(header) => write_record(&mut self.out, &Record::Header(header)),
            None => Ok(()),
        }
    }
}

/// `2026-11-29T03:42:07Z`: the wall-clock time `at` as a label. A time before
/// 1970 gives the epoch. Nothing is measured with it.
pub fn utc_label(at: SystemTime) -> String {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since_epoch| since_epoch.as_secs());
    let (year, month, day) = civil_from_days(secs / 86_400);
    let in_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60
    )
}

/// The year, month and day of a day count since 1970-01-01.
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    // Days since 0000-03-01, split into 400-year eras.
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scarturtlett_metrics::scarturtlett_log::FrameLine;
    use std::time::{Duration, UNIX_EPOCH};

    fn header() -> RunHeader {
        RunHeader {
            label: "t".into(),
            layer: "fake".into(),
            route: "none".into(),
            started_utc: "2026-11-29T03:40:00Z".into(),
            command: vec!["fake".into()],
            switches: None,
            ..RunHeader::default()
        }
    }

    fn switches() -> SwitchesLine {
        SwitchesLine {
            console: "series-s".into(),
            build: "release".into(),
            switches: vec![("VICTORY_DLSS".into(), "1".into())],
        }
    }

    fn frame(t_s: f64) -> Record {
        Record::Frame {
            t_s,
            line: FrameLine {
                utc: "2026-11-29T03:42:07.120473Z".into(),
                fps: 30.0,
                frame_ms: 33.3,
                preparing_ms: 1.4,
                gpu_wait_ms: 0.0,
                copy_back_ms: 0.0,
                draws: 4,
                dropped: 0,
                being_made: 0,
                textures_waiting: None,
            },
        }
    }

    fn records(bytes: &[u8]) -> Vec<Record> {
        std::str::from_utf8(bytes)
            .expect("utf-8")
            .lines()
            .map(|line| serde_json::from_str(line).expect("one record per line"))
            .collect()
    }

    #[test]
    fn nothing_is_written_until_there_is_something_to_follow_the_header() {
        let mut out = Vec::new();
        let recorder = Recorder::new(&mut out, header());
        drop(recorder);
        assert!(out.is_empty());
    }

    #[test]
    fn the_header_comes_first_even_if_a_frame_arrives_before_the_switches() {
        let mut out = Vec::new();
        let mut recorder = Recorder::new(&mut out, header());
        recorder.write(frame(1.0)).expect("write");
        recorder.switches(switches()).expect("switches");
        recorder.write(frame(2.0)).expect("write");
        let written = records(&out);
        // The header is not written twice: the late line is a record of its own.
        assert_eq!(written.len(), 4);
        let Record::Header(first) = &written[0] else {
            panic!("the first record is not the header: {:?}", written[0]);
        };
        assert_eq!(first.switches, None);
        assert_eq!(written[1], frame(1.0));
        assert_eq!(written[2], Record::Switches(switches()));
        assert_eq!(written[3], frame(2.0));
        assert_eq!(
            written
                .iter()
                .filter(|record| matches!(record, Record::Header(_)))
                .count(),
            1
        );
    }

    #[test]
    fn a_late_switches_line_is_not_lost_and_a_second_one_is_ignored() {
        let mut out = Vec::new();
        let mut recorder = Recorder::new(&mut out, header());
        recorder.write(frame(1.0)).expect("write");
        recorder.switches(switches()).expect("late");
        recorder.switches(switches()).expect("again");
        let written = records(&out);
        assert_eq!(
            written
                .iter()
                .filter(|record| matches!(record, Record::Switches(_)))
                .count(),
            1
        );
    }

    #[test]
    fn the_switches_line_goes_into_the_header() {
        let mut out = Vec::new();
        let mut recorder = Recorder::new(&mut out, header());
        recorder.switches(switches()).expect("switches");
        recorder.write(frame(1.0)).expect("write");
        let written = records(&out);
        assert_eq!(written.len(), 2);
        let Record::Header(first) = &written[0] else {
            panic!("the first record is not the header: {:?}", written[0]);
        };
        assert_eq!(first.switches, Some(switches()));
        assert_eq!(first.label, "t");
    }

    #[test]
    fn a_second_switches_line_is_ignored() {
        let mut out = Vec::new();
        let mut recorder = Recorder::new(&mut out, header());
        recorder.switches(switches()).expect("first");
        recorder.switches(switches()).expect("second");
        assert_eq!(records(&out).len(), 1);
    }

    /// A writer that counts the flushes.
    struct Counting {
        bytes: Vec<u8>,
        flushes: usize,
    }

    impl Write for Counting {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.bytes.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn every_record_is_flushed() {
        let mut out = Counting {
            bytes: Vec::new(),
            flushes: 0,
        };
        let mut recorder = Recorder::new(&mut out, header());
        recorder.write(frame(1.0)).expect("write");
        recorder.write(frame(2.0)).expect("write");
        // The header, and two records.
        assert_eq!(out.flushes, 3);
        assert_eq!(out.bytes.iter().filter(|&&b| b == b'\n').count(), 3);
    }

    #[test]
    fn utc_label_is_second_precision_iso_8601() {
        assert_eq!(utc_label(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let at = UNIX_EPOCH + Duration::from_secs(1_000_000_000) + Duration::from_millis(999);
        assert_eq!(utc_label(at), "2001-09-09T01:46:40Z");
    }

    #[test]
    fn utc_label_handles_a_leap_day_and_a_year_end() {
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc_label(leap), "2000-02-29T00:00:00Z");
        let end = UNIX_EPOCH + Duration::from_secs(1_798_761_599);
        assert_eq!(utc_label(end), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn utc_label_of_a_time_before_the_epoch_is_the_epoch() {
        let before = UNIX_EPOCH - Duration::from_secs(5);
        assert_eq!(utc_label(before), "1970-01-01T00:00:00Z");
    }
}
