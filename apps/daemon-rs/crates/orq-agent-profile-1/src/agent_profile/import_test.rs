//! Port of apps/daemon/src/agent-profile/import.test.ts
use super::*;
use AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
use orq_agent_profile_import_1::agent_profile::import::git_clone::git_clone;
use orq_agent_profile_import_1::agent_profile::import::git_url::GitImportSource;
use orq_agent_profile_infra_2::agent_profile::infra::{frontmatter_from_json, frontmatter_to_json};
use rt::fs::{CpOptions, FileTime, sync};
use rt::json::Value;
use rt::path::dirname;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

// Scratch space, a fixture tree, a tiny zip writer

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

type Clones = Rc<RefCell<Vec<(String, Option<String>)>>>;

struct Scratch {
    /// The scratch directory's realpath.
    root: String,
    dir: String,
    clock: Rc<Cell<i64>>,
    clones: Clones,
    store: Rc<ProfileImportStore>,
    _temp: TempDir,
}

#[derive(Default)]
struct Setup {
    /// What the default clone copies.
    fixture: Option<String>,
    existing_items: Vec<&'static str>,
    clone: Option<GitCloneFn>,
    ttl_ms: Option<i64>,
    limits: Option<ProfileImportLimits>,
}

fn scratch(setup: Setup) -> Scratch {
    let temp = temp_dir("orquester-profile-import-");
    let root = sync::realpath(temp.path()).unwrap();
    let dir = join(&[&root, "appdir", "tmp", "agent-profile-imports"]);
    let clock = Rc::new(Cell::new(rt::date::parse_ms("2026-09-28T12:00:00.000Z").unwrap()));
    let clones = Clones::default();
    let Setup { fixture, existing_items, clone, ttl_ms, limits } = setup;
    let clone = clone.unwrap_or_else(|| {
        let clones = clones.clone();
        Rc::new(move |url, r#ref, dest, _| {
            clones.borrow_mut().push((url, r#ref));
            let fixture = fixture.clone();
            Box::pin(async move {
                let Some(fixture) = fixture else { return Err(rt::Error::new("no fixture")) };
                rt::fs::cp(&fixture, &dest, CpOptions::new().recursive(true).verbatim_symlinks(true)).await
            })
        })
    });
    let existing: ExistingItemsFn = Rc::new(move |_| {
        let items = existing_items.iter().map(|&item| item.to_owned()).collect();
        Box::pin(async move { Ok(items) })
    });
    let now = clock.clone();
    let store = ProfileImportStore::new(ProfileImportStoreOptions {
        clone: Some(clone),
        now: Some(Rc::new(move || Date::from_ms(now.get()))),
        ttl_ms,
        limits,
        ..ProfileImportStoreOptions::new(dir.clone(), existing, Rc::new(Quiet))
    });
    Scratch { root, dir, clock, clones, store, _temp: temp }
}

fn put(path: &str, text: &str) {
    sync::mkdir(&dirname(path), MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(path, text).unwrap();
}

fn link(target: &str, path: &str) {
    sync::mkdir(&dirname(path), MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(target, path).unwrap();
}

fn skill_text_with(frontmatter: Value, body: &str) -> String {
    serialize_document(&frontmatter_from_json(frontmatter.as_object().unwrap()), body).unwrap()
}

fn skill_text(frontmatter: Value) -> String {
    skill_text_with(frontmatter, "Use it.\n")
}

/// A repo-shaped tree with skills, commands and the traps the scan must avoid.
fn make_fixture() -> TempDir {
    let repo = temp_dir("orquester-profile-fixture-");
    let named = |name: &str, description: &str| skill_text(json!({ "name": name, "description": description }));
    repo.write("README.md", "# Skills\n");
    repo.write(".git/HEAD", "ref: refs/heads/main\n");
    let alpha = json!({ "name": "alpha", "description": "Alpha", "when_to_use": "Often", "x-custom": 1 });
    repo.write("skills/alpha/SKILL.md", skill_text(alpha));
    repo.write("skills/alpha/scripts/run.sh", "echo alpha\n");
    repo.write("skills/Beta Skill/SKILL.md", named("Not Valid", "Beta"));
    repo.write("skills/linked/SKILL.md", named("linked", "Linked"));
    link("/etc/passwd", &repo.join("skills/linked/passwd"));
    link("/etc/hostname", &repo.join("skills/link-skill/SKILL.md"));
    link("../skills/alpha", &repo.join("skills/alias"));
    repo.write("node_modules/dep/SKILL.md", named("dep", "Dep"));
    repo.write("a/b/c/d/e/six/SKILL.md", named("six", "Deep"));
    repo.write("a/b/c/d/e/f/seven/SKILL.md", named("seven", "Too deep"));
    let review = json!({ "description": "Review", "model": "opus", "x-custom": 2 });
    repo.write("commands/review.md", skill_text_with(review, "Review $ARGUMENTS\n"));
    repo.write("commands/git/pr.md", skill_text_with(json!({ "description": "Open a PR" }), "Open a PR\n"));
    repo.write("commands/git/deep/no.md", "too deep\n");
    repo.write("commands/notes.txt", "not markdown\n");
    link("/etc/passwd", &repo.join("commands/evil.md"));
    repo.write(".claude/commands/Hello World.md", "Say hello\n");
    repo.write("skills/broken/SKILL.md", "---\nname: [oops\n---\n");
    repo
}

fn with_fixture(fixture: &TempDir) -> Setup {
    Setup { fixture: Some(fixture.path().to_owned()), ..Setup::default() }
}

#[track_caller]
fn expect_code<T>(result: rt::Result<T>, code: &str) -> rt::Error {
    let Err(error) = result else { panic!("expected {code}") };
    assert!(error.is::<AgentProfileError>(), "an AgentProfileError, got {error}");
    assert_eq!(error.code(), Some(code), "{}", error.message());
    error
}

fn refs(picks: &[&str]) -> Vec<String> {
    picks.iter().map(|&pick| pick.to_owned()).collect()
}

fn found(r#ref: &str, kind: ProfileDocumentKind, name: &str, description: &str, exists: bool) -> ProfileImportCandidate {
    ProfileImportCandidate { r#ref: r#ref.into(), kind, name: name.into(), description: Some(description.into()), exists }
}

fn command(name: &str, frontmatter: Value, body: &str) -> PortableItem {
    PortableItem::Command { name: name.into(), frontmatter: frontmatter_from_json(frontmatter.as_object().unwrap()), body: body.into() }
}

fn dir_of(item: &PortableItem) -> &str {
    let PortableItem::Skill { dir, .. } = item else { panic!("a skill, got {item:?}") };
    dir
}

/// The `SKILL.md` of a skill item: its frontmatter as JSON, and its body.
fn document_of(item: &PortableItem) -> (Value, String) {
    let document = parse_document(&sync::read_file_to_string(&join(&[dir_of(item), "SKILL.md"])).unwrap()).unwrap();
    (Value::Object(frontmatter_to_json(&document.frontmatter)), document.body)
}

#[derive(Clone, Default)]
struct ZipEntrySpec {
    name: String,
    data: Vec<u8>,
    /// Unix mode (type bits included) put in the external attributes.
    mode: Option<u32>,
    deflate: bool,
    /// Overrides the uncompressed size the headers declare.
    declared_size: Option<u32>,
}

fn zipped(name: &str, data: impl Into<Vec<u8>>) -> ZipEntrySpec {
    ZipEntrySpec { name: name.into(), data: data.into(), ..Default::default() }
}

/// A minimal zip (stored or deflated entries, unix attributes).
fn make_zip(entries: &[ZipEntrySpec]) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    let (u16, u32) = (|n: usize| (n as u16).to_le_bytes(), |n: u32| n.to_le_bytes());
    for entry in entries {
        let data = if entry.deflate { rt::zlib::deflate_raw_sync(&entry.data, Default::default()).unwrap() } else { entry.data.clone() };
        let mode = entry.mode.unwrap_or(if entry.name.ends_with('/') { 0o040755 } else { 0o100644 });
        let offset = out.len() as u32;
        let mut common = Vec::new();
        common.extend(u16(20));
        common.extend(u16(0x0800));
        common.extend(u16(if entry.deflate { 8 } else { 0 }));
        common.extend([0; 4]);
        common.extend(u32(rt::zlib::crc32(&entry.data)));
        common.extend(u32(data.len() as u32));
        common.extend(u32(entry.declared_size.unwrap_or(entry.data.len() as u32)));
        common.extend(u16(entry.name.len()));
        common.extend(u16(0));
        out.extend(u32(0x04034b50));
        out.extend(&common);
        out.extend(entry.name.as_bytes());
        out.extend(&data);
        directory.extend(u32(0x02014b50));
        directory.extend(u16(3 << 8 | 20));
        directory.extend(&common);
        directory.extend([0; 6]);
        directory.extend(u32(mode << 16));
        directory.extend(u32(offset));
        directory.extend(entry.name.as_bytes());
    }
    let offset = out.len() as u32;
    out.extend(&directory);
    out.extend(u32(0x06054b50));
    out.extend([0; 4]);
    out.extend(u16(entries.len()));
    out.extend(u16(entries.len()));
    out.extend(u32(directory.len() as u32));
    out.extend(u32(offset));
    out.extend(u16(0));
    out
}

fn write_upload(root: &str, name: &str, bytes: impl AsRef<[u8]>) -> String {
    let path = join(&[root, "uploads", name]);
    put(&path, "");
    sync::write_file(&path, bytes).unwrap();
    path
}

fn import_dirs(dir: &str) -> Vec<String> {
    match sync::readdir(dir) {
        Ok(mut names) => {
            names.sort();
            names
        }
        Err(error) => {
            assert_eq!(error.code(), Some("ENOENT"));
            Vec::new()
        }
    }
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut names = refs(names);
    names.sort();
    names
}

fn is_gone(path: &str) -> bool {
    sync::lstat(path).is_err_and(|error| error.code() == Some("ENOENT"))
}

const URL: &str = "https://github.com/acme/skills";

// Git URLs

/// git URLs: accepted forms and what they clone
#[test]
fn git_urls_accepted() {
    let source = |clone_url: &str, r#ref: Option<&str>, sub_path: Option<&str>, repo_name: &str| GitImportSource {
        clone_url: clone_url.into(),
        r#ref: r#ref.map(Into::into),
        sub_path: sub_path.map(Into::into),
        repo_name: repo_name.into(),
    };
    let cases = [
        ("https://github.com/acme/skills", source("https://github.com/acme/skills", None, None, "skills")),
        ("  https://gitlab.com/acme/skills.git#readme  ", source("https://gitlab.com/acme/skills.git", None, None, "skills")),
        ("ssh://git@github.com:22/acme/skills.git", source("ssh://git@github.com:22/acme/skills.git", None, None, "skills")),
        ("git@github.com:acme/skills.git", source("git@github.com:acme/skills.git", None, None, "skills")),
        (
            "https://github.com/anthropics/skills/tree/main/document-skills/pdf",
            source("https://github.com/anthropics/skills.git", Some("main"), Some("document-skills/pdf"), "skills"),
        ),
        ("https://github.com/acme/skills/tree/v1.2", source("https://github.com/acme/skills.git", Some("v1.2"), None, "skills")),
        (
            "https://gitlab.example.com/group/sub/repo/-/tree/dev/skills%20dir?ref_type=heads",
            source("https://gitlab.example.com/group/sub/repo.git", Some("dev"), Some("skills dir"), "repo"),
        ),
    ];
    for (url, expected) in cases {
        assert_eq!(parse_git_import_url(url).unwrap(), expected, "{url}");
    }
}

/// git URLs: refused forms
#[test]
fn git_urls_refused() {
    let long = format!("https://github.com/{}", "a".repeat(2100));
    let refused = [
        "",
        "   ",
        "file:///srv/repo.git",
        "FILE:///srv/repo",
        "/srv/repo.git",
        "./repo",
        "../repo",
        "~/repo",
        "C:\\repo",
        "--upload-pack=touch /tmp/x",
        "-c core.sshCommand=x",
        "https://user:pass@github.com/acme/skills",
        "https://ghp_token@github.com/acme/skills",
        "ssh://git:secret@github.com/acme/skills",
        "user:pass@github.com:acme/skills",
        "http://github.com/acme/skills",
        "git://github.com/acme/skills",
        "ext::sh -c touch% /tmp/pwned",
        "ftp://example.com/repo",
        "https://github.com/acme/sk\nills",
        "https://github.com/acme/skills repo",
        "ssh://-oProxyCommand=touch/x",
        "ssh://-oProxyCommand@host/x",
        "https://",
        "https://github.com/",
        "https://github.com/acme/skills/tree/main/a%2F..%2F..%2Fetc",
        "https://github.com/acme/skills/tree/main/%2e%2e%5cetc",
        "https://github.com/acme/skills/tree/-main/x",
        "https://github.com/acme/skills/tree/a..b/x",
        &long,
    ];
    for url in refused {
        expect_code(parse_git_import_url(url), "IMPORT_FAILED");
    }
    let error = expect_code(parse_git_import_url("https://user:hunter2@github.com/a/b"), "IMPORT_FAILED");
    assert!(!error.message().contains("hunter2"), "the credential is not echoed");
}

// Git scans (injected clone copying a fixture)

/// a git scan lists skills and commands, skipping symlinks, depth and node_modules
#[rt::test]
async fn git_scan_lists_skills_and_commands() {
    let fixture = make_fixture();
    let Scratch { store, clones, dir, _temp, .. } =
        scratch(Setup { existing_items: vec!["skill:alpha", "command:review"], ..with_fixture(&fixture) });

    let scan = store.scan_git(Claude, URL).await.unwrap();
    assert_eq!(*clones.borrow(), [(URL.to_owned(), None)]);
    let rows: Vec<_> = scan.candidates.iter().map(|c| (c.r#ref.as_str(), c.kind.as_str(), c.name.as_str(), c.exists)).collect();
    assert_eq!(
        rows,
        [
            (".claude/commands/Hello World.md", "command", "hello-world", false),
            ("a/b/c/d/e/six", "skill", "six", false),
            ("commands/git/pr.md", "command", "git/pr", false),
            ("commands/review.md", "command", "review", true),
            ("skills/Beta Skill", "skill", "beta-skill", false),
            ("skills/alpha", "skill", "alpha", true),
        ]
    );
    assert_eq!(scan.candidates[5].description.as_deref(), Some("Alpha"));
    let notes = scan.notes.join("\n");
    for skipped in ["skills/linked", "skills/link-skill", "commands/evil.md", "skills/alias", "skills/broken"] {
        assert!(notes.contains(skipped), "{skipped}");
    }
    assert!(!notes.contains("seven") && !notes.contains("dep"));

    assert_eq!(import_dirs(&dir), [scan.import_id.as_str()]);
    assert!(is_gone(&join(&[&dir, &scan.import_id, "tree", ".git"])), ".git is removed");
}

/// a tree URL clones the repo at the ref and scans only the folder
#[rt::test]
async fn a_tree_url_scans_only_the_folder() {
    let fixture = make_fixture();
    let Scratch { store, clones, _temp, .. } = scratch(with_fixture(&fixture));
    let scan = store.scan_git(Claude, "https://github.com/acme/skills/tree/main/skills/alpha").await.unwrap();
    assert_eq!(*clones.borrow(), [("https://github.com/acme/skills.git".to_owned(), Some("main".to_owned()))]);
    assert_eq!(scan.candidates, [found(".", ProfileDocumentKind::Skill, "alpha", "Alpha", false)]);

    expect_code(store.scan_git(Claude, "https://github.com/acme/skills/tree/main/nope").await, "IMPORT_FAILED");
    let error = expect_code(store.scan_git(Claude, "https://github.com/acme/skills/tree/main/skills/alias").await, "IMPORT_FAILED");
    assert!(error.message().contains("symlink"));
}

/// a skill at the repository root is named after the repository
#[rt::test]
async fn a_root_skill_is_named_after_the_repository() {
    let repo = temp_dir("orquester-profile-fixture-");
    repo.write("SKILL.md", skill_text(json!({ "description": "Root skill" })));
    let Scratch { store, _temp, .. } = scratch(with_fixture(&repo));
    let scan = store.scan_git(Grok, "git@github.com:acme/My_Skill.git").await.unwrap();
    assert_eq!(scan.candidates, [found(".", ProfileDocumentKind::Skill, "my-skill", "Root skill", false)]);
}

/// a refused URL never reaches the clone
#[rt::test]
async fn a_refused_url_never_reaches_the_clone() {
    let Scratch { store, clones, _temp, .. } = scratch(Setup { fixture: Some("/nonexistent".into()), ..Setup::default() });
    expect_code(store.scan_git(Claude, "file:///etc").await, "IMPORT_FAILED");
    expect_code(store.scan_git(Claude, "https://tok@github.com/a/b").await, "IMPORT_FAILED");
    assert!(clones.borrow().is_empty());
}

/// a failed clone is an IMPORT_FAILED and leaves nothing behind
#[rt::test]
async fn a_failed_clone_leaves_nothing_behind() {
    let clone: GitCloneFn = Rc::new(|_, _, dest, _| {
        Box::pin(async move {
            mkdir(&dest, MkdirOptions::RECURSIVE).await?;
            Err(rt::Error::new("fatal: could not read Username for 'https://github.com': terminal prompts disabled"))
        })
    });
    let Scratch { store, dir, _temp, .. } = scratch(Setup { clone: Some(clone), ..Setup::default() });
    let error = expect_code(store.scan_git(Claude, "https://github.com/a/private").await, "IMPORT_FAILED");
    assert_eq!(
        error.message(),
        "Could not clone https://github.com/a/private: fatal: could not read Username for 'https://github.com': terminal prompts disabled"
    );
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// an empty scan is a 400 IMPORT_FAILED and removes the clone
#[rt::test]
async fn an_empty_scan_is_refused() {
    let repo = temp_dir("orquester-profile-fixture-");
    repo.write("README.md", "nothing\n");
    let Scratch { store, dir, _temp, .. } = scratch(with_fixture(&repo));
    let error = expect_code(store.scan_git(Claude, "https://github.com/a/b").await, "IMPORT_FAILED");
    assert_eq!(error.downcast_ref::<AgentProfileError>().unwrap().status, 400);
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// A clone holding one skill `name` and a sparse file of `bytes` at `blob`.
fn sparse_clone(name: &'static str, blob: &'static str, bytes: i64) -> GitCloneFn {
    Rc::new(move |_, _, dest, _| {
        put(&join(&[&dest, "skills", name, "SKILL.md"]), &skill_text(json!({ "name": name, "description": "S" })));
        put(&join(&[&dest, blob]), "");
        sync::truncate(&join(&[&dest, blob]), bytes).unwrap();
        Box::pin(async { Ok(()) })
    })
}

/// a checkout over 50 MB is refused and removed
#[rt::test]
async fn a_checkout_over_50_mb_is_refused() {
    let clone = sparse_clone("big", "skills/big/blob.bin", 51 * 1024 * 1024);
    let Scratch { store, dir, _temp, .. } = scratch(Setup { clone: Some(clone), ..Setup::default() });
    let error = expect_code(store.scan_git(Claude, "https://github.com/a/big").await, "IMPORT_FAILED");
    assert_eq!(error.message(), "The repository is larger than 50 MB.");
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// the .git directory does not count toward the size cap
#[rt::test]
async fn the_git_directory_does_not_count() {
    let clone = sparse_clone("s", ".git/pack.bin", 60 * 1024 * 1024);
    let Scratch { store, _temp, .. } = scratch(Setup { clone: Some(clone), ..Setup::default() });
    assert_eq!(store.scan_git(Claude, "https://github.com/a/b").await.unwrap().candidates.len(), 1);
}

// Codex and Grok candidates

/// Codex: commands are offered as skills and converted when taken
#[rt::test]
async fn codex_commands_are_offered_as_skills() {
    let fixture = make_fixture();
    let Scratch { store, dir, _temp, .. } = scratch(Setup { existing_items: vec!["skill:git-pr"], ..with_fixture(&fixture) });
    let scan = store.scan_git(Codex, URL).await.unwrap();
    let pr = scan.candidates.iter().find(|c| c.r#ref == "commands/git/pr.md");
    assert_eq!(pr, Some(&found("commands/git/pr.md", ProfileDocumentKind::Skill, "git-pr", "Open a PR", true)));
    assert!(scan.notes.contains(&"Codex has no custom commands: 3 commands are offered as skills.".to_owned()));

    let taken = store.take(Codex, &scan.import_id, &refs(&["commands/git/pr.md", "commands/review.md", "skills/alpha"])).await.unwrap();
    let [pr, review, alpha] = taken.items.as_slice() else { panic!("three items") };
    assert_eq!(pr.name(), "git-pr");
    assert!(dir_of(pr).starts_with(&join(&[&dir, &scan.import_id])), "inside the import");
    assert_eq!(document_of(pr), (json!({ "name": "git-pr", "description": "Open a PR" }), "Open a PR\n".to_owned()));
    assert_eq!(document_of(review).0, json!({ "name": "review", "description": "Review" }));
    assert_eq!(document_of(alpha).0, json!({ "name": "alpha", "description": "Alpha" }), "Codex skills keep name and description");
    assert_eq!(
        taken.notes,
        [
            "git-pr: Codex has no custom commands; imported as a skill.",
            "review: Codex has no custom commands; imported as a skill.",
            "review: Dropped frontmatter keys Codex does not use: model, x-custom.",
            "alpha: Dropped frontmatter keys Codex does not use: when_to_use, x-custom.",
        ]
    );
    taken.release().await;
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// Grok: nested commands are offered flat
#[rt::test]
async fn grok_nested_commands_are_flat() {
    let fixture = make_fixture();
    let Scratch { store, _temp, .. } = scratch(Setup { existing_items: vec!["command:git-pr"], ..with_fixture(&fixture) });
    let scan = store.scan_git(Grok, URL).await.unwrap();
    let pr = scan.candidates.iter().find(|c| c.r#ref == "commands/git/pr.md");
    assert_eq!(pr, Some(&found("commands/git/pr.md", ProfileDocumentKind::Command, "git-pr", "Open a PR", true)));
    let taken = store.take(Grok, &scan.import_id, &refs(&["commands/git/pr.md", "skills/alpha"])).await.unwrap();
    assert_eq!(taken.items[0], command("git-pr", json!({ "description": "Open a PR" }), "Open a PR\n"));
    assert_eq!(document_of(&taken.items[1]).0, json!({ "name": "alpha", "description": "Alpha", "when-to-use": "Often" }));
    assert_eq!(sync::read_file_to_string(&join(&[dir_of(&taken.items[1]), "scripts", "run.sh"])).unwrap(), "echo alpha\n");
    taken.release().await;
}

// take / release / expiry / stop

/// take: commands carry parsed frontmatter mapped to the agent; skills stay in the import until release
#[rt::test]
async fn take_maps_commands_and_keeps_skills_until_release() {
    let fixture = make_fixture();
    let Scratch { store, dir, _temp, .. } = scratch(with_fixture(&fixture));
    let scan = store.scan_git(Opencode, URL).await.unwrap();
    let review = refs(&["commands/review.md"]);

    expect_code(store.take(Opencode, &scan.import_id, &refs(&["nope"])).await, "INVALID_REQUEST");
    expect_code(store.take(Opencode, &scan.import_id, &[]).await, "INVALID_REQUEST");
    expect_code(store.take(Claude, &scan.import_id, &review).await, "IMPORT_NOT_FOUND");
    expect_code(store.take(Opencode, "unknown", &review).await, "IMPORT_NOT_FOUND");

    let taken = store.take(Opencode, &scan.import_id, &refs(&["commands/review.md", "commands/review.md", "skills/alpha"])).await.unwrap();
    assert_eq!(taken.items.len(), 2, "picks are deduplicated");
    assert_eq!(taken.items[0], command("review", json!({ "description": "Review", "model": "opus" }), "Review $ARGUMENTS\n"));
    let skill_dir = dir_of(&taken.items[1]);
    assert!(sync::lstat(skill_dir).unwrap().is_directory());

    expect_code(store.take(Opencode, &scan.import_id, &refs(&["skills/alpha"])).await, "IMPORT_NOT_FOUND");
    taken.release().await;
    taken.release().await;
    rt::promise::all_settled([taken.release(), taken.release()]).await;
    assert!(is_gone(skill_dir));
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// an import expires after the TTL, swept lazily on the next call
#[rt::test]
async fn an_import_expires_after_the_ttl() {
    let fixture = make_fixture();
    let Scratch { store, clock, dir, _temp, .. } = scratch(Setup { ttl_ms: Some(60_000), ..with_fixture(&fixture) });
    let alpha = refs(&["skills/alpha"]);
    let first = store.scan_git(Claude, URL).await.unwrap().import_id;
    clock.set(clock.get() + 59_999);
    let second = store.scan_git(Claude, URL).await.unwrap().import_id;
    assert_eq!(import_dirs(&dir), sorted(&[&first, &second]));
    clock.set(clock.get() + 1);
    expect_code(store.take(Claude, &first, &alpha).await, "IMPORT_NOT_FOUND");
    assert_eq!(import_dirs(&dir), [second.as_str()], "the expired tree is removed");

    // A taken import gets one more TTL, then goes even without release().
    let taken = store.take(Claude, &second, &alpha).await.unwrap();
    clock.set(clock.get() + 60_000);
    expect_code(store.take(Claude, &second, &alpha).await, "IMPORT_NOT_FOUND");
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
    taken.release().await;
}

/// the sweep removes directories a previous run leaked once they are old
#[rt::test]
async fn the_sweep_removes_old_leaked_directories() {
    let fixture = make_fixture();
    let Scratch { store, clock, dir, _temp, .. } = scratch(with_fixture(&fixture));
    put(&join(&[&dir, "old-import", "tree", "x"]), "x");
    put(&join(&[&dir, "convert-abc123", "SKILL.md"]), "x");
    put(&join(&[&dir, "fresh", "x"]), "x");
    let touch = |name: &str, ms: i64| sync::utimes(&join(&[&dir, name]), FileTime::date(ms), FileTime::date(ms)).unwrap();
    let old = clock.get() - 16 * 60_000;
    touch("fresh", clock.get());
    touch("old-import", old);
    touch("convert-abc123", old);
    let scan = store.scan_git(Claude, URL).await.unwrap();
    assert_eq!(import_dirs(&dir), sorted(&["fresh", &scan.import_id]));
}

/// stop() removes every import and refuses new ones
#[rt::test]
async fn stop_removes_every_import() {
    let fixture = make_fixture();
    let Scratch { store, dir, _temp, .. } = scratch(with_fixture(&fixture));
    let scan = store.scan_git(Claude, URL).await.unwrap();
    store.stop().await;
    assert!(is_gone(&dir));
    expect_code(store.take(Claude, &scan.import_id, &refs(&["skills/alpha"])).await, "IMPORT_NOT_FOUND");
    expect_code(store.scan_git(Claude, URL).await, "IMPORT_FAILED");
}

/// open imports are capped
#[rt::test]
async fn open_imports_are_capped() {
    let fixture = make_fixture();
    let limits = Some(ProfileImportLimits { max_open_imports: 2, ..Default::default() });
    let Scratch { store, _temp, .. } = scratch(Setup { limits, ..with_fixture(&fixture) });
    let first = store.scan_git(Claude, URL).await.unwrap();
    store.scan_git(Claude, URL).await.unwrap();
    expect_code(store.scan_git(Claude, URL).await, "IMPORT_FAILED");
    let taken = store.take(Claude, &first.import_id, &refs(&["skills/alpha"])).await.unwrap();
    taken.release().await;
    store.scan_git(Claude, URL).await.unwrap();
}

// Real git against a local bare repository

async fn git(cwd: &str, args: &[&str]) {
    let config = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"];
    let mut env = rt::env::all();
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    let options = ExecFileOptions { cwd: Some(cwd.into()), env: Some(env), ..ExecFileOptions::default() };
    exec_file("git", &[&config[..], args].concat(), options).await.unwrap();
}

/// real git: a shallow clone of a local bare repo, symlinks refused, subfolder selected
#[rt::test]
async fn real_git_clone_of_a_local_bare_repo() {
    let root = temp_dir("orquester-profile-git-");
    let work = root.join("work");
    for (path, name) in [("skills/alpha", "alpha"), ("skills/linked", "linked"), ("other/gamma", "gamma")] {
        root.write(&format!("work/{path}/SKILL.md"), skill_text(json!({ "name": name, "description": name })));
    }
    link("/etc/passwd", &root.join("work/skills/linked/passwd"));
    git(root.path(), &["init", "-q", &work]).await;
    git(&work, &["add", "-A"]).await;
    git(&work, &["commit", "-q", "-m", "skills"]).await;
    git(root.path(), &["clone", "-q", "--bare", &work, &root.join("bare.git")]).await;

    let bare_url = format!("file://{}", root.join("bare.git"));
    let seen = Clones::default();
    // file:// is permitted ONLY here: the store is handed an https URL and this clone redirects it.
    let clone: GitCloneFn = {
        let (seen, bare_url) = (seen.clone(), bare_url.clone());
        Rc::new(move |url, r#ref, dest, options| {
            seen.borrow_mut().push((url, r#ref.clone()));
            let bare_url = bare_url.clone();
            Box::pin(async move {
                let options = GitCloneOptions { allow_protocols: Some("file".into()), ..options };
                git_clone(&bare_url, r#ref.as_deref(), &dest, options).await
            })
        })
    };
    let Scratch { store, dir, _temp, .. } = scratch(Setup { clone: Some(clone), ..Setup::default() });
    let scan = store.scan_git(Claude, "https://git.example.invalid/acme/skills/tree/main/skills").await.unwrap();
    assert_eq!(*seen.borrow(), [("https://git.example.invalid/acme/skills.git".to_owned(), Some("main".to_owned()))]);
    assert_eq!(scan.candidates.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["alpha"]);
    assert!(is_gone(&join(&[&dir, &scan.import_id, "tree", ".git"])));

    // The default protocol allowlist refuses file:// even when a caller forgets the URL check.
    let options = |allow: Option<&str>| GitCloneOptions { timeout_ms: 30_000, allow_protocols: allow.map(Into::into), ..Default::default() };
    expect_code(git_clone(&bare_url, None, &root.join("refused"), options(None)).await, "IMPORT_FAILED");
    expect_code(git_clone(&bare_url, Some("no-such-branch"), &root.join("nobranch"), options(Some("file"))).await, "IMPORT_FAILED");
}

// Uploads

fn s_skill() -> ZipEntrySpec {
    zipped("s/SKILL.md", skill_text(json!({ "name": "s", "description": "S" })))
}

/// upload: a zip is extracted and scanned
#[rt::test]
async fn upload_a_zip() {
    let Scratch { store, root, _temp, .. } = scratch(Setup::default());
    let alpha = skill_text(json!({ "name": "alpha", "description": "Alpha" }));
    let zip = make_zip(&[
        zipped("pack/", ""),
        ZipEntrySpec { deflate: true, ..zipped("pack/skills/alpha/SKILL.md", alpha) },
        ZipEntrySpec { mode: Some(0o100755), ..zipped("pack/skills/alpha/run.sh", "echo hi\n") },
        zipped("pack/commands/review.md", skill_text_with(json!({ "description": "Review" }), "Review\n")),
        zipped("__MACOSX/pack/._x", "junk"),
    ]);
    let file = write_upload(&root, "pack.zip", zip);
    let scan = store.scan_upload(Claude, "pack.zip", &file).await.unwrap();
    let rows: Vec<_> = scan.candidates.iter().map(|c| (c.r#ref.as_str(), c.kind.as_str(), c.name.as_str())).collect();
    assert_eq!(rows, [("pack/commands/review.md", "command", "review"), ("pack/skills/alpha", "skill", "alpha")]);
    let taken = store.take(Claude, &scan.import_id, &refs(&["pack/skills/alpha"])).await.unwrap();
    assert_eq!(sync::lstat(&join(&[dir_of(&taken.items[0]), "run.sh"])).unwrap().mode & 0o777, 0o755);
    taken.release().await;
}

/// upload: a zip with a traversal, an absolute path, a drive letter or a symlink is refused whole
#[rt::test]
async fn upload_a_hostile_zip_is_refused_whole() {
    let Scratch { store, root, dir, _temp, .. } = scratch(Setup::default());
    let good = zipped("skills/a/SKILL.md", skill_text(json!({ "name": "a", "description": "A" })));
    let cases = [
        ("traversal", zipped("../evil.md", "x")),
        ("nested traversal", zipped("skills/../../evil.md", "x")),
        ("backslash traversal", zipped("..\\evil.md", "x")),
        ("absolute", zipped("/tmp/evil.md", "x")),
        ("drive letter", zipped("C:/evil.md", "x")),
        ("symlink", ZipEntrySpec { mode: Some(0o120777), ..zipped("skills/a/link", "/etc/passwd") }),
    ];
    for (label, entry) in cases {
        let name = format!("{label}.zip");
        let file = write_upload(&root, &name, make_zip(&[good.clone(), entry]));
        expect_code(store.scan_upload(Claude, &name, &file).await, "IMPORT_FAILED");
        assert_eq!(import_dirs(&dir), Vec::<String>::new(), "{label}: nothing left behind");
    }
    assert!(is_gone(&join(&[&root, "evil.md"])));
    assert!(is_gone(&join(&[&dirname(&dir), "evil.md"])));
}

/// upload: zip entry and size caps
#[rt::test]
async fn upload_zip_caps() {
    let limits = Some(ProfileImportLimits { max_zip_entries: 3, max_zip_bytes: 1000, ..Default::default() });
    let Scratch { store, root, dir, _temp, .. } = scratch(Setup { limits, ..Setup::default() });
    let blob = |size: usize, declared_size| ZipEntrySpec { deflate: true, declared_size, ..zipped("s/blob", vec![0; size]) };
    let cases = [
        ("many.zip", vec![s_skill(), zipped("a", ""), zipped("b", ""), zipped("c", "")]),
        ("big.zip", vec![s_skill(), blob(2000, None)]),
        // A header that under-declares its size is caught while inflating.
        ("lying.zip", vec![s_skill(), blob(5000, Some(10))]),
    ];
    for (name, entries) in cases {
        let file = write_upload(&root, name, make_zip(&entries));
        expect_code(store.scan_upload(Claude, name, &file).await, "IMPORT_FAILED");
    }
    assert_eq!(import_dirs(&dir), Vec::<String>::new());
}

/// upload: the default caps are 5000 entries and 100 MB
#[rt::test]
async fn upload_default_zip_caps() {
    let Scratch { store, root, _temp, .. } = scratch(Setup::default());
    let mut entries = vec![s_skill()];
    entries.extend((0..5000).map(|i| zipped(&format!("d{i}/"), "")));
    let many = write_upload(&root, "many.zip", make_zip(&entries));
    let error = expect_code(store.scan_upload(Claude, "many.zip", &many).await, "IMPORT_FAILED");
    assert!(error.message().contains("more than 5000 entries"), "{}", error.message());
    // The extractor checks declared sizes before inflating: a tiny payload with a large declared size proves the default limit.
    let blob = ZipEntrySpec { deflate: true, declared_size: Some(100 * 1024 * 1024 + 1), ..zipped("blob", "x") };
    let bomb = write_upload(&root, "bomb.zip", make_zip(&[s_skill(), blob]));
    let error = expect_code(store.scan_upload(Claude, "bomb.zip", &bomb).await, "IMPORT_FAILED");
    assert!(error.message().contains("more than 104857600 bytes uncompressed"), "{}", error.message());
}

/// upload: a file that is not a zip is refused
#[rt::test]
async fn upload_not_a_zip() {
    let Scratch { store, root, _temp, .. } = scratch(Setup::default());
    let file = write_upload(&root, "fake.zip", "not a zip at all");
    expect_code(store.scan_upload(Claude, "fake.zip", &file).await, "IMPORT_FAILED");
}

/// upload: a SKILL.md is one skill, any other .md one command, anything else refused
#[rt::test]
async fn upload_markdown_files() {
    let Scratch { store, root, _temp, .. } = scratch(Setup::default());
    let skill_file = write_upload(&root, "SKILL.md", skill_text(json!({ "name": "pdf-tools", "description": "PDF" })));
    let skill = store.scan_upload(Claude, "SKILL.md", &skill_file).await.unwrap();
    assert_eq!(skill.candidates, [found("skill", ProfileDocumentKind::Skill, "pdf-tools", "PDF", false)]);

    let unnamed = write_upload(&root, "unnamed/SKILL.md", skill_text(json!({ "description": "No name" })));
    let no_name = store.scan_upload(Claude, "SKILL.md", &unnamed).await.unwrap();
    assert_eq!(no_name.candidates[0].name, "skill");

    let command_file = write_upload(&root, "Fix Bug.md", skill_text_with(json!({ "description": "Fix" }), "Fix $ARGUMENTS\n"));
    let scan = store.scan_upload(Claude, "C:\\Users\\me\\Fix Bug.md", &command_file).await.unwrap();
    assert_eq!(scan.candidates, [found("commands/fix-bug.md", ProfileDocumentKind::Command, "fix-bug", "Fix", false)]);
    let taken = store.take(Claude, &scan.import_id, &refs(&["commands/fix-bug.md"])).await.unwrap();
    assert_eq!(taken.items, [command("fix-bug", json!({ "description": "Fix" }), "Fix $ARGUMENTS\n")]);
    taken.release().await;

    let codex = store.scan_upload(Codex, "Fix Bug.md", &command_file).await.unwrap();
    assert_eq!(codex.candidates[0].kind, ProfileDocumentKind::Skill);

    let bad = write_upload(&root, "bad.md", "---\nname: [oops\n---\n");
    expect_code(store.scan_upload(Claude, "bad.md", &bad).await, "IMPORT_FAILED");
    for name in ["!!!.md", "notes.txt", "archive.tar.gz"] {
        expect_code(store.scan_upload(Claude, name, &command_file).await, "IMPORT_FAILED");
    }
}

/// upload: the upload file is not needed after the scan
#[rt::test]
async fn the_upload_is_not_needed_after_the_scan() {
    let Scratch { store, root, _temp, .. } = scratch(Setup::default());
    let file = write_upload(&root, "x.zip", make_zip(&[s_skill()]));
    let scan = store.scan_upload(Claude, "x.zip", &file).await.unwrap();
    sync::rm(&file, RmOptions::new()).unwrap();
    let taken = store.take(Claude, &scan.import_id, &refs(&["s"])).await.unwrap();
    assert!(sync::lstat(dir_of(&taken.items[0])).unwrap().is_directory());
    taken.release().await;
}
