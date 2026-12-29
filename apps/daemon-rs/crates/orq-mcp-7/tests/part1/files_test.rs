//! Port of apps/daemon/src/mcp/tools/files.test.ts
use crate::assert_matches_re;
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::{BoxOs, box_path_map_for, host_to_box_path};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::fs::FsSandboxError;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, ListFilesEntry, ListFilesEntryKind, ListFilesResult};
use orq_mcp_3::mcp::fs_tools::{DEFAULT_READ_BYTES, FsTools, FsToolsOptions, MAX_READ_BYTES};
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ThreadCaller};
use orq_mcp_tools_4::mcp::tools::files::files_family;
use rt::Result;
use rt::fs::{MkdirOptions, sync};
use serde_json::{Value, json};
use std::rc::Rc;

fn read_file() -> AnyOrquesterTool {
    files_family().iter().find(|tool| tool.name == "read_file").unwrap().clone()
}

/// A fake daemon with the real file reads over `fsRoot` (InjectDaemonApi's, through FsTools).
struct Harness {
    root: Root,
    sandbox: String,
    api: Rc<FakeDaemonApi>,
}
impl Harness {
    fn new() -> Self {
        let root = Root::new("mcp-file-tools-", &["workspaces/acme/api"]);
        let sandbox = root.join("workspaces");
        let api = FakeDaemonApi::new();
        api.set_roots(&sandbox);
        let fs = |api: &FakeDaemonApi| Rc::new(FsTools::new(FsToolsOptions { fs_root: api.fs_root(), boxes: None }));
        let (listing, reading) = (fs(&api), fs(&api));
        let mut optional = api.optional.borrow_mut();
        optional.list_directory = Some(Rc::new(move |path| {
            let fs = listing.clone();
            Box::pin(async move { fs.list_files(&path).await })
        }));
        optional.read_file_range = Some(Rc::new(move |path, window| {
            let fs = reading.clone();
            Box::pin(async move { fs.read_file_window(&path, window).await })
        }));
        drop(optional);
        Self { root, sandbox, api }
    }
    fn at(&self, relative: &str) -> String {
        format!("{}/{relative}", self.sandbox)
    }
    /// Its directory exists.
    fn write(&self, relative: &str, data: &str) {
        self.root.write(&format!("workspaces/{relative}"), data);
    }
    fn mkdir(&self, relative: &str) {
        sync::mkdir(&self.at(relative), MkdirOptions::RECURSIVE).unwrap();
    }
    /// `read_file` as the executor runs it: arguments parsed (defaults applied), then `run`.
    async fn try_call(&self, args: Value) -> Result<Value> {
        run_tool(&read_file(), &self.api, EXTERNAL, args).await
    }
    async fn call(&self, args: Value) -> Value {
        self.try_call(args).await.unwrap()
    }
    /// Page through a file the way a caller is told to: from `nextOffset` until truncated is false.
    async fn read_all(&self, path: &str) -> String {
        let (mut text, mut offset) = (String::new(), 0);
        for page in 1.. {
            let read = self.call(json!({ "path": path, "offset": offset })).await;
            assert!(bytes(&read) <= 60_000, "page {page} is {} bytes", bytes(&read));
            text.push_str(read["text"].as_str().unwrap());
            if !rt::json::truthy(&read["truncated"]) {
                assert_eq!(read.get("nextOffset"), None);
                break;
            }
            let next = next_offset(&read);
            assert!(next > offset, "every page advances");
            offset = next;
        }
        text
    }
    fn chat(&self) -> ThreadCaller {
        ThreadCaller { runtime_mode: RuntimeMode::Auto, ..chat_of(&self.at("acme/api")) }
    }
    /// One read_file call through the executor (the gate, then run), no approval port.
    async fn chat_read(&self, caller: ThreadCaller, path: &str) -> CallToolResult {
        execute(&approvals(None), &self.api, caller, "read_file", json!({ "path": path })).await
    }
}

#[track_caller]
fn next_offset(read: &Value) -> i64 {
    read["nextOffset"].as_i64().unwrap()
}
/// The entries' names.
#[track_caller]
fn names(listing: &Value) -> Vec<&str> {
    listing["entries"].as_array().unwrap().iter().map(|entry| entry["name"].as_str().unwrap()).collect()
}

/// read_file on a directory lists it (list_files' successor) inside one result: the first entries by name, truncated:true
#[rt::test]
async fn a_directory_is_listed_inside_one_result() {
    let h = Harness::new();
    // 400 names of ~200 bytes: about 95 KB of entries, well under the 500-entry cap but over one result.
    let all: Vec<String> = (0..400).map(|i| format!("{i:03}-{}", "n".repeat(196))).collect();
    for name in &all {
        h.write(&format!("acme/api/{name}"), "");
    }
    let listing = h.call(json!({ "path": h.at("acme/api") })).await;
    assert_eq!((&listing["kind"], &listing["truncated"]), (&json!("directory"), &json!(true)));
    let kept = names(&listing);
    assert!(!kept.is_empty() && kept.len() < all.len(), "{} entries kept", kept.len());
    assert_eq!(kept, all[..kept.len()]);
    assert!(bytes(&listing) <= 60_000, "{} bytes", bytes(&listing));
}

/// read_file on a directory: the listing's other fields count against the one result too, whatever the length of the names
#[rt::test]
async fn a_listings_other_fields_count_too() {
    let h = Harness::new();
    for length in 85..=130 {
        h.api.optional.borrow_mut().list_directory = Some(Rc::new(move |path| {
            let entry = ListFilesEntry { name: "n".repeat(length), kind: ListFilesEntryKind::File, size: 0 };
            Box::pin(async move { Ok(ListFilesResult { path, entries: vec![entry; 500], truncated: false }) })
        }));
        let listing = h.call(json!({ "path": "acme" })).await;
        assert!((59_001..=60_000).contains(&bytes(&listing)), "names of {length}: {} bytes", bytes(&listing));
    }
}

/// read_file shortens a default window that would not fit one result, and paging from nextOffset reads the file exactly
#[rt::test]
async fn a_default_window_is_shortened_to_fit() {
    let h = Harness::new();
    // ~200 KB of source-like text: a 64 KiB window of it is well over one result once JSON-escaped.
    let content: String =
        (0..3000).map(|i| format!("export const value{i} = \"quoted \\\"text\\\" with a backslash \\\\ and a tab\t\";\n")).collect();
    assert!(content.len() as i64 > 3 * DEFAULT_READ_BYTES);
    h.write("big.ts", &content);
    let first = h.call(json!({ "path": "big.ts" })).await;
    assert_eq!(first["truncated"], true);
    let next = next_offset(&first);
    assert!(next < DEFAULT_READ_BYTES, "the window was shortened");
    assert_eq!(first["text"], content[..next as usize]);
    assert!(bytes(&first) <= 60_000);
    assert!(h.read_all("big.ts").await == content);
}

/// read_file stays inside one result even for escape-heavy text and the largest window
#[rt::test]
async fn escape_heavy_text_stays_inside_one_result() {
    let h = Harness::new();
    // Control characters cost six bytes each once JSON-escaped (no NUL, so the file is still text).
    let content: String = (0..40_000u32).map(|i| format!("{}\"\\", char::from_u32(1 + i % 31).unwrap())).collect();
    h.write("ctl.txt", &content);
    let read = h.call(json!({ "path": "ctl.txt", "maxBytes": MAX_READ_BYTES })).await;
    assert_eq!(read["truncated"], true);
    assert!(bytes(&read) <= 60_000, "{} bytes", bytes(&read));
    assert_eq!(read["text"], content[..next_offset(&read) as usize]);
    assert!(h.read_all("ctl.txt").await == content);
}

/// read_file never splits a character: nextOffset is where the page's text ends, and the pages concatenate byte-exactly
#[rt::test]
async fn a_character_is_never_split() {
    let h = Harness::new();
    // 65 536 is not a multiple of 3, so the default window ends inside a character; the result cap shortens it too.
    let content = "語".repeat(50_000);
    h.write("cjk.txt", &content);
    let first = h.call(json!({ "path": "cjk.txt" })).await;
    assert_eq!(first["truncated"], true);
    assert_eq!(next_offset(&first) % 3, 0, "the window ended on a character boundary");
    let text = first["text"].as_str().unwrap();
    assert_eq!(text.len() as i64, next_offset(&first), "nextOffset is offset + the bytes consumed");
    assert!(!text.contains('\u{fffd}'));
    assert_eq!(first.get("consumed"), None, "nextOffset says it; the result has no second field for it");
    assert!(h.read_all("cjk.txt").await == content, "byte-exact");
    let small = h.call(json!({ "path": "cjk.txt", "offset": 3, "maxBytes": 10 })).await;
    assert_eq!((&small["text"], &small["nextOffset"]), (&json!("語語語"), &json!(12)));
}

// Unified MCP: chat callers read inside project directories only

/// read_file for a chat: a path inside its project reads (relative to its directory); a directory lists; outside every project is PERMISSION_DENIED
#[rt::test]
async fn a_chat_reads_inside_projects_only() {
    let h = Harness::new();
    h.mkdir("acme/api/src");
    h.write("acme/api/src/a.ts", "export const a = 1;\n");
    h.write("acme/notes.txt", "beside the projects");
    h.write("root.txt", "at the sandbox root");
    h.root.write("outside.txt", "outside the sandbox");
    sync::symlink(&h.at("acme/notes.txt"), &h.at("acme/api/link.txt")).unwrap();

    let relative = ok(&h.chat_read(h.chat(), "src/a.ts").await);
    assert_eq!(relative["text"], "export const a = 1;\n");
    let from_subdir = h.chat_read(ThreadCaller { cwd: h.at("acme/api/src"), ..h.chat() }, "a.ts").await;
    assert_eq!(body(&from_subdir)["text"], "export const a = 1;\n", "relative to the chat's working directory");
    let listing = body(&h.chat_read(h.chat(), ".").await);
    assert_eq!(listing["kind"], "directory");
    assert_eq!(names(&listing), ["link.txt", "src"]);

    let beside = [h.at("acme/notes.txt"), h.at("acme"), h.at("root.txt"), h.sandbox.clone(), h.root.join("outside.txt")];
    for path in beside.iter().map(String::as_str).chain(["../notes.txt", "link.txt"]) {
        assert_eq!(code(&h.chat_read(h.chat(), path).await), "PERMISSION_DENIED", "{path}");
    }
}

/// read_file for a chat in a Windows box: its C:\orq\… and backslash paths read the host file; another drive is refused; a host chat's backslash is a filename character
#[rt::test]
async fn a_windows_box_chat_spells_paths_its_way() {
    let h = Harness::new();
    h.mkdir("acme/api/src");
    h.write("acme/api/src/a.ts", "export const a = 1;\n");
    h.write("acme/api/src\\b.ts", "a backslash in its name");
    let box_paths = box_path_map_for(BoxOs::Win32);
    let boxed = host_to_box_path(&box_paths, &h.at("acme/api/src/a.ts")).unwrap();
    let windows = ThreadCaller { box_paths: Some(box_paths), ..h.chat() };
    let slashed = boxed[2..].replace('\\', "/");
    for path in ["src\\a.ts".into(), boxed, format!("c:{slashed}"), format!("/c{slashed}"), format!("/cygdrive/C{slashed}")] {
        assert_eq!(body(&h.chat_read(windows.clone(), &path).await)["text"], "export const a = 1;\n", "{path}");
    }
    let above = format!("{}a.ts", "..\\".repeat(20));
    for path in ["D:\\acme\\api\\src\\a.ts", "C:\\Users\\me\\a.ts", &above, &format!("/d{slashed}"), "/c/Users/me/a.ts"] {
        assert_eq!(code(&h.chat_read(windows.clone(), path).await), "PERMISSION_DENIED", "{path}");
    }
    assert_eq!(body(&h.chat_read(h.chat(), "src\\b.ts").await)["text"], "a backslash in its name");
}

/// read_file for a chat: another project's content follows the gate (same workspace under auto: allowed; another workspace: a card, refused without a port)
#[rt::test]
async fn another_projects_content_follows_the_gate() {
    let h = Harness::new();
    h.mkdir("acme/web");
    h.mkdir("beta/app");
    h.write("acme/web/x.txt", "same workspace");
    h.write("beta/app/y.txt", "other workspace");
    let (web, beta) = (h.at("acme/web/x.txt"), h.at("beta/app/y.txt"));
    assert_eq!(body(&h.chat_read(h.chat(), &web).await)["text"], "same workspace");
    // Below auto a same-workspace content read needs a card.
    refused(&h.chat_read(ThreadCaller { runtime_mode: RuntimeMode::ApprovalRequired, ..h.chat() }, &web).await, "PERMISSION_DENIED");
    assert_matches_re!(refused(&h.chat_read(h.chat(), &beta).await, "PERMISSION_DENIED"), r"approval");
    let full = h.chat_read(ThreadCaller { runtime_mode: RuntimeMode::FullAccess, ..h.chat() }, &beta).await;
    assert_eq!(body(&full)["text"], "other workspace");
}

/// read_file for an external caller keeps the sandbox rule only: relative to the sandbox root, anywhere inside it
#[rt::test]
async fn an_external_caller_keeps_the_sandbox_rule_only() {
    let h = Harness::new();
    h.write("root.txt", "at the sandbox root");
    assert_eq!(h.call(json!({ "path": "root.txt" })).await["text"], "at the sandbox root");
    assert!(h.try_call(json!({ "path": "../escape.txt" })).await.unwrap_err().is::<FsSandboxError>());
    // Without the DaemonApi file reads (a bare double) the tool says so instead of reaching for the disk itself.
    let bare = run_tool(&read_file(), &FakeDaemonApi::new(), EXTERNAL, json!({ "path": "root.txt", "offset": 0, "maxBytes": 10 })).await;
    assert_eq!(error_code(bare), "UNAVAILABLE");
}
