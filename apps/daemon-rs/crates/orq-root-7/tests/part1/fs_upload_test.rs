//! Port of apps/daemon/src/fs-upload.test.ts
//!
//! `POST /api/fs/upload` (the file browser's uploads and the chat's "Save to project…"): what an upload that does not land answers, and that
//! "error" never replaces what is already there. Then the name a terminal upload (`POST /api/sessions/:id/upload`) is stored under.
use crate::support::{FakeSessions, LOCAL, q, resolved, server, session};
use fastify::{Fastify, Inject, InjectResponse, Injection};
use orq_root_7::daemon_index::Services;
use rt::fs;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

struct Harness {
    app: Fastify,
    project: String,
    _root: TempDir,
}
async fn harness() -> Harness {
    harness_with(Services::default()).await
}
async fn harness_with(services: Services) -> Harness {
    let root = temp_dir("orquester-fs-upload-");
    let workspaces_dir = root.join("workspaces");
    let project = format!("{workspaces_dir}/ws/proj");
    fs::mkdir(&project, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let app = server(resolved(&root.join("daemon"), &workspaces_dir), services, LOCAL);
    Harness { app, project, _root: root }
}
impl Harness {
    fn sent(&self, relative_path: &str, body: &str, on_conflict: &str) -> Injection {
        let url = format!("/api/fs/upload?destDir={}&relativePath={}&onConflict={on_conflict}", q(&self.project), q(relative_path));
        self.app.inject(Inject::post(url).header("content-type", "application/octet-stream").payload(body.as_bytes().to_vec()))
    }
    async fn upload(&self, relative_path: &str, body: &str, on_conflict: &str) -> InjectResponse {
        self.sent(relative_path, body, on_conflict).await.unwrap()
    }
}

/// onConflict error never replaces what is there: of racing uploads to one name exactly one lands, and a link is never written through
#[rt::test]
async fn on_conflict_error_never_replaces_what_is_there() {
    let h = harness().await;
    let answers = rt::promise::all((0..8).map(|index| h.sent("art/cat.png", &format!("upload {index}"), "error"))).await.unwrap();
    let bodies: Vec<_> = answers.iter().map(|answer| answer.json().unwrap()).collect();
    let (conflicts, landed): (Vec<_>, Vec<_>) = bodies.iter().enumerate().partition(|(_, body)| body["conflict"] == true);
    assert_eq!(landed.len(), 1, "{bodies:?}");
    assert!(conflicts.iter().all(|(_, body)| body["conflictKind"] == "file"));
    // What is on disk is the one upload that said it landed.
    let art = format!("{}/art", h.project);
    assert_eq!(fs::read_file_to_string(&format!("{art}/cat.png")).await.unwrap(), format!("upload {}", landed[0].0));

    // A dangling link at the name is an entry too: kept, not replaced.
    let nowhere = format!("{}/nowhere.png", h.project);
    fs::symlink(&nowhere, &format!("{art}/link.png")).await.unwrap();
    assert_eq!(h.upload("art/link.png", "x", "error").await.json().unwrap()["conflictKind"], "file");
    assert!(fs::read_file(&nowhere).await.is_err());
    let mut names = fs::readdir(&art).await.unwrap();
    names.sort();
    assert_eq!(names, ["cat.png", "link.png"], "no temp file left behind");
    h.app.close().await.unwrap();
}

/// "Keep both" on a link takes a new name beside the link; the link and its target stay as they were
#[rt::test]
async fn keep_both_on_a_link_takes_a_new_name_beside_the_link() {
    let h = harness().await;
    let (art, other) = (format!("{}/art", h.project), format!("{}/other", h.project));
    fs::mkdir(&art, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::mkdir(&other, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&format!("{other}/cat.png"), "target").await.unwrap();
    let links = [("cat.png", format!("{other}/cat.png")), ("dangling.png", format!("{other}/gone.png"))];
    for (name, target) in &links {
        fs::symlink(target, &format!("{art}/{name}")).await.unwrap();
    }

    for (name, target) in &links {
        let kept = h.upload(&format!("art/{name}"), name, "rename").await.json().unwrap();
        let path = kept["path"].as_str().unwrap();
        assert_eq!(path, format!("{art}/{}", kept["name"].as_str().unwrap()));
        assert_eq!(fs::read_file_to_string(path).await.unwrap(), *name);
        assert_eq!(fs::readlink(&format!("{art}/{name}")).await.unwrap(), *target);
    }
    assert_eq!(fs::readdir(&art).await.unwrap().len(), 4);
    assert_eq!(fs::readdir(&other).await.unwrap(), ["cat.png"]);
    assert_eq!(fs::read_file_to_string(&format!("{other}/cat.png")).await.unwrap(), "target");
    h.app.close().await.unwrap();
}

/// a file where the path needs a folder is conflictKind parent; one at the name itself is file
#[rt::test]
async fn a_file_where_the_path_needs_a_folder_is_conflict_kind_parent() {
    let h = harness().await;
    fs::write_file(&format!("{}/art", h.project), "a file named like the folder").await.unwrap();
    let parent = h.upload("art/cat.png", "x", "error").await;
    assert_eq!(parent.status_code, 200);
    assert_eq!(parent.json().unwrap(), json!({ "path": "", "name": "cat.png", "size": 0, "conflict": true, "conflictKind": "parent" }));
    // Told before the body is read: the connection is closed rather than drained.
    assert_eq!(parent.header("connection"), Some("close"));
    assert_eq!(h.upload("art/deeper/cat.png", "x", "rename").await.json().unwrap()["conflictKind"], "parent");
    assert_eq!(h.upload("art", "x", "error").await.json().unwrap()["conflictKind"], "file");
    h.app.close().await.unwrap();
}

/// a terminal upload with a name as long as the disk allows is stored under a name cut before its extension
#[rt::test]
async fn a_terminal_upload_with_a_name_as_long_as_the_disk_allows_is_stored() {
    let sessions = FakeSessions::listing(vec![session(json!({ "id": "s1" }))]);
    let h = harness_with(Services { sessions: Some(sessions), ..Services::default() }).await;
    let cases = [
        (format!("{}.png", "a".repeat(251)), format!("{}.png", "a".repeat(242))),
        (format!("a.{}", "b".repeat(253)), format!("a.{}", "b".repeat(244))),
        ("notes.txt".to_owned(), "notes.txt".to_owned()),
        ("a.txt&name=b.txt".to_owned(), "pasted".to_owned()),
    ];
    for (name, kept) in cases {
        let sent = Inject::post(format!("/api/sessions/s1/upload?name={name}")).header("content-type", "application/octet-stream");
        let res = h.app.inject(sent.payload(b"bytes".to_vec())).await.unwrap();
        assert_eq!(res.status_code, 200, "{}", res.body());
        let stored = res.json().unwrap();
        let (path, stored) = (stored["path"].as_str().unwrap(), stored["name"].as_str().unwrap());
        assert_eq!(fs::read_file_to_string(path).await.unwrap(), "bytes");
        assert_eq!(rt::path::basename(path), stored);
        assert_eq!(stored[9..], kept);
    }
    h.app.close().await.unwrap();
}
