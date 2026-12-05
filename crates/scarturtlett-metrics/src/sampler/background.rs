//! A slow sampler on a thread of its own, so that whatever reads it never
//! waits for it.
//!
//! `nvidia-smi` is a program that is started, and under load it can take more
//! than a second; the performance counters of the GPU can be slow too. When a
//! one-second tick took such a sample itself, the tick came late, and `bench`
//! (which never samples twice back to back) skipped the seconds that had gone
//! by. Here the sample is taken by a thread that starts the next one when the
//! previous one has finished, and a tick only reads [`BackgroundSampler::latest`],
//! which takes a lock for a moment and never waits for the sampler.
//!
//! What the reader gets is the latest sample that had finished, with its
//! age ([`Reading`]). A sample older than the limit
//! ([`SamplerOptions::max_age`], [`MAX_SAMPLE_AGE`] by default) is absent, not
//! reused: a sampler that hangs, or that keeps failing, must show as missing
//! values and not as one old value held for ever. A sample that fails (`None`)
//! clears the value at once, and the thread tries again.
//!
//! Every wait here is measured with [`Instant`], a monotonic clock, through a
//! [`Clock`] that the tests replace by one they move themselves.

use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How many of the last samples the time of the slowest is taken from, to time
/// the next one: one that is slower than the one before it must not make the
/// next one finish after the read.
const TOOK_HISTORY: usize = 4;

/// How old a sample may be and still be used: 3 seconds, three ticks.
///
/// A sample takes some tens of milliseconds when the machine is idle, and the
/// thread takes one a second, so a sample is normally less than a second old
/// when a tick reads it. Under load a sample can overrun, time out or fail,
/// and the tick then sees the one before it, a second or two older: that is
/// still the state of the GPU a moment ago, and it is better recorded, with its
/// age beside it, than lost. Memory in use and utilisation change over seconds,
/// not over milliseconds, but a value several seconds old describes another
/// moment, so past three ticks the value is absent.
pub const MAX_SAMPLE_AGE: Duration = Duration::from_secs(3);

/// Takes the lock, whatever happened to a thread that held it: the data under
/// these locks is a plain value that is replaced whole, so it is always
/// consistent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the sampling thread takes the time from, and how it waits for it: the
/// system's clock, or in the tests one whose time the test moves, so that the
/// pacing is tested without sleeping and without a bound on how late a loaded
/// machine may wake the thread.
trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;

    /// Waits on `changed`, giving the lock back with it, until it is signalled
    /// or `timeout` of this clock's time has passed. It may return early (a
    /// signal, a spurious wake-up): the caller looks again.
    fn wait<'a>(
        &self,
        changed: &Condvar,
        state: MutexGuard<'a, ControlState>,
        timeout: Duration,
    ) -> MutexGuard<'a, ControlState>;
}

/// The clock of the system.
struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait<'a>(
        &self,
        changed: &Condvar,
        state: MutexGuard<'a, ControlState>,
        timeout: Duration,
    ) -> MutexGuard<'a, ControlState> {
        changed
            .wait_timeout(state, timeout)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

/// What the sampling thread and the code that owns it share to stop it and to
/// time the samples.
struct Control {
    state: Mutex<ControlState>,
    /// Signalled when the state changes: a stop, or a new expected read.
    changed: Condvar,
}

struct ControlState {
    stopped: bool,
    /// When the next read of the latest sample is expected, if known.
    next_read: Option<Instant>,
}

/// Tells a sampler that it is being stopped. A sample that can wait for a long
/// time (a program that is run, a call that can hang) looks at it, so that
/// stopping does not have to wait for the sample.
#[derive(Clone)]
pub struct Cancel(Arc<Control>);

impl Cancel {
    /// A cancel that is not set, for a call that is to be ended from another
    /// thread (a clone of it): see [`cancel`](Self::cancel).
    pub fn new() -> Self {
        Self(Arc::new(Control {
            state: Mutex::new(ControlState {
                stopped: false,
                next_read: None,
            }),
            changed: Condvar::new(),
        }))
    }

    /// Sets the cancel: everything that waits on it or on one of its clones
    /// wakes up, and it stays set.
    pub fn cancel(&self) {
        lock(&self.0.state).stopped = true;
        self.0.changed.notify_all();
    }

    /// Whether the sampler is being stopped.
    pub fn is_cancelled(&self) -> bool {
        lock(&self.0.state).stopped
    }

    /// Waits for `timeout`, or until the sampler is stopped. True if it was
    /// stopped, false if the time ran out.
    pub fn wait(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = lock(&self.0.state);
        loop {
            if state.stopped {
                return true;
            }
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                // A timeout that does not fit in a time: an hour at a time.
                None => Duration::from_secs(3600),
            };
            if deadline.is_some() && left.is_zero() {
                return false;
            }
            state = self
                .0
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

impl Default for Cancel {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Cancel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancel")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// When and how often a sampler runs, and how long it is trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplerOptions {
    /// Samples are due at least this far apart: the pace of the thread. A
    /// sample that takes longer is followed by the next at once. A start can be
    /// late by what the timer of the system and a busy machine allow, and the
    /// next sample is not moved by that, so two starts can be a little closer
    /// than a period, never the pace faster than one a period.
    pub min_period: Duration,
    /// A sample older than this is absent.
    pub max_age: Duration,
    /// A sample is started so that it finishes about this long before the
    /// next read, if the time of the read is known, so that the age of what a
    /// read gets is the time the sample took plus this, and not a random part
    /// of a period. It never makes a sample due earlier than `min_period`
    /// after the previous one, or later than a period after that.
    pub lead: Duration,
    /// How long [`BackgroundSampler::stop`] waits for the thread to end. A
    /// sample that looks at its [`Cancel`] ends at once.
    pub stop_grace: Duration,
}

impl Default for SamplerOptions {
    /// One sample a second, kept for [`MAX_SAMPLE_AGE`], finished 250 ms
    /// before the read, and a second to stop.
    fn default() -> Self {
        Self {
            min_period: Duration::from_secs(1),
            max_age: MAX_SAMPLE_AGE,
            lead: Duration::from_millis(250),
            stop_grace: Duration::from_secs(1),
        }
    }
}

/// A sample and how long before the read it was finished.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading<T> {
    /// The sample.
    pub value: T,
    /// How long before the read the sample was finished; zero if it finished
    /// after the time that was given for the read.
    pub age: Duration,
}

impl<T> Reading<T> {
    /// The age in whole milliseconds, as a run record holds it.
    pub fn age_ms(&self) -> u32 {
        u32::try_from(self.age.as_millis()).unwrap_or(u32::MAX)
    }
}

/// A sample that was finished at `at`.
struct Finished<T> {
    value: T,
    at: Instant,
}

struct Shared<T> {
    control: Arc<Control>,
    clock: Arc<dyn Clock>,
    /// The latest result: `None` before the first sample and after a sample
    /// that failed.
    latest: Mutex<Option<Finished<T>>>,
}

/// A sampler that runs on a thread of its own: see the module docs.
///
/// Dropping it stops the thread as [`stop`](Self::stop) does.
pub struct BackgroundSampler<T> {
    shared: Arc<Shared<T>>,
    max_age: Duration,
    stop_grace: Duration,
    thread: Option<JoinHandle<()>>,
    /// The result of the first `stop`.
    stopped: Option<bool>,
}

impl<T> fmt::Debug for BackgroundSampler<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackgroundSampler")
            .field("max_age", &self.max_age)
            .field("running", &self.thread.is_some())
            .finish_non_exhaustive()
    }
}

impl<T: Clone + Send + 'static> BackgroundSampler<T> {
    /// Starts a thread, named `scarturtlett-sampler-<name>`, that calls `sample` over
    /// and over: the first time at once (or timed for `first_read`, the time
    /// of the first read, if given), then each `options.min_period` after the
    /// one before was due at the earliest, and never while the previous call is
    /// running. `sample` gives `None` when it failed.
    ///
    /// If the thread cannot be created the sampler stays empty: every read is
    /// absent.
    pub fn spawn(
        name: &str,
        options: SamplerOptions,
        first_read: Option<Instant>,
        sample: impl FnMut(&Cancel) -> Option<T> + Send + 'static,
    ) -> Self {
        Self::spawn_on(name, options, first_read, Arc::new(SystemClock), sample)
    }

    /// [`spawn`](Self::spawn) on the clock the caller gives.
    fn spawn_on(
        name: &str,
        options: SamplerOptions,
        first_read: Option<Instant>,
        clock: Arc<dyn Clock>,
        mut sample: impl FnMut(&Cancel) -> Option<T> + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            control: Arc::new(Control {
                state: Mutex::new(ControlState {
                    stopped: false,
                    next_read: first_read,
                }),
                changed: Condvar::new(),
            }),
            clock,
            latest: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name(format!("scarturtlett-sampler-{name}"))
            .spawn(move || worker.run(&options, &mut sample))
            .ok();
        Self {
            shared,
            max_age: options.max_age,
            stop_grace: options.stop_grace,
            thread,
            stopped: None,
        }
    }

    /// The latest sample that had finished, as of `now`, and its age; `None`
    /// if there is none, the last one failed, or it is older than the limit.
    /// Never waits for the sampler.
    pub fn latest(&self, now: Instant) -> Option<Reading<T>> {
        let latest = lock(&self.shared.latest);
        let finished = latest.as_ref()?;
        let age = now.saturating_duration_since(finished.at);
        (age <= self.max_age).then(|| Reading {
            value: finished.value.clone(),
            age,
        })
    }
}

impl<T> BackgroundSampler<T> {
    /// Says when the next read is expected, so that the next sample finishes
    /// shortly before it ([`SamplerOptions::lead`]).
    pub fn expect_read_at(&self, at: Instant) {
        lock(&self.shared.control.state).next_read = Some(at);
        self.shared.control.changed.notify_all();
    }

    /// Tells the thread to stop and returns at once. A caller that has several
    /// samplers signals all of them before it stops any, so that the time
    /// they take to end is not added up.
    pub fn signal_stop(&self) {
        Cancel(Arc::clone(&self.shared.control)).cancel();
    }

    /// Stops the thread and waits for it for at most
    /// [`SamplerOptions::stop_grace`]. Returns true if it ended. False means
    /// that a sample ignored its [`Cancel`] and is still running; the thread
    /// is then left to end by itself when the sample returns, and publishes
    /// nothing. Once stopped, calling it again changes nothing.
    pub fn stop(&mut self) -> bool {
        self.signal_stop();
        let Some(thread) = self.thread.take() else {
            return self.stopped.unwrap_or(true);
        };
        let deadline = Instant::now() + self.stop_grace;
        let ended = loop {
            if thread.is_finished() {
                // It has ended: this does not wait. A panic of the sample is
                // not an error of the stop.
                let _ = thread.join();
                break true;
            }
            if Instant::now() >= deadline {
                // Dropping the handle lets the thread go.
                break false;
            }
            thread::sleep(Duration::from_millis(1));
        };
        self.stopped = Some(ended);
        ended
    }
}

impl<T> Drop for BackgroundSampler<T> {
    fn drop(&mut self) {
        self.stop();
    }
}

impl<T> Shared<T> {
    /// The body of the thread.
    fn run(&self, options: &SamplerOptions, sample: &mut impl FnMut(&Cancel) -> Option<T>) {
        let cancel = Cancel(Arc::clone(&self.control));
        let mut earliest: Option<Instant> = None;
        let mut tooks = [Duration::ZERO; TOOK_HISTORY];
        let mut samples = 0_usize;
        loop {
            let took = tooks.iter().copied().max().unwrap_or_default();
            let Some(scheduled) = self
                .control
                .wait_to_start(&*self.clock, earliest, took, options)
            else {
                return;
            };
            let started = self.clock.now();
            let value = sample(&cancel);
            let finished = self.clock.now();
            if cancel.is_cancelled() {
                return;
            }
            *lock(&self.latest) = value.map(|value| Finished {
                value,
                at: finished,
            });
            // The next one is due a period after this one was *due*, not after it
            // started: a wake-up that was late (a busy machine, the timer of the
            // system) must not push every sample after it later too, which would
            // drift away from the reads. One that overran starts when it ended.
            earliest = Some(
                scheduled
                    .checked_add(options.min_period)
                    .map_or(finished, |next| next.max(finished)),
            );
            tooks[samples % TOOK_HISTORY] = finished.saturating_duration_since(started);
            samples += 1;
        }
    }
}

/// When the next sample is to start, given the earliest it may (`floor`: a
/// period after the previous one was due, or when it ended if that is later, or
/// now for the first), when the next read is expected, and how long the
/// slowest of the last samples took.
///
/// With no read known, or when a sample does not fit between two reads (it
/// takes `lead` and more short of a period), it is `floor`: samples follow one
/// another as fast as they are allowed to. Otherwise the sample is timed to
/// finish `lead` before the read.
///
/// A start that is already too late for that read, by more than half a lead,
/// is moved to the read after it (a period later), so that it does not finish
/// after its read and leave that read with the sample of the period before. This
/// happens when the time of the samples changed (a slow one in the history, a
/// read told late); a wake-up that was late does not cause it, because the
/// floor does not move with it.
///
/// The start is never more than a period after `floor`, whatever the time of
/// the read it was told.
fn start_time(
    floor: Instant,
    read: Option<Instant>,
    took: Duration,
    options: &SamplerOptions,
) -> Instant {
    let period = options.min_period;
    let busy = took.saturating_add(options.lead);
    if period.is_zero() || busy >= period {
        return floor;
    }
    let Some(ideal) = read.and_then(|read| read.checked_sub(busy)) else {
        return floor;
    };
    let tolerated = ideal.checked_add(options.lead / 2).unwrap_or(ideal);
    let behind = floor.saturating_duration_since(tolerated);
    let at = if behind.is_zero() {
        ideal
    } else {
        let periods = behind.as_nanos() / period.as_nanos() + 1;
        period
            .checked_mul(u32::try_from(periods).unwrap_or(u32::MAX))
            .and_then(|shift| ideal.checked_add(shift))
            .unwrap_or(floor)
    };
    let cap = floor.checked_add(period).unwrap_or(floor);
    at.max(floor).min(cap)
}

impl Control {
    /// Waits until the next sample is to start and returns the time it was due
    /// for, or `None` if the sampler was stopped meanwhile.
    ///
    /// The sample starts at `earliest`, or at once if that has passed, or later
    /// if a read is expected, as [`start_time`] says.
    fn wait_to_start(
        &self,
        clock: &dyn Clock,
        earliest: Option<Instant>,
        took: Duration,
        options: &SamplerOptions,
    ) -> Option<Instant> {
        let floor = earliest.unwrap_or_else(|| clock.now());
        let mut state = lock(&self.state);
        loop {
            if state.stopped {
                return None;
            }
            let target = start_time(floor, state.next_read, took, options);
            let left = target.saturating_duration_since(clock.now());
            if left.is_zero() {
                return Some(target);
            }
            state = clock.wait(&self.changed, state, left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn quick() -> SamplerOptions {
        SamplerOptions {
            min_period: Duration::from_millis(50),
            max_age: Duration::from_millis(400),
            lead: Duration::from_millis(5),
            stop_grace: Duration::from_millis(300),
        }
    }

    /// Polls `read` every 2 ms until it gives something, for at most `limit`.
    fn wait_for<R>(limit: Duration, mut read: impl FnMut() -> Option<R>) -> Option<R> {
        let started = Instant::now();
        loop {
            if let Some(found) = read() {
                return Some(found);
            }
            if started.elapsed() >= limit {
                return None;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// How many clones of `token` the running samplers hold: a closure holds
    /// one for as long as its thread has not ended.
    fn held(token: &Arc<()>) -> usize {
        Arc::strong_count(token) - 1
    }

    /// A sampler that returns what the test sends it, one command per sample,
    /// and gives up when it is cancelled.
    fn scripted(
        commands: mpsc::Receiver<Option<u32>>,
        token: Arc<()>,
    ) -> impl FnMut(&Cancel) -> Option<u32> + Send + 'static {
        move |cancel| {
            let _held = &token;
            loop {
                match commands.recv_timeout(Duration::from_millis(5)) {
                    Ok(command) => return command,
                    Err(RecvTimeoutError::Timeout) if !cancel.is_cancelled() => {}
                    Err(_) => return None,
                }
            }
        }
    }

    #[test]
    fn the_default_staleness_limit_is_three_seconds() {
        assert_eq!(MAX_SAMPLE_AGE, Duration::from_secs(3));
        let options = SamplerOptions::default();
        assert_eq!(options.max_age, MAX_SAMPLE_AGE);
        assert_eq!(options.min_period, Duration::from_secs(1));
    }

    #[test]
    fn nothing_has_finished_yet_means_absent() {
        let token = Arc::new(());
        let (_commands, receiver) = mpsc::channel();
        let mut sampler =
            BackgroundSampler::spawn("t", quick(), None, scripted(receiver, token.clone()));
        thread::sleep(Duration::from_millis(60));
        assert_eq!(sampler.latest(Instant::now()), None);
        assert!(sampler.stop());
        assert_eq!(held(&token), 0);
    }

    #[test]
    fn a_finished_sample_is_read_with_the_age_it_has_at_the_time_of_the_read() {
        let clock = FakeClock::new();
        let mut sampler =
            BackgroundSampler::spawn_on("t", quick(), None, clock.clone(), |_| Some(7_u32));
        parked_after(&clock, 0);
        // The first sample was taken at once, and no time has passed since.
        let first = sampler.latest(clock.now()).expect("a sample finishes");
        assert_eq!((first.value, first.age), (7, Duration::ZERO));
        // The age is measured to the time the reader gives, not to the clock.
        let later = clock.now() + ms(300);
        let reading = sampler.latest(later).expect("still within the limit");
        assert_eq!(reading.age, ms(300));
        assert_eq!(reading.age_ms(), 300);
        assert!(sampler.stop());
    }

    #[test]
    fn a_sample_is_never_read_before_it_finished() {
        let (commands, receiver) = mpsc::channel();
        let token = Arc::new(());
        let mut sampler =
            BackgroundSampler::spawn("t", quick(), None, scripted(receiver, token.clone()));
        commands.send(Some(1)).unwrap();
        let reading =
            wait_for(Duration::from_secs(2), || sampler.latest(Instant::now())).expect("finished");
        // A reader whose clock is earlier than the finish gets age zero.
        let before = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("the clock has run for a second");
        assert_eq!(
            sampler.latest(before).map(|r| (r.value, r.age)),
            Some((reading.value, Duration::ZERO))
        );
        assert!(sampler.stop());
    }

    #[test]
    fn a_sample_older_than_the_limit_is_absent_not_reused() {
        let clock = FakeClock::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let mut sampler =
            BackgroundSampler::spawn_on("t", quick(), None, clock.clone(), move |cancel| {
                if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                    Some(1_u32)
                } else {
                    // A sampler that has hung: it never finishes another one.
                    cancel.wait(Duration::from_secs(60));
                    None
                }
            });
        parked_after(&clock, 0);
        let now = clock.now();
        // The limit is 400 ms.
        let within = sampler.latest(now + ms(350));
        assert_eq!(within.map(|r| r.value), Some(1));
        let beyond = sampler.latest(now + ms(450));
        assert_eq!(beyond, None, "a sample past the limit must not be reused");
        assert!(sampler.stop());
    }

    #[test]
    fn a_failed_sample_is_absent_and_the_thread_keeps_trying() {
        let clock = FakeClock::new();
        let token = Arc::new(());
        let (commands, receiver) = mpsc::channel();
        let mut sampler = BackgroundSampler::spawn_on(
            "t",
            quick(),
            None,
            clock.clone(),
            scripted(receiver, token.clone()),
        );
        commands.send(Some(1)).unwrap();
        parked_after(&clock, 0);
        let first = sampler.latest(clock.now()).expect("the first sample");
        assert_eq!(first.value, 1);
        // The next one fails: the old value is gone at once, not kept for the
        // rest of the limit.
        commands.send(None).unwrap();
        advance(&clock, &sampler, ms(50));
        assert_eq!(
            sampler.latest(clock.now()),
            None,
            "a failed sample must clear the value"
        );
        // And the one after that works again, and is as fresh as the clock.
        commands.send(Some(3)).unwrap();
        advance(&clock, &sampler, ms(50));
        let again = sampler.latest(clock.now()).expect("it recovers");
        assert_eq!((again.value, again.age), (3, Duration::ZERO));
        assert!(sampler.stop());
    }

    // The pacing of the thread, on a clock that the test moves. Time passes only when
    // the test says so (or the sample, which takes time by passing it), and the
    // thread waits for it without a timer, so what a test asserts about when the
    // samples start is exact, whatever the machine is doing meanwhile.

    /// A clock whose time moves only when [`FakeClock::pass`] says so.
    struct FakeClock {
        now: Mutex<Instant>,
        /// How many times the thread has gone to wait for the time to move.
        parks: AtomicUsize,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: Mutex::new(Instant::now()),
                parks: AtomicUsize::new(0),
            })
        }

        fn pass(&self, by: Duration) {
            *lock(&self.now) += by;
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            *lock(&self.now)
        }

        fn wait<'a>(
            &self,
            changed: &Condvar,
            state: MutexGuard<'a, ControlState>,
            _timeout: Duration,
        ) -> MutexGuard<'a, ControlState> {
            self.parks.fetch_add(1, Ordering::SeqCst);
            changed.wait(state).unwrap_or_else(PoisonError::into_inner)
        }
    }

    /// Waits, in real time, until the thread has gone to wait more often than
    /// `parks`: it has seen what there was to see and has nothing to do until the
    /// time moves or it is told something. (The 10 s are for a machine that does not
    /// run the thread, not part of any claim.)
    fn parked_after(clock: &FakeClock, parks: usize) {
        let settled = wait_for(Duration::from_secs(10), || {
            (clock.parks.load(Ordering::SeqCst) > parks).then_some(())
        });
        assert!(settled.is_some(), "the sampler thread did not settle");
    }

    /// Lets `by` of time pass, wakes the thread, and waits until it has done what
    /// that allows (every sample that has come due) and has gone to wait again. The
    /// thread must be waiting when it is called: after `parked_after(&clock, 0)`, or
    /// after another `advance`.
    fn advance<T>(clock: &FakeClock, sampler: &BackgroundSampler<T>, by: Duration) {
        let parks = clock.parks.load(Ordering::SeqCst);
        clock.pass(by);
        {
            // (under the lock the thread holds from looking at the time to waiting, so
            // that the wake-up cannot fall between the two)
            let _state = lock(&sampler.shared.control.state);
            sampler.shared.control.changed.notify_all();
        }
        parked_after(clock, parks);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A sampler that takes `took` of the clock's time per sample and notes when
    /// each one started.
    fn timed_on(
        clock: Arc<FakeClock>,
        took: Duration,
        starts: Arc<Mutex<Vec<Instant>>>,
    ) -> impl FnMut(&Cancel) -> Option<u32> + Send + 'static {
        move |_| {
            starts.lock().unwrap().push(clock.now());
            clock.pass(took);
            Some(1)
        }
    }

    #[test]
    fn samples_start_no_more_often_than_the_minimum_period() {
        let clock = FakeClock::new();
        let starts = Arc::new(Mutex::new(Vec::new()));
        let options = SamplerOptions {
            min_period: ms(100),
            ..quick()
        };
        let mut sampler = BackgroundSampler::spawn_on(
            "t",
            options,
            None,
            clock.clone(),
            timed_on(clock.clone(), Duration::ZERO, starts.clone()),
        );
        parked_after(&clock, 0);
        let first = clock.now();
        // Steps of 30 ms, of which no due time is a multiple: every wake-up is late.
        for _ in 0..15 {
            advance(&clock, &sampler, ms(30));
        }
        assert!(sampler.stop());
        let starts = starts.lock().unwrap().clone();
        // The k-th sample is due k periods after the first, and is started at the
        // first step that reaches it, never before.
        assert_eq!(starts.len(), 5, "{starts:?}");
        for (k, start) in starts.iter().enumerate() {
            let due = first + ms(100) * u32::try_from(k).unwrap();
            assert!(
                *start >= due,
                "sample {k} started before it was due: {starts:?}"
            );
            assert!(
                *start < due + ms(30),
                "sample {k} started a step late: {starts:?}"
            );
        }
    }

    #[test]
    fn the_pace_does_not_drift_when_the_wake_ups_are_late() {
        // A wait can end late: on Windows on a tick of the timer, up to 15.6 ms after the
        // time asked for. If each start were scheduled a period after the previous one
        // *actually* started, that lateness would add up and the periods below would
        // hold fewer samples. They are scheduled a period after the previous one was
        // *due*, so each is late on its own only: the clock moves in steps of 30 ms here,
        // so every wake-up is late by up to 29 ms (more than half a period), and every
        // one of the 26 due times, from the first to the 25th period, has its sample.
        let clock = FakeClock::new();
        let starts = Arc::new(Mutex::new(Vec::new()));
        let options = SamplerOptions {
            min_period: ms(50),
            ..quick()
        };
        let mut sampler = BackgroundSampler::spawn_on(
            "t",
            options,
            None,
            clock.clone(),
            timed_on(clock.clone(), Duration::ZERO, starts.clone()),
        );
        parked_after(&clock, 0);
        let first = clock.now();
        let mut passed = Duration::ZERO;
        while passed < ms(1250) {
            advance(&clock, &sampler, ms(30));
            passed += ms(30);
        }
        assert!(sampler.stop());
        let starts = starts.lock().unwrap().clone();
        let due = usize::try_from(passed.as_millis() / 50).unwrap() + 1;
        assert_eq!(
            starts.len(),
            due,
            "{passed:?} hold {due} due times: {starts:?}"
        );
        // and each of them was started once it was due, within the step that reached it
        for (k, start) in starts.iter().enumerate() {
            let due = first + ms(50) * u32::try_from(k).unwrap();
            assert!(
                *start >= due && *start < due + ms(30),
                "sample {k}: {starts:?}"
            );
        }
    }

    #[test]
    fn a_sample_that_overruns_the_period_is_followed_at_once_by_the_next() {
        let clock = FakeClock::new();
        let starts = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::clone(&starts);
        let on = clock.clone();
        let mut sampler =
            BackgroundSampler::spawn_on("t", quick(), None, clock.clone(), move |cancel| {
                let mut starts = started.lock().unwrap();
                if starts.len() == 4 {
                    // enough: wait to be stopped, so that the thread does not run on
                    drop(starts);
                    cancel.wait(Duration::from_secs(3600));
                    return None;
                }
                starts.push(on.now());
                drop(starts);
                // A sample of 150 ms, three periods
                on.pass(ms(150));
                Some(1)
            });
        let ready = wait_for(Duration::from_secs(10), || {
            (starts.lock().unwrap().len() == 4).then_some(())
        });
        assert!(ready.is_some(), "four samples");
        assert!(sampler.stop());
        let starts = starts.lock().unwrap().clone();
        // Each starts when the one before finished (150 ms), not a period after that
        // and not before it: the sampler never waits and never overlaps.
        let gaps: Vec<Duration> = starts.windows(2).map(|w| w[1] - w[0]).collect();
        assert_eq!(gaps, [ms(150); 3], "{starts:?}");
    }

    #[test]
    fn a_sample_is_timed_to_finish_just_before_the_expected_read() {
        let clock = FakeClock::new();
        let starts = Arc::new(Mutex::new(Vec::new()));
        let options = SamplerOptions {
            min_period: ms(300),
            max_age: Duration::from_secs(1),
            lead: ms(40),
            stop_grace: ms(300),
        };
        let read = clock.now() + ms(250);
        let mut sampler = BackgroundSampler::spawn_on(
            "t",
            options,
            Some(read),
            clock.clone(),
            timed_on(clock.clone(), Duration::ZERO, starts.clone()),
        );
        parked_after(&clock, 0);
        // Not at once: shortly before the read, by the lead.
        advance(&clock, &sampler, ms(209));
        assert!(
            starts.lock().unwrap().is_empty(),
            "started before it was time"
        );
        advance(&clock, &sampler, ms(1));
        assert_eq!(*starts.lock().unwrap(), [read - ms(40)]);
        // The first read happens; the next is expected a period later.
        advance(&clock, &sampler, ms(45));
        let parks = clock.parks.load(Ordering::SeqCst);
        sampler.expect_read_at(read + ms(300));
        parked_after(&clock, parks);
        // The second sample is due a period after the first was due, which is the lead
        // before that read.
        advance(&clock, &sampler, ms(254));
        assert_eq!(
            starts.lock().unwrap().len(),
            1,
            "started before it was time"
        );
        advance(&clock, &sampler, ms(1));
        assert!(sampler.stop());
        assert_eq!(
            *starts.lock().unwrap(),
            [read - ms(40), read + ms(300) - ms(40)]
        );
    }

    #[test]
    fn a_far_away_expected_read_does_not_hold_the_sampler_back() {
        let clock = FakeClock::new();
        let starts = Arc::new(Mutex::new(Vec::new()));
        let mut sampler = BackgroundSampler::spawn_on(
            "t",
            quick(),
            None,
            clock.clone(),
            timed_on(clock.clone(), Duration::ZERO, starts.clone()),
        );
        parked_after(&clock, 0);
        let first = clock.now();
        assert_eq!(
            *starts.lock().unwrap(),
            [first],
            "the first sample is taken at once"
        );
        // The next read is an hour away. A start is never more than a period after its
        // floor, whatever the time of the read, and the floor is a period after the
        // start before was due: so the samples come every two periods (100 ms here),
        // and not held back to the read.
        let parks = clock.parks.load(Ordering::SeqCst);
        sampler.expect_read_at(first + Duration::from_secs(3600));
        parked_after(&clock, parks);
        for _ in 0..6 {
            advance(&clock, &sampler, ms(50));
        }
        assert!(sampler.stop());
        assert_eq!(
            *starts.lock().unwrap(),
            [first, first + ms(100), first + ms(200), first + ms(300)]
        );
    }

    #[test]
    fn stop_does_not_wait_for_a_sampler_that_obeys_the_cancel() {
        let token = Arc::new(());
        let held_token = token.clone();
        let (entered, inside) = mpsc::channel();
        let mut sampler = BackgroundSampler::spawn("t", quick(), None, move |cancel| {
            let _held = &held_token;
            let _ = entered.send(());
            // Hung, but it looks at the cancel.
            cancel.wait(Duration::from_secs(3600));
            None::<u32>
        });
        // (in the sample: a stop before it would be a stop before it started)
        inside
            .recv_timeout(Duration::from_secs(10))
            .expect("the sample started");
        let stopping = Instant::now();
        assert!(sampler.stop(), "the thread must be joined");
        // (what is claimed is that the 1 h wait was not waited for; 2 s is a bound no
        // loaded machine reaches, where 250 ms was one it did)
        assert!(stopping.elapsed() < Duration::from_secs(2));
        assert_eq!(held(&token), 0, "the thread is gone");
        assert_eq!(sampler.latest(Instant::now()), None);
    }

    #[test]
    fn stop_gives_up_on_a_sampler_that_ignores_the_cancel_after_the_grace() {
        let token = Arc::new(());
        let held_token = token.clone();
        let (release, released) = mpsc::channel::<()>();
        let (entered, inside) = mpsc::channel();
        let mut sampler = BackgroundSampler::spawn("t", quick(), None, move |_| {
            let _held = &held_token;
            let _ = entered.send(());
            // Hung and deaf to the cancel, until the test lets it go.
            let _ = released.recv();
            None::<u32>
        });
        // (in the sample: a stop before it would be a stop before it started)
        inside
            .recv_timeout(Duration::from_secs(10))
            .expect("the sample started");
        let stopping = Instant::now();
        assert!(!sampler.stop(), "the thread could not be joined");
        let waited = stopping.elapsed();
        assert!(waited >= Duration::from_millis(280), "{waited:?}");
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        // Let it go: it ends by itself and publishes nothing.
        drop(release);
        let gone = wait_for(Duration::from_secs(2), || (held(&token) == 0).then_some(()));
        assert!(gone.is_some(), "the thread must end once it is released");
        assert_eq!(sampler.latest(Instant::now()), None);
    }

    #[test]
    fn a_dropped_sampler_stops_its_thread() {
        let token = Arc::new(());
        let (_commands, receiver) = mpsc::channel();
        let sampler =
            BackgroundSampler::spawn("t", quick(), None, scripted(receiver, token.clone()));
        thread::sleep(Duration::from_millis(20));
        assert_eq!(held(&token), 1);
        drop(sampler);
        assert_eq!(held(&token), 0, "dropping must join the thread");
    }

    #[test]
    fn many_samplers_in_one_process_leave_no_thread_behind() {
        let token = Arc::new(());
        for round in 0..25_u32 {
            let held_token = token.clone();
            let mut sampler = BackgroundSampler::spawn("t", quick(), None, move |_| {
                let _held = &held_token;
                Some(round)
            });
            thread::sleep(Duration::from_millis(3));
            if round % 2 == 0 {
                assert!(sampler.stop());
            }
        }
        assert_eq!(held(&token), 0);
    }

    #[test]
    fn a_sample_that_finishes_after_the_stop_is_not_published() {
        let (commands, receiver) = mpsc::channel();
        let token = Arc::new(());
        let mut sampler =
            BackgroundSampler::spawn("t", quick(), None, scripted(receiver, token.clone()));
        sampler.signal_stop();
        let _ = commands.send(Some(9));
        assert!(sampler.stop());
        assert_eq!(sampler.latest(Instant::now()), None);
    }

    #[test]
    fn the_cancel_wakes_a_waiter_and_is_shared_by_its_clones() {
        let seen = Arc::new(Mutex::new(None));
        let record = seen.clone();
        let (entered, inside) = mpsc::channel();
        let mut sampler = BackgroundSampler::spawn("t", quick(), None, move |cancel| {
            let started = Instant::now();
            let _ = entered.send(());
            let woken = cancel.clone().wait(Duration::from_secs(3600));
            *record.lock().unwrap() = Some((woken, started.elapsed(), cancel.is_cancelled()));
            None::<u32>
        });
        inside
            .recv_timeout(Duration::from_secs(10))
            .expect("the sample started");
        assert!(sampler.stop());
        let (woken, waited, cancelled) = seen.lock().unwrap().expect("the sampler ran");
        assert!(woken && cancelled);
        // (the wait was 1 h: 2 s says it ended with the stop)
        assert!(waited < Duration::from_secs(2), "{waited:?}");
    }

    // When the next sample starts: the pure part of the pacing.

    fn pacing() -> SamplerOptions {
        SamplerOptions {
            min_period: Duration::from_millis(1000),
            max_age: Duration::from_millis(3000),
            lead: Duration::from_millis(100),
            stop_grace: Duration::from_millis(300),
        }
    }

    #[test]
    fn without_a_known_read_the_sample_starts_at_the_floor() {
        let floor = Instant::now();
        assert_eq!(start_time(floor, None, ms(50), &pacing()), floor);
    }

    #[test]
    fn a_sample_is_timed_to_finish_the_lead_before_the_read() {
        let floor = Instant::now();
        // The read is 1 s after the floor; the sample takes 50 ms and is to
        // finish 100 ms before the read.
        let read = floor + ms(1000);
        assert_eq!(
            start_time(floor, Some(read), ms(50), &pacing()),
            read - ms(150)
        );
    }

    #[test]
    fn a_start_a_little_late_for_the_read_is_kept_not_moved() {
        let floor = Instant::now();
        // The ideal start is 40 ms before the floor: within half a lead (50 ms)
        // late, so it starts at the floor, for this read.
        let read = floor + ms(110);
        assert_eq!(start_time(floor, Some(read), ms(50), &pacing()), floor);
    }

    #[test]
    fn a_start_too_late_for_the_read_aims_at_the_next_one_so_the_phase_recovers() {
        let floor = Instant::now();
        // The ideal start is 100 ms before the floor: more than half a lead
        // late. Starting now would finish after the read, and, a period of
        // 1 s after the previous start being the earliest of the next one, every
        // sample after would be just as late for ever. So it aims at the read
        // after: a period later.
        let read = floor + ms(50);
        assert_eq!(
            start_time(floor, Some(read), ms(50), &pacing()),
            read - ms(150) + ms(1000)
        );
    }

    #[test]
    fn a_read_long_past_is_followed_by_a_start_within_one_period_of_the_floor() {
        let floor = Instant::now() + Duration::from_secs(1000);
        let read = floor - Duration::from_secs(100) - ms(37);
        let start = start_time(floor, Some(read), ms(50), &pacing());
        // Not before the floor less the half lead, and within a period of it.
        assert!(start + ms(50) >= floor, "{:?}", floor - start);
        assert!(start <= floor + ms(1000));
        // On the grid of the reads: whole periods after the ideal start.
        let ideal = read - ms(150);
        let grid = start.duration_since(ideal).as_millis() % 1000;
        assert_eq!(grid, 0);
    }

    #[test]
    fn a_read_far_ahead_does_not_hold_the_start_beyond_one_period() {
        let floor = Instant::now();
        let read = floor + Duration::from_secs(3600);
        assert_eq!(
            start_time(floor, Some(read), ms(50), &pacing()),
            floor + ms(1000)
        );
    }

    #[test]
    fn a_sample_that_does_not_fit_between_two_reads_starts_at_the_floor() {
        let floor = Instant::now();
        // 2.5 s per sample: the next one starts when the last one ended,
        // whatever the reads.
        for read in [floor - ms(300), floor + ms(10), floor + ms(900)] {
            assert_eq!(
                start_time(floor, Some(read), ms(2500), &pacing()),
                floor,
                "read {read:?}"
            );
        }
        // Just fits: 850 ms and a lead of 100 ms are under a period.
        let read = floor + ms(1000);
        assert_eq!(
            start_time(floor, Some(read), ms(850), &pacing()),
            read - ms(950)
        );
        // Just does not: 900 ms and the lead are a whole period.
        assert_eq!(start_time(floor, Some(read), ms(900), &pacing()), floor);
    }

    #[test]
    fn a_read_before_the_origin_of_the_clock_is_not_an_overflow() {
        let floor = Instant::now();
        let origin = floor.checked_sub(Duration::from_secs(1 << 40));
        // Where the clock cannot go back that far, the read is as good as none.
        if origin.is_none() {
            assert_eq!(
                start_time(floor, Some(floor), Duration::from_secs(1 << 40), &pacing()),
                floor
            );
        }
        assert_eq!(
            start_time(
                floor,
                Some(floor),
                Duration::MAX,
                &SamplerOptions {
                    lead: Duration::MAX,
                    ..pacing()
                }
            ),
            floor
        );
    }

    #[test]
    fn waiting_without_a_cancel_times_out_with_false() {
        let seen = Arc::new(Mutex::new(None));
        let record = seen.clone();
        let mut sampler = BackgroundSampler::spawn("t", quick(), None, move |cancel| {
            if record.lock().unwrap().is_none() {
                let started = Instant::now();
                let woken = cancel.wait(Duration::from_millis(40));
                *record.lock().unwrap() = Some((woken, started.elapsed()));
            }
            cancel.wait(Duration::from_secs(3600));
            None::<u32>
        });
        wait_for(Duration::from_secs(2), || *seen.lock().unwrap()).expect("the wait ended");
        let (woken, waited) = seen.lock().unwrap().unwrap();
        assert!(!woken);
        assert!(waited >= Duration::from_millis(38), "{waited:?}");
        assert!(sampler.stop());
    }
}
