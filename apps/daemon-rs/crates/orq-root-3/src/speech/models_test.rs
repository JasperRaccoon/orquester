use super::*;
use rt::abort::AbortController;
use rt::fetch::{Response, fetch_fn, override_fetch};
use std::cell::Cell;

/// prewarming never downloads and a truncated download leaves no usable or partial file
#[rt::test]
async fn a_truncated_download_leaves_nothing() {
    let dir = rt::testing::temp_dir("voice-");
    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let _fetch = override_fetch(fetch_fn(move |_, _| {
        count.set(count.get() + 1);
        async { Response::new("short", 200) }
    }));
    let signal = AbortController::new().signal();
    let files = |download| speech_files(dir.path(), SpeechModel::Small, &signal, download, Rc::new(|_| {}));
    assert!(files(false).await.unwrap_err().is::<ModelMissing>());
    assert_eq!(calls.get(), 0);
    assert!(files(true).await.unwrap_err().message().contains("Invalid speech model"));
    assert_eq!(calls.get(), 1);
    assert!(rt::fs::readdir(dir.path()).await.unwrap().is_empty());
}
