//! Port of apps/daemon/src/usage.check.ts
use super::*;
use indexmap::IndexMap;
use orq_api_5::api_pkg::UsageWindow;
use orq_config_3::config_pkg::UsageChip;

fn agent(id: &str, session: f64, weekly: f64) -> AgentUsage {
    let window = |percent| Some(UsageWindow { percent, ..Default::default() });
    AgentUsage { id: id.into(), available: true, session: window(session), weekly: window(weekly), ..Default::default() }
}
fn prefs(enabled: bool, codex: bool) -> UsagePrefs {
    UsagePrefs { enabled, agents: IndexMap::from([("claude".to_owned(), true), ("codex".to_owned(), codex)]), chip: UsageChip::Busiest }
}

/// The service, and how often it said `changed`.
fn make(prefs: UsagePrefs, claude: Option<AgentUsage>) -> (Rc<UsageService>, Rc<Cell<usize>>) {
    let service = UsageService::new(UsageServiceDeps {
        fetch_claude: Rc::new(move || Box::pin(std::future::ready(Ok(claude.clone())))),
        read_codex: Rc::new(|| Box::pin(async { Ok(Some(agent("codex", 3.0, 37.0))) })),
        read_grok: None,
        get_prefs: Rc::new(move || Box::pin(std::future::ready(prefs.clone()))),
    });
    let changed = Rc::new(Cell::new(0));
    let count = changed.clone();
    service.events.changed.on(move |_| count.set(count.get() + 1));
    (service, changed)
}
fn ids(reading: &UsageResponse) -> Vec<&str> {
    reading.agents.iter().map(|agent| agent.id.as_str()).collect()
}

#[rt::test]
async fn a_reading_holds_the_enabled_agents_and_is_told_only_when_it_moves() {
    let claude = || Some(agent("claude", 45.0, 69.0));

    // Snapshot(force) computes; both agents present when enabled.
    let (a, changed) = make(prefs(true, true), claude());
    assert_eq!(ids(&a.snapshot(true).await), ["claude", "codex"]);
    assert_eq!(changed.get(), 1); // emitted on first movement

    // Recompute with identical data does NOT re-emit (dedupe on agents payload).
    a.recompute().await;
    assert_eq!(changed.get(), 1);

    // Disabling an agent drops it.
    let (b, _) = make(prefs(true, false), claude());
    b.snapshot(true).await;
    assert_eq!(ids(&b.snapshot(false).await), ["claude"]);

    // enabled=false ⇒ no agents at all.
    let (c, _) = make(prefs(false, true), claude());
    assert_eq!(c.snapshot(true).await.agents.len(), 0);

    // A null claude source (not logged in) is simply omitted.
    let (d, _) = make(prefs(true, true), None);
    assert_eq!(ids(&d.snapshot(true).await), ["codex"]);
}
