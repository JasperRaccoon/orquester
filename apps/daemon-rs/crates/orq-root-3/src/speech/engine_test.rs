//! Port of apps/daemon/src/speech/engine.test.ts
use super::*;
use orq_api_5::api_pkg::SpeechLanguage;
use rt::fetch::{fetch_fn, override_fetch};

/// "a load goes on while anybody waits for it, and stops when the last one leaves"
#[rt::test]
async fn a_load_goes_on_while_anybody_waits_for_it() {
    let dir = rt::testing::temp_dir("voice-");
    let fetching = Deferred::new();
    let asked = fetching.clone();
    let _fetch = override_fetch(fetch_fn(move |_, init| {
        let signal = init.signal.unwrap();
        asked.resolve(signal.clone());
        async move { Err(signal.wait().await) }
    }));
    let engine = SpeechEngine::new(dir.path());
    let [first, second, dictation] = [(); 3].map(|()| AbortController::new());
    let prepare = |download, signal: AbortSignal| {
        let engine = engine.clone();
        rt::spawn(async move { engine.prepare(SpeechModel::Small, true, download, signal, Rc::new(|_| {})).await.is_err() })
    };
    let (one, two) = (prepare(true, first.signal()), prepare(false, second.signal()));
    let recording = {
        let (engine, signal) = (engine.clone(), dictation.signal());
        let options = SpeechOptions { model: SpeechModel::Small, cpu_only: true, language: SpeechLanguage::Auto, filter_silence: true };
        rt::spawn(async move { engine.start(options, signal).await.is_err() })
    };
    let load = fetching.promise().await;
    first.abort();
    assert!(!load.aborted());
    dictation.abort();
    assert!(!load.aborted());
    second.abort();
    assert!(load.aborted());
    assert!(one.await && two.await && recording.await);
}
