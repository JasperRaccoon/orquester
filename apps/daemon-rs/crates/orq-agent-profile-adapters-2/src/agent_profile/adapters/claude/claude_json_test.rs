//! Port of apps/daemon/src/agent-profile/adapters/claude/claude-json.test.ts
use super::{ClaudeJsonUpdateOptions, update_claude_json_mcp_servers};
use lockfile::{Callback, LockFs, LockOptions, NodeFs, lock, testing::tick};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileBackupsOptions};
use orq_api_5::api_pkg::AgentProfileErrorCode;
use rt::fs::{self, Stats};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error, path};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

struct Scratch {
    _dir: TempDir,
    file: String,
    options: ClaudeJsonUpdateOptions,
}
async fn scratch() -> Scratch {
    let dir = temp_dir("orquester-claude-json-");
    let root = fs::realpath(&dir).await.unwrap();
    let backups = ProfileBackups::new(ProfileBackupsOptions { dir: path::join(&[&root, "backups"]), now: None });
    Scratch { _dir: dir, file: path::join(&[&root, ".claude.json"]), options: ClaudeJsonUpdateOptions::new(Rc::new(backups), "claude") }
}
impl Scratch {
    fn with_fs(&self, lock_fs: impl LockFs + 'static) -> ClaudeJsonUpdateOptions {
        ClaudeJsonUpdateOptions { lock_options: Some(LockOptions { fs: Some(Rc::new(lock_fs)), ..Default::default() }), ..self.options.clone() }
    }
    async fn text(&self) -> String {
        fs::read_file_to_string(&self.file).await.unwrap()
    }
    async fn json(&self) -> Value {
        json::parse(&self.text().await).unwrap()
    }
    async fn mode(&self) -> i64 {
        fs::stat(&self.file).await.unwrap().mode & 0o777
    }
    async fn assert_unlocked(&self) {
        assert_eq!(fs::stat(&format!("{}.lock", self.file)).await.unwrap_err().code(), Some("ENOENT"), "lock released");
    }
}

fn live_state() -> Value {
    json!({
        "numStartups": 41,
        "projects": { "/srv/app": { "allowedTools": [], "hasTrustDialogAccepted": true } },
        "mcpServers": { "centur": { "type": "stdio", "command": "/usr/bin/node", "args": ["index.js"], "env": { "CENTUR_PASSWORD": "placeholder" } } },
        "oauthAccount": { "emailAddress": "owner@example.com" },
        "cachedGrowthBookFeatures": { "a": 1 }
    })
}
fn jira() -> Value {
    json!({ "type": "stdio", "command": "node", "args": [], "env": {} })
}
fn pretty(value: &Value) -> String {
    format!("{}\n", json::stringify_pretty(value, 2))
}
fn code_of(error: &Error) -> AgentProfileErrorCode {
    error.downcast_ref::<AgentProfileError>().expect("an AgentProfileError").code
}

/// Counts failed attempts on the lock directory.
struct WatchedFs {
    refused: Rc<Cell<i64>>,
    refused_twice: Deferred<()>,
}
impl LockFs for WatchedFs {
    fn mkdir(&self, path: &str, done: Callback<()>) {
        let (refused, twice) = (self.refused.clone(), self.refused_twice.clone());
        NodeFs.mkdir(
            path,
            Box::new(move |made| {
                if made.as_ref().is_err_and(|error| error.code() == Some("EEXIST")) {
                    refused.set(refused.get() + 1);
                    if refused.get() == 2 {
                        twice.resolve(());
                    }
                }
                done(made);
            }),
        );
    }
}

/// a write waits while Claude holds the lock, then lands with every other key as it was
#[rt::test]
async fn a_write_waits_while_claude_holds_the_lock_then_lands_with_every_other_key_as_it_was() {
    let s = scratch().await;
    fs::write_file(&s.file, pretty(&live_state())).await.unwrap();
    fs::chmod(&s.file, 0o600).await.unwrap();

    // Claude's own lock: `<file>.lock`, taken the way Claude takes it.
    let held = LockOptions { lockfile_path: Some(format!("{}.lock", s.file)), realpath: Some(false), ..Default::default() };
    let held = lock(&s.file, held).await.unwrap();

    let refused_twice = Deferred::new();
    let options = s.with_fs(WatchedFs { refused: Rc::default(), refused_twice: refused_twice.clone() });
    let settled = Rc::new(Cell::new(false));
    let (file, done) = (s.file.clone(), settled.clone());
    let write = rt::spawn(async move {
        let add = |servers: &mut json::Map<String, Value>| {
            servers.insert("jira".to_owned(), jira());
            Ok("jira")
        };
        let written = update_claude_json_mcp_servers(&file, add, options).await;
        done.set(true);
        written
    });

    refused_twice.promise().await;
    assert!(!settled.get(), "the write is still waiting for the lock");
    assert_eq!(s.json().await, live_state(), "nothing written while the lock is held");

    // Claude writes something else while it holds the lock; our write must see it.
    let mut bumped = live_state();
    bumped["numStartups"] = 42.into();
    fs::write_file(&s.file, pretty(&bumped)).await.unwrap();
    held.release().await.unwrap();

    assert_eq!(write.await.unwrap(), "jira");
    let after = s.json().await;
    let keys = |value: &Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&after), keys(&live_state()), "key order kept");
    assert_eq!(after["numStartups"], 42, "re-read inside the lock");
    assert_eq!(after["projects"], live_state()["projects"]);
    assert_eq!(after["oauthAccount"], live_state()["oauthAccount"]);
    assert_eq!(keys(&after["mcpServers"]), ["centur", "jira"]);
    assert_eq!(s.mode().await, 0o600, "mode kept");
    assert!(s.text().await.ends_with("}\n"), "trailing newline kept");
    s.assert_unlocked().await;
}

/// an unchanged mutation writes nothing; a throw inside the lock writes nothing and releases
#[rt::test]
async fn an_unchanged_mutation_writes_nothing_a_throw_inside_the_lock_writes_nothing_and_releases() {
    let s = scratch().await;
    let text = json::stringify(&live_state());
    fs::write_file(&s.file, &text).await.unwrap();
    update_claude_json_mcp_servers(&s.file, |_| Ok(()), s.options.clone()).await.unwrap();
    assert_eq!(s.text().await, text);

    let thrown = |_: &mut json::Map<String, Value>| Err::<(), _>(Error::new("conflict found on the fresh copy"));
    let error = update_claude_json_mcp_servers(&s.file, thrown, s.options.clone()).await.unwrap_err();
    assert!(error.message().contains("conflict found"));
    assert_eq!(s.text().await, text);
    s.assert_unlocked().await;
}

/// the locked writer refuses malformed JSON without overwriting it or exposing secrets
#[rt::test]
async fn the_locked_writer_refuses_malformed_json_without_overwriting_it_or_exposing_secrets() {
    let s = scratch().await;
    let broken = r#"{"mcpServers":{"jira":{"env":{"JIRA_API_TOKEN":sk-LEAKED-PLACEHOLDER}}}}"#;
    fs::write_file(&s.file, broken).await.unwrap();
    let add = |servers: &mut json::Map<String, Value>| {
        servers.insert("x".to_owned(), json!({ "command": "x" }));
        Ok(())
    };
    let error = update_claude_json_mcp_servers(&s.file, add, s.options.clone()).await.unwrap_err();
    assert_eq!(code_of(&error), AgentProfileErrorCode::ConfigUnreadable);
    assert!(!error.message().contains("sk-LEAKED-PLACEHOLDER"));
    assert_eq!(s.text().await, broken);
    s.assert_unlocked().await;
}

/// The lock directory "disappears" (another process judged it stale and took it): the refresh timer stats it, and reports the lock
/// compromised.
struct TakenOverFs(Rc<Cell<bool>>);
impl LockFs for TakenOverFs {
    fn stat(&self, path: &str, done: Callback<Stats>) {
        if self.0.get() && path.ends_with(".lock") {
            done(Err(Error::new("gone").with_code("ENOENT")));
        } else {
            NodeFs.stat(path, done);
        }
    }
}

/// a lock taken over before the write is a conflict — never proper-lockfile's uncaught throw — and nothing is written
#[rt::test]
async fn a_lock_taken_over_before_the_write_is_a_conflict_and_nothing_is_written() {
    let s = scratch().await;
    let text = pretty(&live_state());
    fs::write_file(&s.file, &text).await.unwrap();
    let gone = Rc::new(Cell::new(false));
    let options = s.with_fs(TakenOverFs(gone.clone()));
    let add = move |servers: &mut json::Map<String, Value>| {
        servers.insert("jira".to_owned(), jira());
        gone.set(true);
        tick(10_000);
        Ok(())
    };
    let error = update_claude_json_mcp_servers(&s.file, add, options).await.unwrap_err();
    assert_eq!(code_of(&error), AgentProfileErrorCode::ProfileConflict);
    assert_eq!(s.text().await, text);
}

/// a missing file is created 0600 holding only mcpServers
#[rt::test]
async fn a_missing_file_is_created_0600_holding_only_mcp_servers() {
    let s = scratch().await;
    let add = |servers: &mut json::Map<String, Value>| {
        servers.insert("a".to_owned(), json!({ "command": "a" }));
        Ok(())
    };
    update_claude_json_mcp_servers(&s.file, add, s.options.clone()).await.unwrap();
    assert_eq!(s.json().await, json!({ "mcpServers": { "a": { "command": "a" } } }));
    assert_eq!(s.mode().await, 0o600);
}
