//! Port of apps/daemon/src/agent-profile/infra/stash.test.ts
use super::{ProfileStash, ProfileStashOptions, StashOriginal};
use orq_agent_profile_infra_1::agent_profile::adapters::types::ProfileLogger;
use orq_agent_profile_infra_1::agent_profile::infra::tree::{PathKind, path_kind};
use orq_api_5::api_pkg::agent_profile::ProfileItemKind::{Command, Hook, Skill};
use rt::date::Date;
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Value};
use rt::path;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl ProfileLogger for Warnings {
    fn info(&self, _message: &str) {}
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

struct Scratch {
    _dir: TempDir,
    root: String,
    stash: ProfileStash,
    warnings: Rc<Warnings>,
}
impl Scratch {
    async fn new() -> Self {
        Self::with_stash_dir(None).await
    }
    async fn with_stash_dir(stash_dir: Option<String>) -> Self {
        let dir = temp_dir("orquester-profile-stash-");
        let root = fs::realpath(&dir).await.unwrap();
        let warnings = Rc::<Warnings>::default();
        let stash = ProfileStash::new(ProfileStashOptions {
            dir: stash_dir.unwrap_or_else(|| path::join(&[&root, "stash"])),
            now: Some(Rc::new(|| Date::parse("2026-09-28T12:00:00.000Z"))),
            logger: Some(warnings.clone()),
        });
        Self { _dir: dir, root, stash, warnings }
    }
    fn join(&self, relative: &str) -> String {
        path::join(&[&self.root, relative])
    }
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn put(path: &str, data: impl AsRef<[u8]>) {
    fs::write_file(path, data).await.unwrap();
}
async fn mkdir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).await.unwrap();
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
async fn kind_of(path: &str) -> Option<PathKind> {
    path_kind(path).await.unwrap()
}

/// a stashed file moves out and restores byte for byte, mode and all
#[rt::test]
async fn a_stashed_file_moves_out_and_restores_byte_for_byte_mode_and_all() {
    let s = Scratch::new().await;
    let file = s.join("home/.claude/commands/git/pr.md");
    mkdir(&s.join("home/.claude/commands/git")).await;
    let bytes = "---\ndescription: PR\n---\r\nbodyé\n".as_bytes();
    put(&file, bytes).await;
    fs::chmod(&file, 0o640).await.unwrap();

    let meta = json!({ "description": "PR" }).as_object().cloned();
    let entry = s.stash.stash_path("claude", Command, "command:git/pr", "git/pr", &file, meta).await.unwrap();
    assert_eq!(kind_of(&file).await, None, "moved out");
    assert_eq!(fs::read_file(entry.payload_path.as_ref().unwrap()).await.unwrap(), bytes);

    let manifest_path = path::join(&[&entry.dir, "manifest.json"]);
    let expected = json!({
        "version": 1,
        "agent": "claude",
        "kind": "command",
        "id": "command:git/pr",
        "name": "git/pr",
        "stashedAt": "2026-09-28T12:00:00.000Z",
        "original": { "type": "path", "path": file },
        "meta": { "description": "PR" }
    });
    let text = read(&manifest_path).await;
    assert_eq!(json::parse(&text).unwrap(), expected);
    assert_eq!(text, format!("{}\n", json::stringify_pretty(&expected, 2)), "the keys in TS's order");
    assert_eq!(mode(&manifest_path).await, 0o600);
    assert_eq!(mode(&entry.dir).await, 0o700);

    let listed = s.stash.list("claude").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "command:git/pr");
    assert_eq!(listed[0].payload_path, entry.payload_path);

    assert_eq!(s.stash.restore_path("claude", Command, "command:git/pr").await.unwrap(), file);
    assert_eq!(fs::read_file(&file).await.unwrap(), bytes);
    assert_eq!(mode(&file).await, 0o640);
    assert_eq!(kind_of(&entry.dir).await, None, "the entry is gone");
    assert_eq!(s.stash.list("claude").await.unwrap(), []);
}

/// a stashed directory (with an inner symlink) and a stashed symlink restore intact
#[rt::test]
async fn a_stashed_directory_with_an_inner_symlink_and_a_stashed_symlink_restore_intact() {
    let s = Scratch::new().await;
    let skill = s.join("skills/review");
    mkdir(&s.join("skills/review/refs")).await;
    put(&s.join("skills/review/SKILL.md"), "s").await;
    fs::symlink("../SKILL.md", &s.join("skills/review/refs/up")).await.unwrap();
    s.stash.stash_path("opencode", Skill, "skill:review", "review", &skill, None).await.unwrap();
    assert_eq!(kind_of(&skill).await, None);
    s.stash.restore_path("opencode", Skill, "skill:review").await.unwrap();
    assert_eq!(read(&s.join("skills/review/SKILL.md")).await, "s");
    assert_eq!(fs::readlink(&s.join("skills/review/refs/up")).await.unwrap(), "../SKILL.md");

    let shared = s.join("shared");
    mkdir(&shared).await;
    let link = s.join("skills/linked");
    fs::symlink(&shared, &link).await.unwrap();
    let entry = s.stash.stash_path("opencode", Skill, "skill:linked", "linked", &link, None).await.unwrap();
    assert_eq!(kind_of(&entry.payload_path.unwrap()).await, Some(PathKind::Symlink), "the link moved, not its target");
    assert_eq!(kind_of(&shared).await, Some(PathKind::Dir));
    s.stash.restore_path("opencode", Skill, "skill:linked").await.unwrap();
    assert_eq!(fs::readlink(&link).await.unwrap(), shared);
}

/// restore refuses with STASH_CONFLICT when the original path is taken, and keeps the entry
#[rt::test]
async fn restore_refuses_with_stash_conflict_when_the_original_path_is_taken_and_keeps_the_entry() {
    let s = Scratch::new().await;
    let file = s.join("cmd.md");
    put(&file, "original").await;
    s.stash.stash_path("claude", Command, "command:cmd", "cmd", &file, None).await.unwrap();
    put(&file, "someone else").await;

    let error = s.stash.restore_path("claude", Command, "command:cmd").await.unwrap_err();
    assert_eq!(error.code(), Some("STASH_CONFLICT"));
    assert_eq!(read(&file).await, "someone else");
    let entry = s.stash.get("claude", Command, "command:cmd").await.unwrap().unwrap();
    assert_eq!(read(&entry.payload_path.unwrap()).await, "original");

    let error = s.stash.restore_path("claude", Command, "command:nope").await.unwrap_err();
    assert_eq!(error.code(), Some("ITEM_NOT_FOUND"));
}

/// stashing an id that is already stashed is refused; remove() then re-stash replaces it
#[rt::test]
async fn stashing_an_id_that_is_already_stashed_is_refused_remove_then_restash_replaces_it() {
    let s = Scratch::new().await;
    let file = s.join("cmd.md");
    put(&file, "first").await;
    s.stash.stash_path("claude", Command, "command:cmd", "cmd", &file, None).await.unwrap();
    put(&file, "second").await;
    let error = s.stash.stash_path("claude", Command, "command:cmd", "cmd", &file, None).await.unwrap_err();
    assert_eq!(error.code(), Some("PROFILE_CONFLICT"));
    assert_eq!(read(&file).await, "second", "the refused item stays where it was");

    assert!(s.stash.remove("claude", Command, "command:cmd").await.unwrap());
    assert!(!s.stash.remove("claude", Command, "command:cmd").await.unwrap());
    let entry = s.stash.stash_path("claude", Command, "command:cmd", "cmd", &file, None).await.unwrap();
    assert_eq!(read(&entry.payload_path.unwrap()).await, "second");

    let error = s.stash.stash_path("claude", Command, "command:x", "x", &s.join("missing.md"), None).await.unwrap_err();
    assert_eq!(error.code(), Some("ITEM_NOT_FOUND"));
}

/// list is sorted, per agent, and skips broken entries with a warning
#[rt::test]
async fn list_is_sorted_per_agent_and_skips_broken_entries_with_a_warning() {
    let s = Scratch::new().await;
    for name in ["zeta", "alpha"] {
        let file = s.join(&format!("{name}.md"));
        put(&file, name).await;
        s.stash.stash_path("grok", Command, &format!("command:{name}"), name, &file, None).await.unwrap();
    }
    for agent in ["grok", "claude"] {
        s.stash.stash_fragment(agent, Hook, "hook:Stop:0123456789abcdef", "stop", json!({ "command": "x" }), None).await.unwrap();
    }

    // Broken: bad JSON, a foreign manifest, a path entry without payload, an unknown kind dir.
    let commands = |relative: &str| s.join(&format!("stash/grok/command/{relative}"));
    let manifest = |agent: &str, name: &str| -> Value {
        json!({ "version": 1, "agent": agent, "kind": "command", "id": name, "name": name, "stashedAt": "x", "original": { "type": "path", "path": "/x" } })
    };
    mkdir(&commands("bad-json")).await;
    put(&commands("bad-json/manifest.json"), r#"{"original":{"env":{"TOKEN":sekret}}}"#).await;
    mkdir(&commands("foreign")).await;
    put(&commands("foreign/manifest.json"), json::stringify(&manifest("claude", "c"))).await;
    put(&commands("foreign/payload"), "another agent's command").await;
    mkdir(&commands("no-payload")).await;
    put(&commands("no-payload/manifest.json"), json::stringify(&manifest("grok", "c2"))).await;
    mkdir(&s.join("stash/grok/weird-kind")).await;
    mkdir(&commands(".in-progress")).await;

    let listed = s.stash.list("grok").await.unwrap();
    let names: Vec<String> = listed.iter().map(|entry| format!("{}:{}", entry.kind, entry.name)).collect();
    assert_eq!(names, ["command:alpha", "command:zeta", "hook:stop"]);
    let warnings = s.warnings.0.borrow().clone();
    assert_eq!(warnings.len(), 4, "{}", warnings.join("\n"));
    assert!(!warnings.join("\n").contains("sekret"));
    assert_eq!(s.stash.list("opencode").await.unwrap(), []);
}

/// a leftover entry that is not usable is replaced instead of blocking the id
#[rt::test]
async fn a_leftover_entry_that_is_not_usable_is_replaced_instead_of_blocking_the_id() {
    let s = Scratch::new().await;
    let left = s.stash.stash_fragment("claude", Command, "command:cmd", "cmd", json!({}), None).await.unwrap();
    put(&path::join(&[&left.dir, "manifest.json"]), "{half-written").await;
    let file = s.join("cmd.md");
    put(&file, "x").await;
    let entry = s.stash.stash_path("claude", Command, "command:cmd", "cmd", &file, None).await.unwrap();
    assert_eq!(read(&entry.payload_path.unwrap()).await, "x");
}

/// long item ids round trip and unsafe stash owners are refused
#[rt::test]
async fn long_item_ids_round_trip_and_unsafe_stash_owners_are_refused() {
    let s = Scratch::new().await;
    let long = format!("hook:Stop:{}", "x".repeat(1000));
    s.stash.stash_fragment("claude", Hook, &long, "stop", json!({ "command": "echo hi" }), None).await.unwrap();
    let entry = s.stash.get("claude", Hook, &long).await.unwrap().unwrap();
    assert_eq!(entry.original, StashOriginal::Fragment { data: json!({ "command": "echo hi" }) });
    let error = s.stash.stash_fragment("../outside", Hook, &long, "stop", json!({}), None).await.unwrap_err();
    assert_eq!(error.code(), Some("INVALID_NAME"));
}

/// Removes the directory it names when dropped.
struct Removed(String);
impl Drop for Removed {
    fn drop(&mut self) {
        let _ = fs::sync::rm(&self.0, fs::RmOptions::RECURSIVE_FORCE);
    }
}

/// stash and restore across filesystems copy, fsync and remove
#[rt::test]
async fn stash_and_restore_across_filesystems_copy_fsync_and_remove() {
    // As in TS, nothing to check on a host without a second filesystem at /dev/shm.
    let Ok(other) = fs::mkdtemp("/dev/shm/orquester-profile-stash-").await else { return };
    let other = Removed(other);
    let s = Scratch::with_stash_dir(Some(path::join(&[&other.0, "stash"]))).await;
    if fs::stat(&s.root).await.unwrap().dev == fs::stat(&other.0).await.unwrap().dev {
        return;
    }
    let skill = s.join("skills/x");
    let document = s.join("skills/x/SKILL.md");
    mkdir(&skill).await;
    put(&document, "cross").await;
    fs::chmod(&document, 0o600).await.unwrap();
    fs::symlink("SKILL.md", &s.join("skills/x/alias")).await.unwrap();
    let entry = s.stash.stash_path("claude", Skill, "skill:x", "x", &skill, None).await.unwrap();
    assert_eq!(kind_of(&skill).await, None);
    assert_eq!(read(&path::join(&[&entry.payload_path.unwrap(), "SKILL.md"])).await, "cross");
    s.stash.restore_path("claude", Skill, "skill:x").await.unwrap();
    assert_eq!(read(&document).await, "cross");
    assert_eq!(mode(&document).await, 0o600);
    assert_eq!(fs::readlink(&s.join("skills/x/alias")).await.unwrap(), "SKILL.md");
    assert_eq!(fs::readdir(&path::join(&[&other.0, "stash", "claude", "skill"])).await.unwrap(), Vec::<String>::new());
}
