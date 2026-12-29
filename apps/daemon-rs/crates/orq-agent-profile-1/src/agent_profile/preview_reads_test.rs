//! The part of apps/daemon/src/agent-profile/preview-reads.test.ts that reads this crate's modules only; the rest is in
//! `orq-agent-profile-2`, with the service.
use super::*;
use crate::agent_profile::import::{ImportTarget, ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PortableItem, ProfileLogger};
use orq_api_5::api_pkg::agent_profile::{AgentProfileAgentId, ProfileDocumentKind, ProfileImportSource};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::rc::Rc;

fn rows(files: &[ProfilePreviewFile]) -> Vec<(&str, &str, Option<&str>)> {
    files.iter().map(|file| (file.path.as_str(), file.flag.map_or("", |flag| flag.as_str()), file.text.as_deref())).collect()
}

fn link(target: &str, path: &str) {
    sync::mkdir(&rt::path::dirname(path), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(target, path).unwrap();
}

/// readPreviewTree: text in full, executables and binaries flagged with hashes, symlinks listed not followed, .git skipped
#[rt::test]
async fn read_preview_tree_flags_and_hashes() {
    let root = temp_dir("orq-preview-reads-");
    root.write("skill/SKILL.md", "---\nname: x\n---\nbody");
    root.write("skill/scripts/run.sh", "#!/bin/sh\necho hi\n");
    sync::chmod(&root.write("skill/scripts/plain.txt", "plain"), 0o755).unwrap();
    let elf = [0x7f, 0x45, 0x4c, 0x46, 0, 1, 2];
    root.write("skill/bin/tool", elf);
    root.write("skill/data.bin", [0xff, 0xfe, 0x00, 0x01]);
    root.write("skill/bom.txt", "\u{feff}bom");
    let outside = root.write("outside.txt", "secret elsewhere");
    link(&outside, &root.join("skill/link"));
    root.write("skill/.git/HEAD", "ref: refs/heads/main\n");
    let tree = read_preview_tree(&root.join("skill")).await.unwrap();
    assert!(tree.complete);
    assert_eq!(
        rows(&tree.files),
        [
            ("bin/tool", "executable", None),
            ("bom.txt", "", Some("bom")),
            ("data.bin", "binary", None),
            ("link", "symlink", None),
            ("scripts/plain.txt", "executable", Some("plain")),
            ("scripts/run.sh", "executable", Some("#!/bin/sh\necho hi\n")),
            ("SKILL.md", "", Some("---\nname: x\n---\nbody")),
        ]
    );
    let file = |path: &str| tree.files.iter().find(|file| file.path == path).unwrap();
    assert_eq!(file("bin/tool").sha256, sha256_hex(elf));
    assert_eq!(file("bom.txt").size, 6);
    assert_eq!(file("link").target.as_deref(), Some(outside.as_str()));
    let command = read_preview_tree(&root.join("skill/SKILL.md")).await.unwrap();
    assert_eq!(rows(&command.files), [("SKILL.md", "", Some("---\nname: x\n---\nbody"))]);
}

/// readPreviewTree: past the byte cap the tree is incomplete, never cut silently
#[rt::test]
async fn read_preview_tree_past_the_cap_is_incomplete() {
    let root = temp_dir("orq-preview-reads-");
    root.write("big/a.txt", "x".repeat(2 * 1024 * 1024 + 10));
    assert!(!read_preview_tree(&root.join("big")).await.unwrap().complete);
}

/// readPreviewTree: a binary larger than the text cap is listed with its hash and leaves the text its room
#[rt::test]
async fn read_preview_tree_lists_a_large_binary() {
    let root = temp_dir("orq-preview-reads-");
    let image = vec![0xff; 3 * 1024 * 1024];
    root.write("p/assets/logo.png", &image);
    root.write("p/z.txt", "text");
    let tree = read_preview_tree(&root.join("p")).await.unwrap();
    assert!(tree.complete);
    assert_eq!(rows(&tree.files), [("assets/logo.png", "binary", None), ("z.txt", "", Some("text"))]);
    assert_eq!((tree.files[0].size, tree.files[0].sha256.as_str()), (3 * 1024 * 1024, sha256_hex(&image).as_str()));
}

/// readGitCommit: a symbolic HEAD through loose and packed refs, a detached HEAD, a worktree's .git file; null elsewhere
#[rt::test]
async fn read_git_commit_layouts() {
    let root = temp_dir("orq-preview-reads-");
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    root.write("loose/.git/HEAD", "ref: refs/heads/main\n");
    root.write("loose/.git/refs/heads/main", format!("{a}\n"));
    root.write("packed/.git/HEAD", "ref: refs/heads/main\n");
    root.write("packed/.git/packed-refs", format!("# pack-refs with: peeled\n{b} refs/heads/main\n"));
    root.write("detached/.git/HEAD", format!("{b}\n"));
    root.write("wt/.git", format!("gitdir: {}\n", root.join("loose/.git")));
    // A linked worktree: its own HEAD, the refs in the common directory.
    root.write("linked/.git", "gitdir: ../loose/.git/worktrees/linked\n");
    root.write("loose/.git/worktrees/linked/HEAD", "ref: refs/heads/main\n");
    root.write("loose/.git/worktrees/linked/commondir", "../..\n");
    for (dir, commit) in [("loose", Some(&a)), ("packed", Some(&b)), ("detached", Some(&b)), ("wt", Some(&a)), ("linked", Some(&a)), ("nothing", None)] {
        assert_eq!(read_git_commit(&root.join(dir)).await.as_ref(), commit, "{dir}");
    }
}

/// pluginProvidesOf: hooks and MCP servers a manifest declares by path (one, or a list) count too
#[rt::test]
async fn plugin_provides_of_declared_paths() {
    let root = temp_dir("orq-preview-reads-");
    let put = |path: &str, value: Value| root.write(path, rt::json::stringify(&value));
    let servers = json!(["./config/servers.json", "${CLAUDE_PLUGIN_ROOT}/more.json"]);
    put(".claude-plugin/plugin.json", json!({ "name": "p", "hooks": "./config/hooks.json", "mcpServers": servers }));
    let hook = |event: &str, command: &str| json!({ "hooks": { event: [{ "hooks": [{ "type": "command", "command": command }] }] } });
    put("config/hooks.json", hook("SessionStart", "echo start"));
    put("config/servers.json", json!({ "mcpServers": { "a": { "command": "a-server" } } }));
    put("more.json", json!({ "b": { "url": "https://b.example/mcp" } }));
    put("hooks/hooks.json", hook("Stop", "echo stop"));
    let provides = plugin_provides_of(&read_preview_tree(root.path()).await.unwrap(), None);
    let hooks: Vec<String> = provides.hooks.iter().map(|hook| format!("{}:{}", hook.event, hook.command)).collect();
    assert_eq!(hooks, ["Stop:echo stop", "SessionStart:echo start"]);
    assert_eq!(provides.mcp_servers.iter().map(|server| server.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
}

/// pluginProvidesOf: what each of several manifests declares is listed, every definition of one server name too
#[rt::test]
async fn plugin_provides_of_several_manifests() {
    let root = temp_dir("orq-preview-reads-");
    let put = |path: &str, value: Value| root.write(path, rt::json::stringify(&value));
    let groups = json!([{ "hooks": [{ "type": "command", "command": "./stop.sh" }] }]);
    put(".claude-plugin/plugin.json", json!({ "name": "p", "hooks": { "Stop": groups }, "mcpServers": { "a": { "command": "one" } } }));
    put(".codex-plugin/plugin.json", json!({ "name": "p", "hooks": { "Stop": groups }, "mcpServers": { "a": { "command": "two" } } }));
    put(".grok-plugin/plugin.json", json!({ "name": "p", "hooks": [{ "Start": groups }] }));
    let provides = plugin_provides_of(&read_preview_tree(root.path()).await.unwrap(), None);
    let hook = |event: &str| ProfilePluginHook { event: event.to_owned(), matcher: None, command: "./stop.sh".to_owned() };
    assert_eq!(provides.hooks, [hook("Stop"), hook("Start")]);
    let servers: Vec<_> = provides.mcp_servers.iter().map(|server| (server.name.as_str(), server.command.as_deref())).collect();
    assert_eq!(servers, [("a", Some("one")), ("a", Some("two"))]);
}

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// A store whose clone writes `files`, and which already has `existing`.
fn store(root: &TempDir, existing: &'static [&'static str], files: &'static [(&'static str, &'static str)]) -> Rc<ProfileImportStore> {
    let existing = Rc::new(move |_| -> rt::LocalBoxFuture<'static, _> {
        Box::pin(async move { Ok(existing.iter().map(|&key| key.to_owned()).collect()) })
    });
    ProfileImportStore::new(ProfileImportStoreOptions {
        clone: Some(Rc::new(move |_, _, dest, _| {
            Box::pin(async move {
                for (path, text) in files {
                    let path = join(&[&dest, path]);
                    rt::fs::mkdir(&rt::path::dirname(&path), rt::fs::MkdirOptions::RECURSIVE).await?;
                    rt::fs::write_file(&path, text).await?;
                }
                Ok(())
            })
        })),
        ..ProfileImportStoreOptions::new(root.join("imports"), existing, Rc::new(Quiet))
    })
}

/// ProfileImportStore.inspect: an open scan's source and every candidate in full; a taken scan is gone
#[rt::test]
async fn inspect_answers_an_open_scan_in_full() {
    use AgentProfileAgentId::{Claude, Codex};
    let root = temp_dir("orq-preview-reads-");
    let files = &[
        ("skills/alpha/SKILL.md", "---\nname: alpha\ndescription: A\n---\nalpha body"),
        ("skills/alpha/run.sh", "#!/bin/sh\n"),
        ("skills/beta/SKILL.md", "---\nname: beta\ndescription: B\n---\nbeta body"),
        (".git/HEAD", "cccccccccccccccccccccccccccccccccccccccc\n"),
    ];
    let store = store(&root, &["skill:beta"], files);
    let scan = store.scan_git(Claude, "https://git.example/acme/skills.git").await.unwrap();
    let detail = store.inspect(Claude, &scan.import_id).await.unwrap();
    let url = "https://git.example/acme/skills.git".to_owned();
    assert_eq!(detail.source, ProfileImportSource::Git { url, ref_: None, commit: Some("c".repeat(40)) });
    let candidate = |name: &str| detail.candidates.iter().find(|candidate| candidate.name == name).unwrap();
    let alpha = candidate("alpha");
    assert_eq!(
        rows(&alpha.tree.files),
        [("run.sh", "executable", Some("#!/bin/sh\n")), ("SKILL.md", "", Some("---\nname: alpha\ndescription: A\n---\nalpha body"))]
    );
    assert_eq!((alpha.exists, candidate("beta").exists), (false, true));
    let gone = |result: rt::Result<_>| assert!(result.unwrap_err().message().contains("expired or does not exist"));
    gone(store.inspect(Codex, &scan.import_id).await);
    store.take(Claude, &scan.import_id, std::slice::from_ref(&alpha.r#ref)).await.unwrap().release().await;
    gone(store.inspect(Claude, &scan.import_id).await);
}

/// ProfileImportStore.inspect shows picks as they will be imported: frontmatter mapped, a Codex command made a skill
#[rt::test]
async fn inspect_shows_picks_as_imported() {
    let codex = AgentProfileAgentId::Codex;
    let root = temp_dir("orq-preview-reads-");
    let files = &[
        ("skills/alpha/SKILL.md", "---\nname: Other Name\ndescription: A\nlicense: MIT\n---\nalpha body"),
        ("commands/pr.md", "---\ndescription: Open a PR\n---\nDo it."),
    ];
    let store = store(&root, &[], files);
    let scan = store.scan_git(codex, "https://git.example/acme/kit.git").await.unwrap();
    let detail = store.inspect(codex, &scan.import_id).await.unwrap();
    let candidate = |name: &str| detail.candidates.iter().find(|candidate| candidate.name == name).unwrap();
    let alpha = candidate("alpha");
    assert_eq!(rows(&alpha.tree.files), [("SKILL.md", "", Some("---\nname: alpha\ndescription: A\n---\nalpha body"))]);
    assert_eq!(alpha.notes, Some(vec!["Dropped frontmatter keys Codex does not use: license.".to_owned()]));
    let command = candidate("pr");
    let text = "---\nname: pr\ndescription: Open a PR\n---\nDo it.";
    assert_eq!(command.kind, ProfileDocumentKind::Skill);
    assert_eq!(rows(&command.tree.files), [("SKILL.md", "", Some(text))]);
    assert_eq!(command.notes, Some(vec!["Codex has no custom commands; imported as a skill.".to_owned()]));
    assert_eq!((command.tree.files[0].sha256.as_str(), command.tree.files[0].size), (sha256_hex(text).as_str(), text.len() as i64));
    // On the wire: what the candidate is, then its files and notes.
    let wire = rt::json::to_value(alpha);
    assert_eq!(keys(wire.as_object().unwrap()), ["ref", "kind", "name", "exists", "files", "complete", "notes"]);
    assert_eq!(keys(wire["files"][0].as_object().unwrap()), ["path", "size", "sha256", "text"]);
}

/// Not in the TS suite: a scan for an Agent Profile keeps every item as found, in `inspect` and in `take`.
#[rt::test]
async fn a_portable_scan_is_never_converted() {
    let root = temp_dir("orq-preview-reads-");
    let skill = "---\nname: alpha\nx-custom: 1\n---\nalpha body";
    let files = &[("skills/alpha/SKILL.md", "---\nname: alpha\nx-custom: 1\n---\nalpha body"), ("commands/git/pr.md", "---\nx-custom: 2\n---\nDo it.")];
    let store = store(&root, &[], files);
    let scan = store.scan_git(ImportTarget::Portable, "https://git.example/acme/kit.git").await.unwrap();
    assert_eq!(scan.notes, Vec::<String>::new());
    let detail = store.inspect(ImportTarget::Portable, &scan.import_id).await.unwrap();
    let shown: Vec<_> = detail.candidates.iter().map(|c| (c.kind, c.name.as_str(), c.notes.as_ref(), c.tree.files[0].path.as_str())).collect();
    assert_eq!(shown, [(ProfileDocumentKind::Command, "git/pr", None, "pr.md"), (ProfileDocumentKind::Skill, "alpha", None, "SKILL.md")]);
    let picks: Vec<String> = scan.candidates.iter().map(|candidate| candidate.r#ref.clone()).collect();
    let taken = store.take(ImportTarget::Portable, &scan.import_id, &picks).await.unwrap();
    assert_eq!(taken.notes, Vec::<String>::new());
    let [PortableItem::Command { name, frontmatter, body }, PortableItem::Skill { dir, .. }] = taken.items.as_slice() else { panic!("two items") };
    assert_eq!((name.as_str(), frontmatter["x-custom"].as_f64(), body.as_str()), ("git/pr", Some(2.0), "Do it."));
    assert_eq!(sync::read_file_to_string(&join(&[dir, "SKILL.md"])).unwrap(), skill, "the skill as found");
    taken.release().await;
}

/// readInstalledPlugin: the reported version, symlinked versions only inside the plugin cache, and unreadable reasons
#[rt::test]
async fn installed_plugin_versions_and_unreadable_reasons() {
    let root = temp_dir("orq-preview-reads-");
    let real = sync::realpath(root.path()).unwrap();
    let cache = "home/.codex/plugins/cache/mkt";
    let plugin = root.join(&format!("{cache}/p"));
    let manifest = |dir: &str, name: &str| root.write(&format!("{dir}/.codex-plugin/plugin.json"), format!("{{\"name\":\"{name}\"}}"));
    manifest(&format!("{cache}/p/1.0.0"), "p-one");
    assert_eq!(installed_plugin_root(&plugin, None).await.unwrap(), join(&[&real, cache, "p/1.0.0"]));
    manifest(&format!("{cache}/shared-2.0.0"), "p-two");
    link(&root.join(&format!("{cache}/shared-2.0.0")), &join(&[&plugin, "2.0.0"]));
    let read = read_installed_plugin(&plugin, Some("2.0.0"), None).await;
    assert_eq!(read.unreadable, None);
    assert!(read.tree.files[0].text.as_ref().unwrap().contains("p-two"));
    let both = read_installed_plugin(&plugin, None, None).await;
    let paths: Vec<&str> = both.tree.files.iter().map(|file| file.path.as_str()).collect();
    assert_eq!(paths, ["1.0.0/.codex-plugin/plugin.json", "2.0.0/.codex-plugin/plugin.json"]);
    assert_eq!(installed_plugin_root(&plugin, Some("2.0.0")).await.unwrap(), join(&[&real, cache, "shared-2.0.0"]));
    let error = installed_plugin_root(&plugin, None).await.unwrap_err();
    assert_eq!(error.message(), "it has 2 installed versions and none is reported");
    // A version directory leading out of the plugin cache: unreadable, never followed.
    manifest("elsewhere", "evil");
    link(&root.join("elsewhere"), &join(&[&plugin, "3.0.0"]));
    let outside = read_installed_plugin(&plugin, Some("3.0.0"), None).await;
    let why = "contents not readable (the version directory \"3.0.0\" leads outside the plugin cache)";
    assert_eq!((outside.unreadable.as_deref(), outside.tree.files.len()), (Some(why), 0));
    // It does not hide the version the agent reports.
    let reported = read_installed_plugin(&plugin, Some("1.0.0"), None).await;
    assert_eq!(reported.unreadable, None);
    assert!(reported.tree.files[0].text.as_ref().unwrap().contains("p-one"));
    let unknown = read_installed_plugin(&plugin, None, None).await;
    assert_eq!(unknown.unreadable.as_deref(), Some(why), "with none reported it may be the one that loads");
    let gone = read_installed_plugin(&root.join(&format!("{cache}/gone")), None, None).await;
    assert_eq!(gone.unreadable.as_deref(), Some("contents not readable (cache missing)"));
    if rt::os::user_info().unwrap().uid != 0 {
        root.write(&format!("{cache}/locked/1.0.0/x"), "");
        let locked = root.join(&format!("{cache}/locked"));
        sync::chmod(&locked, 0).unwrap();
        let read = read_installed_plugin(&locked, None, None).await;
        sync::chmod(&locked, 0o755).unwrap();
        assert_eq!(read.unreadable.as_deref(), Some("contents not readable (EACCES)"));
    }
}

/// readInstalledPlugin: the cache root comes from the path as named — an account home reaching the cache through a symlink still follows
/// sibling versions
#[rt::test]
async fn installed_plugin_cache_reached_through_a_symlink() {
    let root = temp_dir("orq-preview-reads-");
    let store = root.join("system/plugin-store");
    root.write("system/plugin-store/mkt/shared-2.0.0/.codex-plugin/plugin.json", "{\"name\":\"p-two\"}");
    link(&join(&[&store, "mkt/shared-2.0.0"]), &join(&[&store, "mkt/p/2.0.0"]));
    link(&store, &root.join("account/.codex/plugins/cache"));
    let read = read_installed_plugin(&root.join("account/.codex/plugins/cache/mkt/p"), Some("2.0.0"), None).await;
    assert_eq!(read.unreadable, None);
    assert!(read.tree.files[0].text.as_ref().unwrap().contains("p-two"));
}

/// readInstalledPlugin: a plugin without a Claude or Codex manifest is read as itself, hooks and MCP servers included
#[rt::test]
async fn installed_plugin_without_a_claude_or_codex_manifest() {
    let root = temp_dir("orq-preview-reads-");
    let servers = r#"{"mcpServers":{"local":{"command":"node"}}}"#;
    // A Claude catalogue-only (`strict: false`) plugin: no manifest at all.
    let claude = ".claude/plugins/cache/mkt/p/1.0.0";
    root.write(&format!("{claude}/.mcp.json"), servers);
    // A Grok plugin: its own manifest, which names where its servers are.
    let grok = ".grok/plugins/p";
    root.write(&format!("{grok}/.grok-plugin/plugin.json"), r#"{"name":"p","mcpServers":"./servers.json"}"#);
    root.write(&format!("{grok}/servers.json"), servers);
    for dir in [claude, grok] {
        root.write(&format!("{dir}/skills/ship/SKILL.md"), "ship");
        root.write(&format!("{dir}/hooks/hooks.json"), r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"./stop.sh"}]}]}}"#);
        let read = read_installed_plugin(&root.join(dir), Some("1.0.0"), None).await;
        assert_eq!(read.unreadable, None);
        assert_eq!(
            rt::json::to_value(&read.provides),
            json!({
                "skills": ["ship"], "commands": [], "agents": [], "hooks": [{ "event": "Stop", "command": "./stop.sh" }],
                "mcpServers": [{ "name": "local", "command": "node", "envKeys": [], "headerKeys": [] }]
            })
        );
    }
    root.write("other/README.md", "nothing a plugin ships");
    let other = read_installed_plugin(&root.join("other"), None, None).await;
    assert_eq!(other.unreadable.as_deref(), Some("contents not readable (no plugin manifest)"));
}
