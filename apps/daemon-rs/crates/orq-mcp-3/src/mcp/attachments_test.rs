//! Port of apps/daemon/src/mcp/attachments.test.ts
//!
//! The module under test is `orq-mcp-2`'s; its tests are here because they need this crate's `FakeDaemonApi`.
use super::testing::FakeDaemonApi;
use orq_contracts_1::mcp::daemon_api_contract::{UploadAttachmentMeta, UploadAttachmentResponse};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_2::mcp::attachments::{ATTACHMENT_INPUT_SCHEMA, AttachmentInput, MAX_ATTACHMENTS, UploadInlineAttachmentsOptions, upload_inline_attachments};
use rt::base64;
use rt::fs::MkdirOptions;
use rt::fs::sync::{append_file, chmod, mkdir, readdir, readlink, symlink, truncate, write_file};
use rt::process::{SpawnSyncOptions, exec_file_sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const OVER_10_MIB: i64 = 10 * 1024 * 1024 + 1;

struct Sandbox {
    root: TempDir,
    api: Rc<FakeDaemonApi>,
}

fn sandbox() -> Sandbox {
    let root = temp_dir("mcp-att-");
    root.write("workspaces/acme/api/shot.png", [0x89, 0x50, 0x4e, 0x47]);
    symlink(&root.write("secret.txt", "nope"), &root.join("workspaces/acme/api/link.txt")).unwrap();
    let api = FakeDaemonApi::new();
    api.set_roots(&root.join("workspaces"));
    Sandbox { root, api }
}

impl Sandbox {
    /// A path in the project `acme/api`.
    fn at(&self, name: &str) -> String {
        self.root.join(&format!("workspaces/acme/api/{name}"))
    }
    fn file(&self, name: &str) -> AttachmentInput {
        path(&self.at(name))
    }
    fn secret(&self) -> AttachmentInput {
        path(&self.root.join("secret.txt"))
    }
    /// A file one byte over the images' cap.
    fn big_image(&self) -> AttachmentInput {
        let big = self.at("big.png");
        write_file(&big, "").unwrap();
        truncate(&big, OVER_10_MIB).unwrap();
        path(&big)
    }
    async fn upload(&self, inputs: &[AttachmentInput]) {
        upload(&self.api, inputs).await.unwrap();
    }
    async fn refused(&self, inputs: &[AttachmentInput]) -> ToolError {
        let error = upload(&self.api, inputs).await.expect_err("a refusal");
        error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("{error:?}")).clone()
    }
    /// Each upload's `(name, type, bytes)`.
    fn uploads(&self) -> Vec<(String, Option<String>, Vec<u8>)> {
        self.api.uploads.borrow().iter().map(|u| (u.meta.name.clone(), u.meta.r#type.clone(), u.bytes.to_vec())).collect()
    }
    fn sent(&self) -> Vec<Vec<u8>> {
        self.uploads().into_iter().map(|(_, _, bytes)| bytes).collect()
    }
}

async fn upload(api: &FakeDaemonApi, inputs: &[AttachmentInput]) -> rt::Result<()> {
    upload_inline_attachments(api, "c1", inputs, UploadInlineAttachmentsOptions::default()).await.map(drop)
}
fn path(path: &str) -> AttachmentInput {
    AttachmentInput::Path { path: path.into() }
}
fn inline(name: &str, base64: &str) -> AttachmentInput {
    AttachmentInput::Inline { name: name.into(), base64: base64.into(), mime_type: None }
}
fn typed(name: &str, base64: &str, mime_type: &str) -> AttachmentInput {
    AttachmentInput::Inline { name: name.into(), base64: base64.into(), mime_type: Some(mime_type.into()) }
}
fn uploaded(name: &str, r#type: &str, bytes: &[u8]) -> (String, Option<String>, Vec<u8>) {
    (name.into(), Some(r#type.into()), bytes.to_vec())
}
fn accept(session_id: &str, name: &str, size: usize) -> UploadAttachmentResponse {
    answer(200, json!({ "type": "file", "id": format!("{session_id}-{name}"), "name": name, "sizeBytes": size }))
}
fn answer(status: i64, value: Value) -> UploadAttachmentResponse {
    UploadAttachmentResponse { status, value }
}
fn abc() -> [AttachmentInput; 3] {
    [inline("a.txt", "YQ=="), inline("b.txt", "Yg=="), inline("c.txt", "Yw==")]
}

/// "schema accepts the two shapes and rejects mixed or empty ones"
#[test]
fn schema_accepts_the_two_shapes() {
    let accepts = |input: Value| ATTACHMENT_INPUT_SCHEMA.safe_parse(&input).is_ok();
    assert!(accepts(json!({ "path": "/x/y.png" })));
    assert!(accepts(json!({ "name": "a.txt", "base64": "YQ==" })));
    assert!(!accepts(json!({ "name": "a.txt" })));
    assert!(!accepts(json!({ "path": "/x", "base64": "YQ==" })));
}

/// "uploads a sandbox file and literal base64 bytes with the right metadata in order"
#[rt::test]
async fn uploads_a_file_and_literal_bytes_in_order() {
    let s = sandbox();
    s.upload(&[s.file("shot.png"), inline("notes.txt", "aGVsbG8=")]).await;
    assert_eq!(s.uploads(), [uploaded("shot.png", "image/png", &[0x89, 0x50, 0x4e, 0x47]), uploaded("notes.txt", "text/plain", b"hello")]);
    assert!(s.api.uploads.borrow().iter().all(|u| u.session_id == "c1"));
}

/// "refuses too many files, a path outside the sandbox (incl. a symlink escape), a missing file, bad base64, and oversize"
#[rt::test]
async fn refuses_what_may_not_be_sent() {
    let s = sandbox();
    let too_many = vec![inline("a.txt", "YQ=="); MAX_ATTACHMENTS + 1];
    assert_eq!(s.refused(&too_many).await.code, "INVALID_ARGUMENT");
    assert_eq!(s.refused(&[s.secret()]).await.code, "PATH_NOT_ALLOWED");
    assert_eq!(s.refused(&[s.file("link.txt")]).await.code, "PATH_NOT_ALLOWED");
    assert_eq!(s.refused(&[s.file("missing.txt")]).await.code, "INVALID_ARGUMENT");
    assert_eq!(s.refused(&[inline("x.txt", "not base64!!")]).await.code, "INVALID_ARGUMENT");
    let oversize = s.refused(&[s.big_image()]).await;
    assert_eq!(oversize.code, "INVALID_ARGUMENT");
    assert!(oversize.message.contains("10 MiB"), "{}", oversize.message);
    assert_eq!(s.uploads(), [], "nothing is uploaded when validation fails");
}

/// "attachment extensions cannot supply inherited object properties as MIME types"
#[rt::test]
async fn extensions_supply_no_inherited_properties_as_mime_types() {
    let api = FakeDaemonApi::new();
    upload(&api, &[inline("x.constructor", "YQ=="), inline("x.__proto__", "YQ==")]).await.unwrap();
    assert_eq!(api.uploads.borrow().iter().map(|u| u.meta.r#type.clone()).collect::<Vec<_>>(), [None, None]);
}

/// "a relative path resolves against the sandbox root, as read_file's does"
#[rt::test]
async fn a_relative_path_resolves_against_the_sandbox_root() {
    let s = sandbox();
    assert_eq!(s.refused(&[path("../secret.txt")]).await.code, "PATH_NOT_ALLOWED");
    s.upload(&[path("acme/api/shot.png")]).await;
    assert_eq!(s.uploads(), [uploaded("shot.png", "image/png", b"\x89PNG")]);
}

/// "a mimeType override is read as the host reads it: trimmed, lower-cased, blank meaning absent"
#[rt::test]
async fn a_mime_type_override_is_read_as_the_host_reads_it() {
    let s = sandbox();
    s.upload(&[typed("shot.png", "YQ==", ""), typed("blob", "YQ==", " Image/PNG ")]).await;
    assert_eq!(s.uploads(), [uploaded("shot.png", "image/png", b"a"), uploaded("blob", "image/png", b"a")]);
    let big_image = typed("blob", &base64::encode(vec![0; OVER_10_MIB as usize]), " image/png ");
    let message = s.refused(&[big_image]).await.message;
    assert!(message.contains("10 MiB"), "{message}");
}

/// "an unreadable sandbox file is the caller's error, not an internal one"
#[rt::test]
async fn an_unreadable_file_is_the_callers_error() {
    // As in TS: root reads any file.
    if rt::process::getuid() == 0 {
        return;
    }
    let s = sandbox();
    let locked = s.at("locked.txt");
    write_file(&locked, "x").unwrap();
    chmod(&locked, 0o000).unwrap();
    assert_eq!(s.refused(&[path(&locked)]).await.code, "INVALID_ARGUMENT");
    assert_eq!(s.uploads(), []);
}

/// "nothing is uploaded when a later attachment fails validation"
#[rt::test]
async fn nothing_is_uploaded_when_a_later_attachment_fails() {
    let s = sandbox();
    let then = |bad: AttachmentInput| [inline("ok.txt", "YQ=="), s.file("shot.png"), bad];
    assert_eq!(s.refused(&then(s.secret())).await.code, "PATH_NOT_ALLOWED");
    assert_eq!(s.refused(&then(s.file("missing.txt"))).await.code, "INVALID_ARGUMENT");
    assert_eq!(s.uploads(), []);
}

/// "a path attachment sends the bytes it was validated at, even if the file grows before its upload"
#[rt::test]
async fn a_path_attachment_sends_the_bytes_it_was_validated_at() {
    let s = sandbox();
    let log = s.at("app.log");
    write_file(&log, "12345").unwrap();
    let grown = log.clone();
    s.api.on_upload(move |session_id, meta, bytes| {
        if meta.name == "shot.png" {
            append_file(&grown, "678").unwrap();
        }
        accept(session_id, &meta.name, bytes.len())
    });
    s.upload(&[s.file("shot.png"), path(&log)]).await;
    assert_eq!(s.sent(), [b"\x89PNG".to_vec(), b"12345".to_vec()]);
}

/// "an empty sandbox file uploads as an empty attachment"
#[rt::test]
async fn an_empty_file_uploads_as_an_empty_attachment() {
    let s = sandbox();
    let empty = s.at("empty.txt");
    write_file(&empty, "").unwrap();
    s.upload(&[path(&empty)]).await;
    assert_eq!(s.uploads(), [uploaded("empty.txt", "text/plain", b"")]);
}

/// The files of the sandbox this process has open. The other tests run in this process too, so only these are counted.
fn open_files(s: &Sandbox) -> Vec<String> {
    let fds = readdir("/proc/self/fd").unwrap();
    fds.iter().filter_map(|fd| readlink(&format!("/proc/self/fd/{fd}")).ok()).filter(|target| target.starts_with(s.root.path())).collect()
}

/// "every file opened to validate an attachment is closed again, whatever the outcome"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn every_opened_file_is_closed_again() {
    let s = sandbox();
    let shot = || s.file("shot.png");
    // The count sees an open file: during an upload, both are open.
    let during = Rc::new(RefCell::new(Vec::new()));
    let (seen, root) = (during.clone(), s.root.path().to_owned());
    s.api.on_upload(move |session_id, meta, bytes| {
        let fds = readdir("/proc/self/fd").unwrap();
        let open = fds.iter().filter_map(|fd| readlink(&format!("/proc/self/fd/{fd}")).ok()).filter(|target| target.starts_with(&root)).count();
        seen.borrow_mut().push(open);
        accept(session_id, &meta.name, bytes.len())
    });
    s.upload(&[shot(), shot()]).await;
    assert_eq!(during.take()[0], 2, "both files are open while the first is sent");
    let closed: [String; 0] = [];
    assert_eq!(open_files(&s), closed, "after a success");
    for bad in [path(&s.root.join("workspaces/acme")), s.big_image(), s.secret()] {
        let code = s.refused(&[shot(), bad.clone()]).await.code;
        assert!(code == "INVALID_ARGUMENT" || code == "PATH_NOT_ALLOWED", "{code}");
        assert_eq!(open_files(&s), closed, "after refusing {bad:?}");
    }
    s.api.on_upload(|_, _, _| answer(409, json!({ "error": { "code": "COMMAND_REJECTED", "message": "no" } })));
    assert_eq!(s.refused(&[shot(), shot()]).await.code, "COMMAND_REJECTED");
    assert_eq!(open_files(&s), closed, "after a host refusal");
    s.api.overrides.borrow_mut().upload_attachment =
        Some(Rc::new(|_, _, _| Box::pin(async { Ok(answer(503, json!({ "code": "HOST_UNAVAILABLE", "message": "The agent host is restarting." }))) })));
    assert_eq!(s.refused(&[shot(), shot()]).await.code, "HOST_UNAVAILABLE");
    assert_eq!(open_files(&s), closed, "after a refusal that never read the body");
}

/// "a FIFO in the sandbox is refused at once, never waited on"
#[rt::test]
async fn a_fifo_is_refused_at_once() {
    let s = sandbox();
    let fifo = s.at("pipe.txt");
    exec_file_sync("mkfifo", &[&fifo], SpawnSyncOptions::default()).unwrap();
    // TS records the open's flags; there is no such seam here, so a blocking open, which no writer would ever end, is the failure. The
    // deadline only turns that hang into one: opening the pipe both ways then releases the stranded thread.
    let inputs = [path(&fifo)];
    let Some(refused) = rt::time::timeout(30_000, s.refused(&inputs)).await else {
        let writer = std::fs::OpenOptions::new().read(true).write(true).open(&fifo).unwrap();
        drop(writer);
        panic!("FIFO open must not wait for a writer");
    };
    assert_eq!(refused.code, "INVALID_ARGUMENT");
}

/// "base64 must be canonical: some data, padding only to a multiple of 4, never 4n+1 data characters"
#[rt::test]
async fn base64_must_be_canonical() {
    let s = sandbox();
    for base64 in ["   ", "\n", "==", "AAAAA=", "AAAAA", "YQ=", "YWJj=", "YQ==YQ=="] {
        assert_eq!(s.refused(&[inline("x.txt", base64)]).await.code, "INVALID_ARGUMENT", "{base64:?}");
    }
    assert_eq!(s.uploads(), []);
    s.upload(&[inline("a.txt", "YWI="), inline("b.txt", "YWJj\nZA=="), inline("c.txt", "YWJjZA")]).await;
    assert_eq!(s.sent(), [b"ab".to_vec(), b"abcd".to_vec(), b"abcd".to_vec()]);
}

/// "a host refusal while sending names the attachment it refused, keeping the code and the detail"
#[rt::test]
async fn a_host_refusal_names_the_attachment_it_refused() {
    let s = sandbox();
    // Answers every file, but `name` with the given refusal.
    let refusing = |name: &'static str, status: i64, value: Value| {
        s.api.on_upload(move |session_id, meta, bytes| {
            if meta.name == name { answer(status, value.clone()) } else { accept(session_id, &meta.name, bytes.len()) }
        });
    };
    refusing("b.txt", 400, json!({ "error": { "code": "INVALID_COMMAND", "message": "Attachment exceeds the 50 MiB limit.", "detail": { "limitBytes": 52_428_800 } } }));
    let refused = s.refused(&abc()).await;
    assert_eq!((refused.code.as_str(), refused.message.as_str()), ("INVALID_COMMAND", "attachments[1]: Attachment exceeds the 50 MiB limit."));
    assert_eq!(rt::json::to_value(&refused.detail), json!({ "limitBytes": 52_428_800 }));
    let names: Vec<String> = s.uploads().into_iter().map(|(name, _, _)| name).collect();
    assert_eq!(names, ["a.txt", "b.txt"], "a refusal stops the sends");
    // A refusal naming no code takes the fallback, and an answer without a reference is INTERNAL: both still name the file.
    refusing("b.txt", 500, Value::Null);
    let refused = s.refused(&abc()).await;
    assert_eq!((refused.code.as_str(), refused.message.as_str()), ("HOST_UNAVAILABLE", "attachments[1]: Attachment upload failed."));
    refusing("c.txt", 200, json!({ "type": "file" }));
    let refused = s.refused(&abc()).await;
    assert_eq!((refused.code.as_str(), refused.message.as_str()), ("INTERNAL", "attachments[2]: the host did not return an attachment reference."));
}

/// "a seam that rejects (any DaemonApi) still names the attachment: HOST_UNAVAILABLE, its cause logged and never echoed"
#[rt::test]
async fn a_seam_that_rejects_still_names_the_attachment() {
    let s = sandbox();
    let sent = Rc::new(RefCell::new(Vec::new()));
    let names = sent.clone();
    s.api.overrides.borrow_mut().upload_attachment = Some(Rc::new(move |session_id: String, meta: UploadAttachmentMeta, bytes| {
        let names = names.clone();
        Box::pin(async move {
            let mut chunks = bytes.iter();
            while let Some(chunk) = chunks.next().await {
                chunk?;
            }
            names.borrow_mut().push(meta.name.clone());
            if meta.name == "b.txt" {
                return Err(rt::Error::new("connect ENOENT /var/lib/orquester/daemon/agent-host.sock"));
            }
            Ok(accept(&session_id, &meta.name, 1))
        })
    }));
    let refused = s.refused(&abc()).await;
    assert_eq!((refused.code.as_str(), refused.message.as_str()), ("HOST_UNAVAILABLE", "attachments[1]: Attachment upload failed."));
    assert_eq!(sent.take(), ["a.txt", "b.txt"], "a failed send stops the rest");

    // A seam that rejects with a coded error keeps its code and message, and gains the index.
    s.api.overrides.borrow_mut().upload_attachment =
        Some(Rc::new(|_, _, _| Box::pin(async { Err(ToolError::new("UPLOAD_TOO_LARGE", "Attachment exceeds the upload limit.").into()) })));
    let refused = s.refused(&abc()[..1]).await;
    assert_eq!((refused.code.as_str(), refused.message.as_str()), ("UPLOAD_TOO_LARGE", "attachments[0]: Attachment exceeds the upload limit."));
}
