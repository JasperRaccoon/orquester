//! Port of apps/daemon/src/agent-isolation/codex-seed.test.ts
use super::*;
use rt::testing::{TempDir, fixture_path, temp_dir};

struct Homes {
    root: TempDir,
    codex_home: String,
    sessions_target: String,
    log_file: String,
}

fn setup() -> Homes {
    let root = temp_dir("codex-seed-");
    let codex_home = root.join("profile-home");
    fs::sync::mkdir(&codex_home, MkdirOptions::RECURSIVE).unwrap();
    root.write("account-home/sessions/rollout-1.jsonl", "{}\n");
    Homes { codex_home, sessions_target: root.join("account-home/sessions"), log_file: root.join("fake.log"), root }
}

impl Homes {
    fn options(&self, env: &[(&str, &str)]) -> SeedCodexHomeOptions {
        let path = rt::env::get("PATH").unwrap_or_default();
        let base = [("PATH", path.as_str()), ("HOME", &self.root), ("FAKE_SEED_LOG", &self.log_file)];
        SeedCodexHomeOptions {
            codex_home: self.codex_home.clone(),
            sessions_target: self.sessions_target.clone(),
            codex_bin: rt::process::node_path(),
            args: Some(vec![fixture_path("agent-isolation/testing/fake-codex-seed.mjs"), "app-server".into()]),
            env: base.iter().chain(env).map(|(name, value)| (name.to_string(), value.to_string())).collect(),
            // The fake is a Node script: generous on a loaded host.
            timeout_ms: Some(60_000),
            exit_grace_ms: None,
        }
    }

    fn sessions(&self) -> String {
        join(&[&self.codex_home, "sessions"])
    }

    fn db(&self) -> String {
        join(&[&self.codex_home, CODEX_STATE_DB_FILE])
    }

    async fn events(&self) -> Vec<Value> {
        let Ok(log) = fs::read_file_to_string(&self.log_file).await else { return Vec::new() };
        log.split('\n').filter(|line| !line.is_empty()).map(|line| rt::json::parse(line).unwrap()).collect()
    }

    /// Every child that started is gone; how many there were.
    async fn gone_children(&self) -> usize {
        let events = self.events().await;
        let started: Vec<_> = events.iter().filter(|line| line["event"] == "start").collect();
        for line in &started {
            let pid = line["pid"].as_i64().unwrap();
            let gone = rt::process::kill(pid, 0).unwrap_err();
            assert_eq!(gone.code(), Some("ESRCH"), "child {pid} is gone");
        }
        started.len()
    }

    async fn assert_linked(&self) {
        assert!(fs::lstat(&self.sessions()).await.unwrap().is_symbolic_link());
        assert_eq!(fs::readlink(&self.sessions()).await.unwrap(), self.sessions_target);
        assert_eq!(fs::readdir(&self.sessions()).await.unwrap(), ["rollout-1.jsonl"]);
    }
}

fn starts(log: &[Value]) -> usize {
    log.iter().filter(|line| line["event"] == "start").count()
}

fn initialize(log: &[Value]) -> &Value {
    log.iter().find(|line| line["event"] == "initialize").expect("an initialize line")
}

/// seeds a fresh home on an empty real sessions/ directory, then links it
#[rt::test]
async fn seeds_a_fresh_home_on_an_empty_real_sessions_directory_then_links_it() {
    let homes = setup();
    assert!(!codex_state_db_present(&homes.codex_home).await);
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::Seeded);
    homes.assert_linked().await;
    assert!(codex_state_db_present(&homes.codex_home).await);
    let log = homes.events().await;
    assert_eq!(starts(&log), 1);
    // Codex saw an EMPTY real directory while it built its DB.
    assert_eq!(initialize(&log)["sessions"], "empty-dir");
    assert!(log.iter().any(|line| line["event"] == "notification" && line["method"] == "initialized"));
    // It exited on stdin EOF (a clean shutdown).
    assert!(log.iter().any(|line| line["event"] == "exit"));
    // No staging leftovers.
    let mut names = fs::readdir(&homes.codex_home).await.unwrap();
    names.sort();
    assert_eq!(names, ["sessions", CODEX_STATE_DB_FILE]);
}

/// does nothing when the home is already seeded and linked
#[rt::test]
async fn does_nothing_when_already_seeded_and_linked() {
    let homes = setup();
    fs::write_file(&homes.db(), "").await.unwrap();
    fs::symlink(&homes.sessions_target, &homes.sessions()).await.unwrap();
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::None);
    assert!(homes.events().await.is_empty());
    homes.assert_linked().await;
}

/// only relinks (no Codex) when the DB is present but the link is missing or points elsewhere
#[rt::test]
async fn only_relinks_when_the_db_is_present() {
    let homes = setup();
    fs::write_file(&homes.db(), "").await.unwrap();
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::Linked);
    homes.assert_linked().await;

    let other = homes.root.join("elsewhere");
    fs::mkdir(&other, MkdirOptions::new()).await.unwrap();
    fs::unlink(&homes.sessions()).await.unwrap();
    fs::symlink(&other, &homes.sessions()).await.unwrap();
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::Linked);
    homes.assert_linked().await;

    // A crashed seed that left the empty real directory behind.
    fs::unlink(&homes.sessions()).await.unwrap();
    fs::mkdir(&homes.sessions(), MkdirOptions::new()).await.unwrap();
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::Linked);
    homes.assert_linked().await;
    assert!(homes.events().await.is_empty());
}

/// re-seeds a linked home whose state DB is missing (a Codex upgrade)
#[rt::test]
async fn reseeds_a_linked_home_whose_state_db_is_missing() {
    let homes = setup();
    fs::symlink(&homes.sessions_target, &homes.sessions()).await.unwrap();
    assert_eq!(seed_codex_home(homes.options(&[])).await.unwrap(), SeedCodexHomeResult::Seeded);
    homes.assert_linked().await;
    assert_eq!(initialize(&homes.events().await)["sessions"], "empty-dir");
    // The shared target was never touched.
    assert_eq!(fs::readdir(&homes.sessions_target).await.unwrap(), ["rollout-1.jsonl"]);
}

/// runs one Codex for concurrent calls on the same home
#[rt::test]
async fn runs_one_codex_for_concurrent_calls_on_the_same_home() {
    let homes = setup();
    let results = rt::promise::all((0..3).map(|_| seed_codex_home(homes.options(&[])))).await.unwrap();
    assert_eq!(results, [SeedCodexHomeResult::Seeded; 3]);
    assert_eq!(starts(&homes.events().await), 1);
    homes.assert_linked().await;
}

/// fails when Codex answers without creating the expected DB, leaving an empty sessions/ to retry
#[rt::test]
async fn fails_when_codex_answers_without_creating_the_expected_db() {
    let homes = setup();
    let error = seed_codex_home(homes.options(&[("FAKE_SEED_DB", "state_6.sqlite")])).await.unwrap_err();
    assert!(error.message().contains("state_5.sqlite was not created"), "{error}");
    assert!(fs::lstat(&homes.sessions()).await.unwrap().is_directory());
    assert!(fs::readdir(&homes.sessions()).await.unwrap().is_empty());
}

/// kills a Codex that never answers initialize and reports the deadline
#[rt::test]
async fn kills_a_codex_that_never_answers_initialize() {
    let homes = setup();
    let options = SeedCodexHomeOptions { timeout_ms: Some(300), ..homes.options(&[("FAKE_SEED_HANG", "1")]) };
    let error = seed_codex_home(options).await.unwrap_err();
    assert!(error.message().contains("timed out"), "{error}");
    // Under load the deadline can fire before the fake has even installed its handlers (no "exit" line then), so check the process
    // itself: every child that started must be gone once seeding has failed.
    homes.gone_children().await;
    assert!(fs::lstat(&homes.sessions()).await.unwrap().is_directory());
}

/// kills a Codex that does not exit on stdin EOF and still links
#[rt::test]
async fn kills_a_codex_that_does_not_exit_on_stdin_eof_and_still_links() {
    let homes = setup();
    let options = SeedCodexHomeOptions { exit_grace_ms: Some(100), ..homes.options(&[("FAKE_SEED_IGNORE_EOF", "1")]) };
    assert_eq!(seed_codex_home(options).await.unwrap(), SeedCodexHomeResult::Seeded);
    // Under load SIGKILL can end it before its SIGTERM handler has run (no "exit" line then).
    assert_eq!(homes.gone_children().await, 1);
    homes.assert_linked().await;
}

/// reports a binary that cannot be started
#[rt::test]
async fn reports_a_binary_that_cannot_be_started() {
    let homes = setup();
    let options = SeedCodexHomeOptions {
        codex_bin: homes.root.join("no-such-codex"),
        args: Some(vec!["app-server".into()]),
        ..homes.options(&[])
    };
    let error = seed_codex_home(options).await.unwrap_err();
    assert!(error.message().contains("Seeding"), "{error}");
}

/// refuses to replace a non-empty real sessions/ directory
#[rt::test]
async fn refuses_to_replace_a_non_empty_real_sessions_directory() {
    let homes = setup();
    fs::mkdir(&homes.sessions(), MkdirOptions::new()).await.unwrap();
    fs::write_file(&join(&[&homes.sessions(), "rollout-x.jsonl"]), "{}\n").await.unwrap();
    let error = seed_codex_home(homes.options(&[])).await.unwrap_err();
    assert!(error.message().contains("non-empty directory"), "{error}");
    assert_eq!(fs::readdir(&homes.sessions()).await.unwrap(), ["rollout-x.jsonl"]);
    assert!(homes.events().await.is_empty());
}
