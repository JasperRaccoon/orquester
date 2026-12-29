use super::*;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

/// The listers read the daemon user's REAL history dirs by default, so every test pins the three system homes at empty scratch dirs first.
fn scratch() -> TempDir {
    let root = temp_dir("orquester-conversations-");
    env::set("CLAUDE_CONFIG_DIR", root.join("system-claude"));
    env::set("CODEX_HOME", root.join("system-codex"));
    env::set("GROK_HOME", root.join("system-grok"));
    root
}

/// A minimal claude transcript: one user line is all `claude_title` needs. It lands in `dir_name`, the dir the CLI names after
/// `project_path`: every UTF-16 unit outside [A-Za-z0-9] becomes "-".
fn write_claude_transcript(root: &TempDir, home: &str, project_path: &str, id: &str, text: &str, dir_name: &str) {
    let line = json!({ "type": "user", "cwd": project_path, "timestamp": "2026-01-01T00:00:00.000Z", "message": { "content": text } });
    root.write(&format!("{home}/projects/{dir_name}/{id}.jsonl"), format!("{line}\n"));
}
fn dir_name(project_path: &str) -> String {
    rt::re!(r"[^a-zA-Z0-9]", "g").replace(project_path, "-")
}

fn ids(rows: &[AgentConversationSummary]) -> Vec<&str> {
    rows.iter().map(|row| row.id.as_str()).collect()
}
fn owner(row: &AgentConversationSummary) -> (Option<&str>, Option<&str>) {
    (row.home.map(AgentConversationHome::as_str), row.account_id.as_deref())
}
fn options(root: &TempDir, account_ids: &[&str]) -> AgentConversationOptions {
    AgentConversationOptions { daemon_dir: root.join("daemon"), account_ids: account_ids.iter().map(|id| (*id).to_owned()).collect() }
}

/// "claude history is read from the dir the CLI names after the project path"
#[rt::test]
async fn claude_history_is_read_from_the_dir_the_cli_names() {
    let root = scratch();
    // The first two are the dirs the CLI really wrote for these projects on a deployed host; the third is hand-derived.
    let cases = [
        ("vas", "/var/lib/orquester/workspaces/BITBUCKET/VAS SAAS", "-var-lib-orquester-workspaces-BITBUCKET-VAS-SAAS"),
        ("waymur", "/var/lib/orquester/workspaces/MARIA YEREMKO/WAYMUR WEB", "-var-lib-orquester-workspaces-MARIA-YEREMKO-WAYMUR-WEB"),
        ("punct", "/home/dev/my.app_v2 (copia)/ñandú", "-home-dev-my-app-v2--copia---and-"),
    ];
    for (id, project_path, dir_name) in cases {
        write_claude_transcript(&root, "system-claude", project_path, id, "hola", dir_name);
    }

    for (id, project_path, _) in cases {
        let rows = list_agent_conversations(project_path, options(&root, &[])).await;
        assert_eq!(ids(&rows), [id], "{project_path}");
    }
}

/// "a transcript line that holds U+2028 or U+2029 is one line"
#[rt::test]
async fn a_transcript_line_that_holds_a_line_separator_is_one_line() {
    let root = scratch();
    write_claude_transcript(&root, "system-claude", "/w/p", "mine", "first\u{2028}second\u{2029}third", &dir_name("/w/p"));
    let rows = list_agent_conversations("/w/p", options(&root, &[])).await;
    assert_eq!(rows.iter().map(|row| row.title.as_str()).collect::<Vec<_>>(), ["first second third"]);
}

/// "a claude dir name over 200 chars is matched by its prefix and the transcript's cwd"
#[rt::test]
async fn a_long_claude_dir_name_is_matched_by_its_prefix_and_cwd() {
    let root = scratch();
    let project_path = format!("/var/lib/orquester/workspaces/acme/{}", "x".repeat(200));
    let other_path = format!("{project_path}-other");
    // Past 200 chars the CLI keeps the first 200 (`-var-lib-orquester-workspaces-acme-` is 35 of them) and appends "-<hash of the path>":
    // Bun's hash in the compiled CLI, so no reader can recompute it. Both paths share the prefix.
    let prefix = format!("-var-lib-orquester-workspaces-acme-{}", "x".repeat(165));
    write_claude_transcript(&root, "system-claude", &project_path, "mine", "hola", &format!("{prefix}-1dz4k7q"));
    write_claude_transcript(&root, "system-claude", &other_path, "theirs", "hola", &format!("{prefix}-9w0e2rb"));
    // Mirrored from a box, whose CLI recorded its own spelling of the path.
    let windows_path = format!("C:\\orq{}", project_path.replace('/', "\\"));
    write_claude_transcript(&root, "system-claude", &windows_path, "windows", "hola", &format!("{prefix}-4c8m1zt"));
    write_claude_transcript(&root, "system-claude", &format!("/private{project_path}"), "macos", "hola", &format!("{prefix}-6h3v9sa"));

    let rows = list_agent_conversations(&project_path, options(&root, &[])).await;
    let mut listed = ids(&rows);
    listed.sort_unstable();
    assert_eq!(listed, ["macos", "mine", "windows"]);
}

/// "every conversation is attributed to the home it was read from"
#[rt::test]
async fn every_conversation_is_attributed_to_the_home_it_was_read_from() {
    let root = scratch();
    let project_path = root.join("workspaces/acme/site");
    let dir = dir_name(&project_path);
    sync::mkdir(&project_path, rt::fs::MkdirOptions::RECURSIVE).unwrap();

    write_claude_transcript(&root, "system-claude", &project_path, "sys-1", "from the system home", &dir);
    write_claude_transcript(&root, "daemon/agent-accounts/claude/acc1f2e3/home", &project_path, "acct-1", "from a managed account", &dir);
    // The retired model proxy's launcher homes stay on disk until removed by hand; nothing can relaunch under them, so they are not scanned.
    write_claude_transcript(&root, "daemon/cliproxy/claude-home-claudemix", &project_path, "proxy-1", "from a retired proxy launcher", &dir);

    let rows = list_agent_conversations(&project_path, options(&root, &["acc1f2e3"])).await;
    let mut by_id: Vec<_> = rows.iter().map(|row| (row.id.as_str(), owner(row))).collect();
    by_id.sort_unstable();
    // The daemon's own HOME: nothing to relaunch under, so no account id. A managed home carries the account id a relaunch needs.
    assert_eq!(by_id, [("acct-1", (Some("account"), Some("acc1f2e3"))), ("sys-1", (Some("system"), None))]);
}

/// "a codex account home is attributed, and unrelated projects are ignored"
#[rt::test]
async fn a_codex_account_home_is_attributed_and_unrelated_projects_are_ignored() {
    let root = scratch();
    let (project_path, other_path) = (root.join("workspaces/acme/api"), root.join("workspaces/acme/other"));
    let day = "daemon/agent-accounts/codex/accbeef/home/sessions/2026/01/02";
    let meta = |cwd: &str, id: &str| format!("{}\n", json!({ "type": "session_meta", "payload": { "cwd": cwd, "session_id": id } }));
    root.write(&format!("{day}/rollout-2026-01-02T03-04-05-mine.jsonl"), meta(&project_path, "codex-mine"));
    root.write(&format!("{day}/rollout-2026-01-02T03-04-06-other.jsonl"), meta(&other_path, "codex-other"));

    let rows = list_agent_conversations(&project_path, options(&root, &["accbeef"])).await;
    let seen: Vec<_> = rows.iter().map(|row| (row.id.as_str(), row.agent_ref_id.as_str(), owner(row))).collect();
    assert_eq!(seen, [("codex-mine", "codex", (Some("account"), Some("accbeef")))]);
}

/// "a home left behind by a deleted account is not scanned"
#[rt::test]
async fn a_home_left_behind_by_a_deleted_account_is_not_scanned() {
    let root = scratch();
    let project_path = root.join("workspaces/acme/orphans");
    let dir = dir_name(&project_path);
    write_claude_transcript(&root, "daemon/agent-accounts/claude/acclive/home", &project_path, "live-1", "from a registered account", &dir);
    write_claude_transcript(&root, "daemon/agent-accounts/claude/accgone/home", &project_path, "gone-1", "from an account that was deleted", &dir);

    let rows = list_agent_conversations(&project_path, options(&root, &["acclive"])).await;
    assert_eq!(ids(&rows), ["live-1"]);
}

/// "grok rows a managed home reaches through its sessions symlink are listed once, under the system home"
///
/// How a managed Grok account is seeded on a deployed host: its `sessions` is a symlink to the system home's, so every conversation it
/// writes lands in the SYSTEM history dir. The row says so, and carries no account id.
#[rt::test]
async fn grok_rows_reached_through_a_sessions_symlink_are_listed_once() {
    const ID: &str = "01a0f691-f54d-7292-9691-173b2865837d";
    let root = scratch();
    let project_path = root.join("workspaces/acme/docs");
    let encoded = rt::uri::encode_uri_component(&project_path);
    let summary = json!({ "info": { "id": ID }, "generated_title": "Review docs for bugs", "last_active_at": "2026-10-01T09:05:00.123456789Z" });
    root.write(&format!("system-grok/sessions/{encoded}/{ID}/summary.json"), summary.to_string());
    let account_home = root.join("daemon/agent-accounts/grok/accg1/home");
    sync::mkdir(&account_home, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(&root.join("system-grok/sessions"), &join(&[&account_home, "sessions"])).unwrap();

    let rows = list_agent_conversations(&project_path, options(&root, &["accg1"])).await;
    let seen: Vec<_> = rows.iter().map(|row| (row.id.as_str(), row.agent_ref_id.as_str(), row.title.as_str(), owner(row))).collect();
    assert_eq!(seen, [(ID, "grok", "Review docs for bugs", (Some("system"), None))]);
}

/// "codex rows an Agent Profile home writes through its sessions link are listed once, under the system home"
///
/// A prepared profile CODEX_HOME links `sessions` to the account home's, which links to the system one: its rollouts land in the shared
/// dir, and the prepared home itself is never a root of its own.
#[rt::test]
async fn codex_rows_of_an_agent_profile_home_are_listed_once() {
    let root = scratch();
    let project_path = root.join("workspaces/acme/api");
    let system_sessions = root.join("system-codex/sessions");
    let account_home = root.join("daemon/agent-accounts/codex/acc1/home");
    let profile_home = root.join("daemon/session-profiles/prepared/editor/codex/acc1/v-1");
    for dir in [&system_sessions, &account_home, &profile_home] {
        sync::mkdir(dir, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    }
    sync::symlink(&system_sessions, &join(&[&account_home, "sessions"])).unwrap();
    sync::symlink(&join(&[&account_home, "sessions"]), &join(&[&profile_home, "sessions"])).unwrap();
    let meta = json!({ "type": "session_meta", "payload": { "cwd": project_path, "session_id": "codex-profile" } });
    let day = "daemon/session-profiles/prepared/editor/codex/acc1/v-1/sessions/2026/10/18";
    root.write(&format!("{day}/rollout-2026-10-18T03-04-05-profile.jsonl"), format!("{meta}\n"));

    let rows = list_agent_conversations(&project_path, options(&root, &["acc1"])).await;
    let seen: Vec<_> = rows.iter().map(|row| (row.id.as_str(), row.agent_ref_id.as_str(), owner(row))).collect();
    assert_eq!(seen, [("codex-profile", "codex", (Some("system"), None))]);
}
