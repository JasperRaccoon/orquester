//! Port of apps/daemon/src/workflows/nodes/regex-worker.test.ts: the matches operator runs in a worker with a hard timeout.
use super::*;

fn job(source: &str, flags: &str, text: impl Into<String>) -> RuleMatchJob {
    RuleMatchJob { source: source.into(), flags: flags.into(), text: text.into() }
}

fn plain(result: bool) -> RuleMatchAnswer {
    RuleMatchAnswer { result, warning: None }
}

/// Stops the clock of the deadline until dropped: a worker that waits for the CPU still answers. The paused clock does not run ahead
/// while a blocking task does.
fn without_deadline() -> std::sync::mpsc::Sender<()> {
    let (hold, held) = std::sync::mpsc::channel();
    rt::spawn(async move { _ = rt::runtime::blocking(move || Ok(held.recv().is_err())).await }).detach();
    tokio::time::pause();
    hold
}

/// "an ordinary pattern answers"
#[rt::test]
async fn an_ordinary_pattern_answers() {
    let _hold = without_deadline();
    let matcher = shared_regex_matcher();
    assert_eq!(matcher.r#match(job("^fe(at)?", "i", "Feature/x")).await, plain(true));
    assert_eq!(matcher.r#match(job("^fix", "", "feature/x")).await, plain(false));
    matcher.close().await;
}

/// "a catastrophic pattern is stopped at the deadline, the loop stays free, and the next search works"
#[rt::test]
async fn a_catastrophic_pattern_is_stopped() {
    let matcher = shared_regex_matcher();
    let loop_progress = Rc::new(Cell::new(false));
    let probe = loop_progress.clone();
    rt::spawn(async move {
        rt::promise::tick().await;
        probe.set(true);
    })
    .detach();
    let slow = matcher.r#match(job("a*a*a*a*a*a*a*b", "", "a".repeat(100_000))).await;
    assert!(!slow.result);
    let warning = slow.warning.unwrap_or_default();
    assert!(rt::re!(r"pattern took longer than \d+ ms to search and was stopped").test(&warning), "{warning}");
    assert!(loop_progress.get(), "the event loop progresses before the search settles");
    let _hold = without_deadline();
    assert_eq!(matcher.r#match(job("b$", "", "ab")).await, plain(true), "a fresh worker answers");
    matcher.close().await;
}

/// Not in TS: the port's worker is a process that speaks in lines, and `readline` also ends one at U+2028 and U+2029.
#[rt::test]
async fn line_separators_reach_the_worker() {
    let _hold = without_deadline();
    let matcher = shared_regex_matcher();
    assert_eq!(matcher.r#match(job("^a.b\u{2029}$", "s", "a\u{2028}b\u{2029}")).await, plain(true));
    let odd = matcher.r#match(job("(\u{2028}", "", "a")).await;
    let warning = "Rule \"matches\": the pattern could not be evaluated — Invalid regular expression: /(\u{2028}/: Unterminated group";
    assert_eq!(odd, RuleMatchAnswer { result: false, warning: Some(warning.into()) });
    matcher.close().await;
}

/// Not in TS: a search asked for before a close still answers, on a fresh worker, even when nobody waits for the close to end.
#[rt::test]
async fn a_search_outlives_a_close_nobody_waits_for() {
    let _hold = without_deadline();
    let matcher = shared_regex_matcher();
    let search = matcher.r#match(job("b$", "", "ab"));
    let mut closing = Box::pin(matcher.close());
    std::future::poll_fn(|cx| {
        assert!(closing.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    drop(closing);
    assert_eq!(search.await, plain(true));
    matcher.close().await;
}
