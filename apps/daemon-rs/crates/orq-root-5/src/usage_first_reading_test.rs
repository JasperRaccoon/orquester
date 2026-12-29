//! Port of apps/daemon/src/usage-first-reading.test.ts
use super::*;
use orq_api_5::api_pkg::UsageWindow;
use orq_config_3::config_pkg::UsageChip;

/// "whenFirstReading waits for the first reading after start, and is bounded"
#[rt::test(paused)]
async fn when_first_reading_waits_for_the_first_reading_and_is_bounded() {
    let gate = Deferred::<()>::new();
    let release = gate.clone();
    let service = UsageService::new(UsageServiceDeps {
        fetch_claude: Rc::new(move || {
            let gate = gate.promise();
            Box::pin(async move {
                gate.await;
                let session = Some(UsageWindow { percent: 7.0, ..Default::default() });
                Ok(Some(AgentUsage { id: "claude".into(), available: true, session, ..Default::default() }))
            })
        }),
        read_codex: Rc::new(|| Box::pin(async { Ok(None) })),
        read_grok: None,
        get_prefs: Rc::new(|| Box::pin(async { UsagePrefs { enabled: true, agents: Default::default(), chip: UsageChip::Busiest } })),
    });
    // Nothing reads yet: only the bound ends this.
    service.when_first_reading(5).await;
    service.start();
    let waited = service.clone();
    let waiting = rt::spawn(async move { waited.when_first_reading(60_000).await });
    rt::promise::after_microtasks(5).await;
    assert!(!waiting.is_settled());
    release.resolve(());
    waiting.await;
    let reading = service.snapshot(false).await;
    assert_eq!(reading.agents[0].session.as_ref().map(|session| session.percent), Some(7.0));
    service.stop();
}

/// "a recompute asked for while one runs reads again after it, once for all who asked"
#[rt::test]
async fn a_recompute_asked_for_while_one_runs_reads_again_after_it() {
    let (gate, reads) = (Deferred::<()>::new(), Rc::new(Cell::new(0)));
    let (release, count) = (gate.clone(), reads.clone());
    let service = UsageService::new(UsageServiceDeps {
        fetch_claude: Rc::new(move || {
            let gate = gate.promise();
            count.set(count.get() + 1);
            let read = count.get();
            Box::pin(async move {
                if read == 1 {
                    gate.await;
                }
                let session = Some(UsageWindow { percent: f64::from(read), ..Default::default() });
                Ok(Some(AgentUsage { id: "claude".into(), available: true, session, ..Default::default() }))
            })
        }),
        read_codex: Rc::new(|| Box::pin(async { Ok(None) })),
        read_grok: None,
        get_prefs: Rc::new(|| Box::pin(async { UsagePrefs { enabled: true, agents: Default::default(), chip: UsageChip::Busiest } })),
    });
    let first = service.recompute();
    let (second, asking) = (service.recompute(), service.clone());
    let third = rt::spawn(async move { asking.snapshot(true).await });
    rt::promise::after_microtasks(5).await;
    assert_eq!(reads.get(), 1);
    release.resolve(());
    first.await;
    second.await;
    third.await;
    assert_eq!(reads.get(), 2);
    let reading = service.snapshot(false).await;
    assert_eq!(reading.agents[0].session.as_ref().map(|session| session.percent), Some(2.0));
}
