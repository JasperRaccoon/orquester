//! Port of apps/daemon/src/daily-log.test.ts
use super::*;
use rt::testing::temp_dir;

/// A clock whose time and pending timer the test moves by hand.
struct FakeClock {
    ms: Cell<i64>,
    /// When it is due and what it runs.
    timer: RefCell<Option<FakeTimer>>,
}
struct FakeTimer {
    at: i64,
    f: Box<dyn FnOnce()>,
    handle: DailyLogTimer,
}
impl FakeClock {
    fn new(ms: i64) -> Rc<Self> {
        Rc::new(Self { ms: Cell::new(ms), timer: RefCell::default() })
    }
    fn due(&self) -> Option<i64> {
        self.timer.borrow().as_ref().map(|timer| timer.at)
    }
    /// Move to the pending timer's time and fire it.
    fn fire(&self) {
        let timer = self.timer.take().expect("a timer is pending");
        self.ms.set(timer.at);
        (timer.f)();
    }
}
impl DailyLogClock for FakeClock {
    fn now(&self) -> i64 {
        self.ms.get()
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> DailyLogTimer {
        let handle: DailyLogTimer = Rc::new(());
        self.timer.replace(Some(FakeTimer { at: self.ms.get() + ms, f, handle: handle.clone() }));
        handle
    }
    fn clear_timeout(&self, handle: &DailyLogTimer) {
        let ours = self.timer.borrow().as_ref().is_some_and(|timer| Rc::ptr_eq(&timer.handle, handle));
        if ours {
            self.timer.replace(None);
        }
    }
}

fn local(year: i64, month: i64, day: i64, hours: i64, minutes: i64) -> i64 {
    Date::local(year, month - 1, day, hours, minutes, 0, 0).get_time() as i64
}

fn options(dir: &str, clock: &Rc<FakeClock>) -> DailyLogOptions {
    let dir = dir.to_owned();
    DailyLogOptions { clock: Some(clock.clone()), ..DailyLogOptions::new(Rc::new(move || dir.clone())) }
}

fn read(path: &str) -> String {
    sync::read_file_to_string(path).expect("a log file")
}

fn sorted(dir: &str) -> Vec<String> {
    let mut names = sync::readdir(dir).expect("the logs directory");
    names.sort();
    names
}

/// "rolls over at local midnight without losing a line, and the timer fires at midnight"
#[rt::test]
async fn rolls_over_at_local_midnight_without_losing_a_line() {
    let dir = temp_dir("orq-daily-log-");
    let clock = FakeClock::new(local(2026, 10, 21, 23, 59));
    let log = DailyLogStream::new(options(&dir, &clock));
    assert_eq!(clock.due(), Some(local(2026, 10, 22, 0, 0)), "armed for the next local midnight");
    for i in 0..100 {
        log.write(&format!("before {i}\n"));
    }
    clock.fire();
    assert_eq!(log.path(), dir.join("2026-10-22.log"));
    for i in 0..100 {
        log.write(&format!("after {i}\n"));
    }
    assert_eq!(clock.due(), Some(local(2026, 10, 23, 0, 0)), "re-armed for the day after");
    log.close().await;
    let lines = |word: &str| (0..100).map(|i| format!("{word} {i}\n")).collect::<String>();
    assert_eq!(read(&dir.join("2026-10-21.log")), lines("before"));
    assert_eq!(read(&dir.join("2026-10-22.log")), lines("after"));
    assert_eq!(clock.due(), None, "close clears the timer");
}

/// "a write after midnight goes to the new day even before the timer fires"
#[rt::test]
async fn a_write_after_midnight_goes_to_the_new_day_before_the_timer_fires() {
    let dir = temp_dir("orq-daily-log-");
    let clock = FakeClock::new(local(2026, 10, 21, 22, 0));
    let log = DailyLogStream::new(options(&dir, &clock));
    log.write("late\n");
    clock.ms.set(local(2026, 10, 23, 1, 0)); // slept through a whole day
    log.write("woke\n");
    log.close().await;
    assert_eq!(read(&dir.join("2026-10-21.log")), "late\n");
    assert_eq!(read(&dir.join("2026-10-23.log")), "woke\n");
}

/// "continues today's file at boot and starts a new part at the size cap"
#[rt::test]
async fn continues_todays_file_at_boot_and_starts_a_new_part_at_the_size_cap() {
    let dir = temp_dir("orq-daily-log-");
    dir.write("2026-10-22.log", "x".repeat(8));
    let clock = FakeClock::new(local(2026, 10, 22, 12, 0));
    let capped = |max_bytes| DailyLogStream::new(DailyLogOptions { max_bytes: Some(max_bytes), ..options(&dir, &clock) });
    let log = capped(10);
    log.write("ab"); // 10 bytes: still fits
    log.write("cdef"); // would pass the cap: part 1
    log.write("ghijklmnopq"); // larger than the cap alone: part 2, written whole
    log.write("r");
    log.close().await;
    assert_eq!(read(&dir.join("2026-10-22.log")), "xxxxxxxxab");
    assert_eq!(read(&dir.join("2026-10-22.1.log")), "cdef");
    assert_eq!(read(&dir.join("2026-10-22.2.log")), "ghijklmnopq");
    assert_eq!(read(&dir.join("2026-10-22.3.log")), "r");

    // A restart the same day continues the last part, or the next one when it is full.
    let again = capped(10);
    assert_eq!(again.path(), dir.join("2026-10-22.3.log"));
    again.close().await;
    let full = capped(1);
    assert_eq!(full.path(), dir.join("2026-10-22.4.log"));
    full.close().await;
}

/// Settled, and the file written to now is there: a loaded machine may open it after the prune.
async fn settled_and_open(log: &DailyLogStream) {
    log.settled().await;
    let opened = rt::Deferred::new();
    let (done, seen) = (opened.clone(), opened.promise());
    let subscription = {
        let stream = log.stream.borrow();
        let stream = stream.as_ref().unwrap();
        if !stream.pending() {
            return;
        }
        stream.on_open(move |_| {
            done.resolve(());
        })
    };
    seen.await;
    subscription.off();
}

/// "prunes daily files older than the retention at boot and at each midnight, nothing else"
#[rt::test]
async fn prunes_daily_files_older_than_the_retention_and_nothing_else() {
    let dir = temp_dir("orq-daily-log-");
    for name in ["2026-10-01.log", "2026-10-07.log", "2026-10-07.3.log", "2026-10-08.log", "2026-10-21.log", "notes.txt", "2020-01-01.log.gz"] {
        dir.write(name, "old\n");
    }
    let clock = FakeClock::new(local(2026, 10, 22, 9, 0));
    let log = DailyLogStream::new(DailyLogOptions { retention_days: Some(14), ..options(&dir, &clock) });
    settled_and_open(&log).await;
    assert_eq!(sorted(&dir), ["2020-01-01.log.gz", "2026-10-08.log", "2026-10-21.log", "2026-10-22.log", "notes.txt"]);
    clock.fire(); // 2026-10-23 00:00: 2026-10-08 is now 15 days old
    settled_and_open(&log).await;
    assert_eq!(sorted(&dir), ["2020-01-01.log.gz", "2026-10-21.log", "2026-10-22.log", "2026-10-23.log", "notes.txt"]);
    log.close().await;
}

/// "a changed logs directory takes effect at the next rollover"
#[rt::test]
async fn a_changed_logs_directory_takes_effect_at_the_next_rollover() {
    let dir = temp_dir("orq-daily-log-");
    let current = Rc::new(RefCell::new(dir.path().to_owned()));
    let clock = FakeClock::new(local(2026, 10, 21, 23, 0));
    let logs_dir = current.clone();
    let log = DailyLogStream::new(DailyLogOptions { logs_dir: Rc::new(move || logs_dir.borrow().clone()), ..options(&dir, &clock) });
    log.write("one\n");
    current.replace(dir.join("moved"));
    clock.fire();
    log.write("two\n");
    log.close().await;
    assert_eq!(read(&dir.join("2026-10-21.log")), "one\n");
    assert_eq!(read(&dir.join("moved/2026-10-22.log")), "two\n");
}

/// "a file that failed is opened again after a while, without waiting for midnight"
#[rt::test]
async fn a_failed_file_is_opened_again_after_a_while() {
    let dir = temp_dir("orq-daily-log-");
    let file = dir.join("2026-10-22.log");
    sync::mkdir(&file, MkdirOptions::RECURSIVE).unwrap(); // cannot be opened for writing
    let clock = FakeClock::new(local(2026, 10, 22, 12, 0));
    let failed = Deferred::new();
    let told = failed.clone();
    let on_error: DailyLogErrorHandler = Rc::new(move |_| {
        told.resolve(());
    });
    let log = DailyLogStream::new(DailyLogOptions { on_error: Some(on_error), ..options(&dir, &clock) });
    failed.promise().await;
    fs::rmdir(&file).await.unwrap();
    log.write("dropped\n"); // too soon for another open
    clock.ms.set(clock.ms.get() + 30_000);
    log.write("back\n");
    log.close().await;
    assert_eq!(read(&file), "back\n");
}
