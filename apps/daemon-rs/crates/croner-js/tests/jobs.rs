//! Scheduled jobs on a paused clock.
use croner_js::{Catch, Cron, CronCallback, CronOptions, Protect, scheduled_jobs};
use rt_core::runtime::run_test;
use rt_core::time::{advance, mock_now, sleep};
use rt_core::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

const START: i64 = 1_798_200_000_000; // 2026-12-25T12:00:00Z

fn utc() -> CronOptions {
    CronOptions { timezone: Some("UTC".into()), ..Default::default() }
}
fn counter(result: fn() -> Result<()>) -> (Rc<RefCell<Vec<i64>>>, CronCallback) {
    let runs = Rc::new(RefCell::new(Vec::new()));
    let seen = runs.clone();
    let f: CronCallback = Rc::new(move |_, _| {
        seen.borrow_mut().push((rt_core::time::now_ms() - START) / 1000);
        Box::pin(async move { result() })
    });
    (runs, f)
}
fn on_clock(body: impl AsyncFnOnce()) {
    run_test(true, async {
        mock_now(START);
        body().await;
    });
}

#[test]
fn a_job_fires_on_its_pattern_until_stopped() {
    on_clock(async || {
        let (runs, f) = counter(|| Ok(()));
        let job = Cron::with_fn("*/40 * * * * *", utc(), f).unwrap();
        assert!(job.is_running().unwrap());
        advance(125_000).await;
        assert_eq!(*runs.borrow(), [40, 60, 100, 120]);
        assert_eq!(job.current_run(), Some(START + 120_000));
        assert_eq!(job.previous_run(), Some(START + 120_000));
        job.stop();
        advance(120_000).await;
        assert_eq!(runs.borrow().len(), 4);
        assert!(job.is_stopped() && !job.is_running().unwrap() && !job.resume());
        assert_eq!(job.next_run(None).unwrap(), None);
    });
}

#[test]
fn max_runs_and_pause_hold_runs_back() {
    on_clock(async || {
        let (runs, f) = counter(|| Ok(()));
        let job = Cron::with_fn("* * * * *", CronOptions { max_runs: Some(2.0), ..utc() }, f).unwrap();
        assert!(job.pause());
        advance(61_000).await;
        assert!(runs.borrow().is_empty());
        assert!(job.resume());
        advance(600_000).await;
        assert_eq!(*runs.borrow(), [120, 180]);
        assert_eq!(job.runs_left(), 0.0);
    });
}

#[test]
fn protect_drops_a_trigger_while_the_last_run_goes_on() {
    on_clock(async || {
        let at = || (rt_core::time::now_ms() - START) / 1000;
        let dropped = Rc::new(RefCell::new(Vec::new()));
        let drops = dropped.clone();
        let started = Rc::new(RefCell::new(Vec::new()));
        let starts = started.clone();
        let protect = Protect::With(Rc::new(move |job: Rc<Cron>| {
            assert!(job.is_busy());
            drops.borrow_mut().push(at());
        }));
        let f: CronCallback = Rc::new(move |_, _| {
            starts.borrow_mut().push(at());
            Box::pin(async {
                sleep(145_000).await;
                Ok(())
            })
        });
        let job = Cron::with_fn("* * * * *", CronOptions { protect, ..utc() }, f).unwrap();
        advance(275_000).await;
        // A dropped trigger is tried again at every 30 s re-arm.
        assert_eq!(*started.borrow(), [60, 210]);
        assert_eq!(*dropped.borrow(), [120, 150, 180, 240, 270]);
        job.stop();
    });
}

#[test]
fn catch_takes_the_functions_error() {
    on_clock(async || {
        let (_, fail) = counter(|| Err(Error::new("boom")));
        let plain = Cron::new("* * * * *", utc()).unwrap();
        plain.schedule(Some(fail.clone())).unwrap();
        assert_eq!(plain.trigger().await.unwrap_err().message(), "boom");
        assert_eq!(
            plain.schedule(Some(fail.clone())).unwrap_err().message(),
            "Cron: It is not allowed to schedule two functions using the same Croner instance."
        );
        let caught = Rc::new(RefCell::new(Vec::new()));
        let seen = caught.clone();
        let catch = Catch::With(Rc::new(move |error: Error, _| seen.borrow_mut().push(error.message().to_string())));
        let job = Cron::with_fn("* * * * *", CronOptions { catch, ..utc() }, fail).unwrap();
        job.trigger().await.unwrap();
        assert_eq!(*caught.borrow(), ["boom"]);
        assert!(!job.is_busy());
    });
}

#[test]
fn a_run_once_job_and_a_named_one() {
    on_clock(async || {
        let (runs, f) = counter(|| Ok(()));
        let named = || CronOptions { name: Some("once".into()), ..utc() };
        let job = Cron::with_fn(START + 95_000, named(), f).unwrap();
        assert_eq!((job.get_once(), job.get_pattern()), (Some(START + 95_000), None));
        assert_eq!(Cron::new("* * * * *", named()).unwrap_err().message(), "Cron: Tried to initialize new named job 'once', but name already taken.");
        advance(300_000).await;
        assert_eq!(*runs.borrow(), [95]);
        assert_eq!(scheduled_jobs().len(), 1);
        job.stop();
        assert!(scheduled_jobs().is_empty());
        assert_eq!(Cron::new("@hourly", named()).unwrap().get_pattern(), Some("0 * * * *"));
    });
}
