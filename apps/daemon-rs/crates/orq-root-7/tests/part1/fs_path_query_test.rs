//! Port of apps/daemon/src/fs-path-query.test.ts
//!
//! The `/api/fs/*` GET routes accept the target path either as plain `?path=` or as base64url `?p=`. The encoded spelling exists because
//! browser ad blockers filter on the raw URL string: a file under `banners/` or named `*_300x250.jpg` matches EasyList and the request dies
//! client-side with ERR_BLOCKED_BY_CLIENT before it ever reaches the daemon.
use crate::support::{LOCAL, call, q, resolved, server};
use fastify::{Fastify, Query};
use orq_root_2::zip::resolve_zip_tool;
use orq_root_5::fs_path_query::fs_path_from_query;
use orq_root_7::daemon_index::Services;
use rt::fetch::RequestInit;
use rt::fs;
use rt::testing::{TempDir, temp_dir};

fn b64url(text: impl AsRef<[u8]>) -> String {
    rt::base64::encode_url(text)
}
/// What the route reads of a query with these fields.
fn read(fields: &[(&str, &str)]) -> Option<String> {
    let text: Vec<String> = fields.iter().map(|(name, value)| format!("{name}={}", q(value))).collect();
    fs_path_from_query(&Query::parse(&text.join("&")))
}

/// fsPathFromQuery: `p` decodes base64url UTF-8, `path` is the plain fallback
#[rt::test]
async fn p_decodes_base64url_utf8_and_path_is_the_plain_fallback() {
    let spanish = "/ws/diseños/muestras/en-300x250-Diseño_ÉN.jpg";
    assert_eq!(read(&[("p", &b64url(spanish))]).as_deref(), Some(spanish));
    assert_eq!(read(&[("path", spanish)]).as_deref(), Some(spanish));
    // `p` wins when both are present: a client that sends the encoded form meant it, and a plaintext `path` beside it is the thing filters
    // key on.
    assert_eq!(read(&[("p", &b64url("/a")), ("path", "/b")]).as_deref(), Some("/a"));
    assert_eq!(read(&[]), None);
    // `?path=/a&path=/b` names no one path.
    assert_eq!(read(&[("path", "/a"), ("path", "/b")]), None);
}

/// fsPathFromQuery: a malformed `p` is unusable (never partially decoded)
#[rt::test]
async fn a_malformed_p_is_unusable() {
    for bad in ["", "not base64url!", "abc=", "/ws/x", "a b", "%2F"] {
        assert_eq!(read(&[("p", bad)]), None, "{bad:?}");
    }
    // A malformed `p` does not fall through to `path`: the client chose one spelling, and silently reading the other would hide a broken encoder.
    assert_eq!(read(&[("p", "abc="), ("path", "/plain")]), None);
    // Decoded bytes that are not valid UTF-8 are rejected too.
    assert_eq!(read(&[("p", &b64url([0xff, 0xfe]))]), None);
}

struct Harness {
    app: Fastify,
    workspaces_dir: String,
    _root: TempDir,
}
async fn harness() -> Harness {
    let root = temp_dir("orquester-fs-path-query-");
    let workspaces_dir = root.join("workspaces");
    fs::mkdir(&workspaces_dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let app = server(resolved(&root.join("daemon"), &workspaces_dir), Services::default(), LOCAL);
    Harness { app, workspaces_dir, _root: root }
}

/// /api/fs/raw and /api/fs/download serve a file addressed by base64url `p`
#[rt::test]
async fn raw_and_download_serve_a_file_addressed_by_base64url_p() {
    let h = harness().await;
    let dir = format!("{}/ws/proj/superfunbox-banners", h.workspaces_dir);
    fs::mkdir(&dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let file = format!("{dir}/en-300x250-Diseño_EN_1_300x250.jpg");
    let bytes = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46];
    fs::write_file(&file, bytes).await.unwrap();

    let raw = call(&h.app, "GET", &format!("/api/fs/raw?p={}", b64url(&file))).await;
    assert_eq!(raw.status_code, 200);
    assert_eq!(raw.raw_payload, bytes[..]);

    let download = call(&h.app, "GET", &format!("/api/fs/download?p={}", b64url(&file))).await;
    assert_eq!(download.status_code, 200);
    assert_eq!(download.raw_payload, bytes[..]);
    assert!(download.header("content-disposition").unwrap().contains("attachment"));

    // The plain spelling still works (older bundles, curl, scripts).
    let plain = call(&h.app, "GET", &format!("/api/fs/raw?path={}", q(&file))).await;
    assert_eq!(plain.status_code, 200);
    assert_eq!(plain.raw_payload, bytes[..]);
    h.app.close().await.unwrap();
}

/// /api/fs GET routes: a malformed `p` is a 400, and `p` cannot escape the sandbox
#[rt::test]
async fn a_malformed_p_is_a_400_and_p_cannot_escape_the_sandbox() {
    let h = harness().await;
    let dir = format!("{}/ws/proj", h.workspaces_dir);
    fs::mkdir(&dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&format!("{dir}/a.txt"), "hello").await.unwrap();

    for route in ["/api/fs", "/api/fs/files", "/api/fs/read", "/api/fs/raw", "/api/fs/archive", "/api/fs/download"] {
        let res = call(&h.app, "GET", &format!("{route}?p=abc=")).await;
        assert_eq!(res.status_code, 400, "{route}");
        assert_eq!(res.json().unwrap()["code"], "INVALID_REQUEST", "{route}");
    }
    assert_eq!(call(&h.app, "GET", "/api/fs/parquet?p=abc=").await.status_code, 400);
    assert_eq!(call(&h.app, "GET", "/api/fs/search?p=abc=&q=x").await.status_code, 400);

    // Encoding is not a bypass: the decoded path goes through the same sandbox.
    let outside = call(&h.app, "GET", &format!("/api/fs/read?p={}", b64url("/etc/passwd"))).await;
    assert_eq!(outside.status_code, 403);
    assert_eq!(outside.json().unwrap()["code"], "FS_FORBIDDEN");

    assert_eq!(call(&h.app, "GET", &format!("/api/fs?p={}", b64url(&dir))).await.status_code, 200);
    let read = call(&h.app, "GET", &format!("/api/fs/read?p={}", b64url(format!("{dir}/a.txt")))).await;
    assert_eq!(read.status_code, 200);
    assert_eq!(read.json().unwrap()["content"], "hello");
    h.app.close().await.unwrap();
}

/// /api/fs/read answers the first megabyte of a file larger than memory can hold
#[rt::test]
async fn read_answers_the_first_megabyte_of_a_file_larger_than_memory_can_hold() {
    let h = harness().await;
    let file = format!("{}/huge.log", h.workspaces_dir);
    let size = 3 * 1024_i64.pow(3);
    fs::write_file(&file, "start").await.unwrap();
    fs::truncate(&file, size).await.unwrap(); // sparse

    let read = call(&h.app, "GET", &format!("/api/fs/read?p={}", b64url(&file))).await;
    assert_eq!(read.status_code, 200);
    let body = read.json().unwrap();
    assert_eq!((&body["path"], &body["size"], &body["truncated"]), (&file.into(), &size.into(), &true.into()));
    let content = body["content"].as_str().unwrap();
    assert_eq!(content.len(), 1024 * 1024);
    assert!(content.starts_with("start"));
    h.app.close().await.unwrap();
}

/// /api/fs/download: a folder zip the tool could not finish is a failed transfer, not a complete 200
#[rt::test]
async fn a_folder_zip_the_tool_could_not_finish_is_a_failed_transfer() {
    if rt::process::getuid() == 0 || resolve_zip_tool().is_none() {
        return;
    }
    let h = harness().await;
    let dir = format!("{}/ws/proj", h.workspaces_dir);
    fs::mkdir(&dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&format!("{dir}/a.txt"), "a").await.unwrap();
    let locked = format!("{dir}/locked.txt");
    fs::write_file(&locked, "b").await.unwrap();
    h.app.listen((0, "127.0.0.1")).await.unwrap();
    let url = format!("http://127.0.0.1:{}/api/fs/download?p={}", h.app.server().port(), b64url(&dir));
    let download = async || rt::fetch(url.clone(), RequestInit::default()).await?.bytes().await;
    assert!(download().await.unwrap().starts_with(b"PK"));
    fs::chmod(&locked, 0).await.unwrap();
    assert!(download().await.is_err());
    h.app.close().await.unwrap();
}
