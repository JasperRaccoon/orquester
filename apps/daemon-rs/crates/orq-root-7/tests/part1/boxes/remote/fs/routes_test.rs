//! Port of apps/daemon/src/boxes/remote/fs/routes.test.ts
//!
//! Every /api/fs route for a path inside a box project, through `create_server` (inject only, nothing listens). The project's host stub stays
//! EMPTY: every file lives on the "box disk" (`box_disk_connection`), so an answer can only have come through the box link.
use crate::desktops::http_routes_test::Desktops;
use crate::support::{FakeSessions, LOCAL, call, q, resolved, send, server};
use async_trait::async_trait;
use fastify::{Fastify, Inject, InjectResponse};
use orq_api_5::api_pkg::{BoxOs, BoxPathMap, host_to_box_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxProcessExt};
use orq_boxes_client_1::boxes::testing::LocalRequest;
use orq_boxes_remote_2::boxes::remote::fs::test_box::{
    BoxDiskConnection, BoxDiskOptions, FakeBoxRegistry, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry,
};
use orq_root_2::archive::on_path;
use orq_root_7::daemon_index::{BrowserTabs, Services};
use rt::crypto::random_bytes;
use rt::fs::MkdirOptions;
use rt::json::Value;
use rt::path::{dirname, join};
use rt::process::{SpawnSyncOptions, exec_file_sync};
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

const PARQUET_FIXTURE: &str = concat!(
    "UEFSMRUAFdQBFdQBLBUyFQAVBhUGHAAAAAIAAAAyAQAAAAABAAAAAgAAAAMAAAAEAAAABQAAAAYAAAAHAAAACAAAAAkAAAAKAAAACwAAAAwAAAANAAAADgAAAA8AAAAQAAAAEQAAABIA",
    "AAATAAAAFAAAABUAAAAWAAAAFwAAABgAAAAVABWABBWABCwVMhUAFQYVBhwAAAACAAAAMgEGAAAAcm93LTAwBgAAAHJvdy0wMQYAAAByb3ctMDIGAAAAcm93LTAzBgAAAHJvdy0wNAYA",
    "AAByb3ctMDUGAAAAcm93LTA2BgAAAHJvdy0wNwYAAAByb3ctMDgGAAAAcm93LTA5BgAAAHJvdy0xMAYAAAByb3ctMTEGAAAAcm93LTEyBgAAAHJvdy0xMwYAAAByb3ctMTQGAAAAcm93",
    "LTE1BgAAAHJvdy0xNgYAAAByb3ctMTcGAAAAcm93LTE4BgAAAHJvdy0xOQYAAAByb3ctMjAGAAAAcm93LTIxBgAAAHJvdy0yMgYAAAByb3ctMjMGAAAAcm93LTI0FQAV1AEV1AEsFTIV",
    "ABUGFQYcAAAAAgAAADIBGQAAABoAAAAbAAAAHAAAAB0AAAAeAAAAHwAAACAAAAAhAAAAIgAAACMAAAAkAAAAJQAAACYAAAAnAAAAKAAAACkAAAAqAAAAKwAAACwAAAAtAAAALgAAAC8A",
    "AAAwAAAAMQAAABUAFYAEFYAELBUyFQAVBhUGHAAAAAIAAAAyAQYAAAByb3ctMjUGAAAAcm93LTI2BgAAAHJvdy0yNwYAAAByb3ctMjgGAAAAcm93LTI5BgAAAHJvdy0zMAYAAAByb3ct",
    "MzEGAAAAcm93LTMyBgAAAHJvdy0zMwYAAAByb3ctMzQGAAAAcm93LTM1BgAAAHJvdy0zNgYAAAByb3ctMzcGAAAAcm93LTM4BgAAAHJvdy0zOQYAAAByb3ctNDAGAAAAcm93LTQxBgAA",
    "AHJvdy00MgYAAAByb3ctNDMGAAAAcm93LTQ0BgAAAHJvdy00NQYAAAByb3ctNDYGAAAAcm93LTQ3BgAAAHJvdy00OAYAAAByb3ctNDkVBBk8NQAYBnNjaGVtYRUEABUCJQIYAmlkABUM",
    "JQIYBG5hbWUlAEwcAAAAFmQZLBksJgAcFQIZJQYAGRgCaWQVABYyFv4BFv4BJghJHBUAFQAVAgA8KQYZJgAyAAAAJgAcFQwZJQYAGRgEbmFtZRUAFjIWqgQWqgQmhgJJHBUAFQAVAgA8",
    "FqwCGQYZJgAyAAAAFqgGFjImCBaoBgAZLCYAHBUCGSUGABkYAmlkFQAWMhb+ARb+ASawBkkcFQAVABUCADwpBhkmADIAAAAmABwVDBklBgAZGARuYW1lFQAWMhaqBBaqBCauCEkcFQAV",
    "ABUCADwWrAIZBhkmADIAAAAWqAYWMiawBhaoBgAoIHBhcnF1ZXQtY3BwLWFycm93IHZlcnNpb24gMjUuMC4wGSwcAAAcAAAANgEAAFBBUjE=",
);

/// A project has no browser tabs to close.
pub struct NoBrowsers;
#[async_trait(?Send)]
impl BrowserTabs for NoBrowsers {
    async fn close_for_project(self: Rc<Self>, _: &[&str]) -> Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Options {
    windows: bool,
    /// The box's PATH.
    path: Option<String>,
}

struct Harness {
    root: TempDir,
    workspaces_dir: String,
    /// The box project's host path (an empty stub on the host).
    project_path: String,
    box_project: String,
    connection: Rc<BoxDiskConnection>,
    registry: Rc<FakeBoxRegistry>,
    sessions: Rc<FakeSessions>,
    app: Fastify,
}

async fn harness(options: Options) -> Harness {
    let root = temp_dir("orq-boxfs-");
    let real = fs::realpath(root.path()).await.unwrap();
    let workspaces_dir = join(&[&real, "workspaces"]);
    let project_path = join(&[&workspaces_dir, "acme", "engine"]);
    fs::mkdir(&project_path, MkdirOptions::RECURSIVE).await.unwrap();
    let disk = join(&[&real, "box-disk"]);
    fs::mkdir(&disk, MkdirOptions::RECURSIVE).await.unwrap();
    let map = if options.windows { BoxPathMap::WindowsPrefix { prefix: "C:\\orq".into() } } else { BoxPathMap::Identity };
    let box_path = host_to_box_path(&map, &project_path).unwrap();
    let connection = box_disk_connection(BoxDiskOptions {
        disk,
        windows: options.windows,
        env: options.path.map(|path| [("PATH".to_owned(), path)].into()),
        arg_roots: vec![box_path.clone()],
        ..BoxDiskOptions::default()
    });
    let box_project = connection.local(&box_path);
    fs::mkdir(&box_project, MkdirOptions::RECURSIVE).await.unwrap();
    let registry = fake_box_registry(FakeBoxRegistryOptions {
        project_path: project_path.clone(),
        connection: Some(connection.clone()),
        ..FakeBoxRegistryOptions::default()
    });
    let sessions = Rc::new(FakeSessions::default());
    let services = Services {
        box_registry: Some(registry.clone()),
        sessions: Some(sessions.clone()),
        browsers: Some(Rc::new(NoBrowsers)),
        desktops: Some(Rc::new(Desktops::default())),
        ..Services::default()
    };
    let app = server(resolved(&join(&[&real, "daemon"]), &workspaces_dir), services, LOCAL);
    Harness { root, workspaces_dir, project_path, box_project, connection, registry, sessions, app }
}

impl Harness {
    /// The local path of a box project file (relative path).
    fn local(&self, rel: &str) -> String {
        join(&[&self.box_project, rel])
    }
    /// The host path of a box project file (relative path).
    fn host(&self, rel: &str) -> String {
        join(&[&self.project_path, rel])
    }
    /// Write a file in the box project (relative path); its host path.
    async fn put(&self, rel: &str, content: impl AsRef<[u8]>) -> String {
        fs::mkdir(&dirname(&self.local(rel)), MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&self.local(rel), content.as_ref()).await.unwrap();
        self.host(rel)
    }
    /// Read a file from the box project (relative path).
    async fn read_box(&self, rel: &str) -> Vec<u8> {
        fs::read_file(&self.local(rel)).await.unwrap().to_vec()
    }
    /// `GET <route>?path=<path><rest>`.
    async fn get(&self, route: &str, path: &str, rest: &str) -> InjectResponse {
        call(&self.app, "GET", &format!("{route}?path={}{rest}", q(path))).await
    }
    async fn delete(&self, path: &str) -> InjectResponse {
        call(&self.app, "DELETE", &format!("/api/fs?path={}", q(path))).await
    }
    async fn upload(&self, dest_dir: &str, relative_path: &str, on_conflict: Option<&str>, payload: impl Into<Vec<u8>>) -> InjectResponse {
        let conflict = on_conflict.map_or_else(String::new, |on_conflict| format!("&onConflict={on_conflict}"));
        let url = format!("/api/fs/upload?destDir={}&relativePath={}{conflict}", q(dest_dir), q(relative_path));
        self.app.inject(Inject::post(url).header("content-type", "application/octet-stream").payload(payload.into())).await.unwrap()
    }
    async fn host_stub_is_empty(&self) {
        assert!(fs::readdir(&self.project_path).await.unwrap().is_empty(), "the host stub of the box project stays empty");
    }
    /// The commands the box ran.
    fn ran(&self) -> Vec<String> {
        self.connection.execs.borrow().iter().map(|exec| exec.command.clone()).collect()
    }
    /// Lays `over` on the box's requests: it is given the request below it.
    fn wrap_requests(&self, over: impl FnOnce(LocalRequest) -> LocalRequest) -> LocalRequest {
        let below = self.connection.request.borrow().clone();
        self.connection.request.replace(over(below.clone()));
        below
    }
}

fn json_of(response: &InjectResponse) -> Value {
    response.json().unwrap_or_else(|_| panic!("{}", response.body()))
}
fn code_of(response: &InjectResponse) -> Value {
    json_of(response)["code"].clone()
}
/// `field` of every entry of `body[list]`.
fn strings(list: &Value, field: &str) -> Vec<String> {
    list.as_array().unwrap().iter().map(|entry| entry[field].as_str().unwrap().to_owned()).collect()
}
fn run(command: &str, args: &[&str], cwd: &str) {
    exec_file_sync(command, args, SpawnSyncOptions { cwd: Some(cwd.into()), ..SpawnSyncOptions::default() }).unwrap();
}

/// A PATH directory holding links to the named tools only.
async fn path_with(tools: &[&str]) -> TempDir {
    let dir = temp_dir("orq-boxfs-path-");
    for tool in tools {
        let path = rt::env::get("PATH").unwrap_or_default();
        let binary = path.split(':').map(|entry| join(&[entry, tool])).find(|candidate| fs::sync::exists(candidate));
        if let Some(binary) = binary {
            fs::symlink(&binary, &dir.join(tool)).await.unwrap();
        }
    }
    dir
}
/// A box whose PATH holds only `tools`.
async fn harness_with_tools(tools: &[&str]) -> (Harness, TempDir) {
    let path = path_with(tools).await;
    (harness(Options { path: Some(path.path().to_owned()), ..Options::default() }).await, path)
}

// --- list, read, raw ---

/// GET /api/fs lists a box directory with host paths
#[rt::test]
async fn get_fs_lists_a_box_directory_with_host_paths() {
    let h = harness(Options::default()).await;
    h.put("src/main.ts", "export {};\n").await;
    h.put("README.md", "# hi\n").await;
    let res = h.get("/api/fs", &h.project_path, "").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let body = json_of(&res);
    assert_eq!(body["path"], h.project_path.as_str());
    assert_eq!(body["parent"], join(&[&h.workspaces_dir, "acme"]));
    let entries: Vec<_> = body["entries"].as_array().unwrap().iter().map(|e| json!([e["name"], e["kind"], e["path"], e["size"]])).collect();
    assert_eq!(entries, [json!(["src", "dir", h.host("src"), 0]), json!(["README.md", "file", h.host("README.md"), 5])]);
    assert!(h.connection.calls.borrow().iter().any(|call| call.method == "fs.readdir"), "listed through the box");
    h.host_stub_is_empty().await;
    h.app.close().await.unwrap();
}

/// GET /api/fs lists a link to a folder inside the sandbox as a folder, under the path that was asked for
#[rt::test]
async fn get_fs_lists_a_link_to_a_folder_inside_the_sandbox_as_a_folder() {
    let h = harness(Options::default()).await;
    let host = join(&[&h.workspaces_dir, "acme", "host"]);
    let etc = h.connection.local("/etc");
    let outside = h.root.join("outside");
    for dir in [&etc, &outside] {
        fs::mkdir(dir, MkdirOptions::RECURSIVE).await.unwrap();
    }
    for (name, project, local, out) in [("box", &h.project_path, &h.box_project, &etc), ("host", &host, &host, &outside)] {
        let target = join(&[local, "releases", "42"]);
        fs::mkdir(&target, MkdirOptions::RECURSIVE).await.unwrap();
        fs::write_file(&join(&[&target, "a.txt"]), "12345").await.unwrap();
        for (to, link) in [("releases/42", "current"), ("..", "releases/42/up"), ("releases/42/a.txt", "latest.txt"), ("nowhere", "dangling"), (out, "out")] {
            fs::symlink(to, &join(&[local, link])).await.unwrap();
        }
        let list = async |path: &str| {
            let res = h.get("/api/fs", path, "").await;
            assert_eq!(res.status_code, 200, "{}", res.body());
            json_of(&res)
        };
        let root = list(project).await;
        assert_eq!(strings(&root["entries"], "name"), ["current", "releases", "dangling", "latest.txt", "out"], "{name}");
        assert_eq!(strings(&root["entries"], "kind"), ["dir", "dir", "file", "file", "file"], "{name}");
        let links: Vec<_> = root["entries"].as_array().unwrap().iter().map(|entry| entry.get("link") == Some(&json!(true))).collect();
        assert_eq!(links, [true, false, true, true, true], "{name}");
        let sizes: Vec<_> = root["entries"].as_array().unwrap()[..4].iter().map(|entry| entry["size"].as_i64().unwrap()).collect();
        assert_eq!(sizes, [0, 0, 0, 5], "{name}");
        let current = join(&[project, "current"]);
        let linked = list(&current).await;
        assert_eq!((&linked["path"], &linked["parent"]), (&json!(current), &json!(project)), "{name}");
        // `up` leads back above itself: a new path at each level, so a tree of open folders ends.
        assert_eq!(strings(&linked["entries"], "path"), [join(&[&current, "up"]), join(&[&current, "a.txt"])], "{name}");
        assert_eq!(strings(&linked["entries"], "kind"), ["dir", "file"], "{name}");
    }
    h.app.close().await.unwrap();
}

/// GET /api/fs/read caps at 1 MB and reports the full size
#[rt::test]
async fn get_fs_read_caps_at_1_mb_and_reports_the_full_size() {
    let h = harness(Options::default()).await;
    let big = vec![b'a'; 1024 * 1024 + 4096];
    let path = h.put("big.txt", &big).await;
    let res = h.get("/api/fs/read", &path, "").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let body = json_of(&res);
    assert_eq!(body["path"], path.as_str());
    assert_eq!(body["size"], big.len());
    assert_eq!(body["truncated"], true);
    assert_eq!(body["content"].as_str().unwrap().len(), 1024 * 1024);

    let small = h.put("small.txt", "héllo\n").await;
    let res = call(&h.app, "GET", &format!("/api/fs/read?p={}", rt::base64::encode_url(&small))).await;
    assert_eq!(json_of(&res), json!({ "path": small, "content": "héllo\n", "size": 7, "truncated": false }));
    h.app.close().await.unwrap();
}

/// GET /api/fs/raw returns the bytes and refuses a file over the preview cap
#[rt::test]
async fn get_fs_raw_returns_the_bytes_and_refuses_a_file_over_the_preview_cap() {
    let h = harness(Options::default()).await;
    let bytes = random_bytes(64 * 1024);
    let path = h.put("blob.bin", &bytes).await;
    let res = h.get("/api/fs/raw", &path, "").await;
    assert_eq!(res.status_code, 200);
    assert_eq!(res.header("content-type"), Some("application/octet-stream"));
    assert!(res.raw_payload[..] == bytes[..]);

    // A sparse 101 MB file: refused from its size alone.
    let huge = h.put("huge.bin", "").await;
    fs::truncate(&h.local("huge.bin"), 101 * 1024 * 1024).await.unwrap();
    let too_large = h.get("/api/fs/raw", &huge, "").await;
    assert_eq!(too_large.status_code, 413);
    assert_eq!(code_of(&too_large), "FS_TOO_LARGE");

    let dir = h.get("/api/fs/raw", &h.project_path, "").await;
    assert_eq!(dir.status_code, 400);
    assert_eq!(json_of(&dir)["message"], "Not a file.");
    h.app.close().await.unwrap();
}

// --- quick-open and search ---

async fn git_fixture(h: &Harness) {
    h.put(".gitignore", "build/\n").await;
    h.put("src/app.ts", "const needle = 1;\nconst NEEDLE = 2;\n").await;
    h.put("src/util/helpers.ts", "export const needleHelper = () => 'needle';\n").await;
    h.put("docs/guide.md", "The needle is here.\n").await;
    h.put("build/out.js", "needle in build output\n").await;
    h.put("node_modules/dep/index.js", "needle in a dependency\n").await;
    run("git", &["init", "-q"], &h.box_project);
    run("git", &["add", "."], &h.box_project);
}

/// GET /api/fs/files lists in the box (rg, then git ls-files, then a walk) with the same result
#[rt::test]
async fn get_fs_files_lists_in_the_box_with_rg_then_git_then_a_walk() {
    if !on_path("git") {
        return;
    }
    for name in ["rg", "git"] {
        if !on_path(name) {
            continue;
        }
        let path = if name == "git" { Some(path_with(&["git"]).await) } else { None };
        let h = harness(Options { path: path.as_ref().map(|path| path.path().to_owned()), ..Options::default() }).await;
        git_fixture(&h).await;
        let res = h.get("/api/fs/files", &h.project_path, "").await;
        assert_eq!(res.status_code, 200, "{}", res.body());
        let body = json_of(&res);
        assert_eq!(body["root"], h.project_path.as_str(), "{name}");
        assert_eq!(strings(&body["files"], "path"), [".gitignore", "docs/guide.md", "src/app.ts", "src/util/helpers.ts"], "{name}");
        assert_eq!(body["files"][2]["size"], 36, "{name}");
        assert!(h.ran().iter().any(|command| command == name), "{name} ran in the box ({:?})", h.ran());
        h.host_stub_is_empty().await;
        h.app.close().await.unwrap();
    }

    // No rg, no git: a walk over fs.readdir. Ignored files are listed (nothing knows the rules), skip dirs are not.
    let (walk, _path) = harness_with_tools(&[]).await;
    git_fixture(&walk).await;
    let res = walk.get("/api/fs/files", &walk.project_path, "").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let files = strings(&json_of(&res)["files"], "path");
    assert_eq!(files, [".gitignore", "build/out.js", "docs/guide.md", "src/app.ts", "src/util/helpers.ts"]);
    walk.app.close().await.unwrap();
}

/// GET /api/fs/search searches in the box: literal, regex, globs, and without rg
#[rt::test]
async fn get_fs_search_searches_in_the_box() {
    if !on_path("git") {
        return;
    }
    let h = harness(Options::default()).await;
    git_fixture(&h).await;
    let search = async |h: &Harness, params: String| {
        let res = h.get("/api/fs/search", &h.project_path, &format!("&{params}")).await;
        (res.status_code, json_of(&res))
    };
    // `[path, [line, …]]` per file.
    let summary = |body: &Value| -> Vec<(String, Vec<i64>)> {
        let lines = |file: &Value| file["matches"].as_array().unwrap().iter().map(|found| found["line"].as_i64().unwrap()).collect();
        body["files"].as_array().unwrap().iter().map(|file| (file["path"].as_str().unwrap().to_owned(), lines(file))).collect()
    };
    let expect = |files: &[(&str, &[i64])]| -> Vec<(String, Vec<i64>)> { files.iter().map(|(path, lines)| (path.to_string(), lines.to_vec())).collect() };
    let every = expect(&[("docs/guide.md", &[1]), ("src/app.ts", &[1, 2]), ("src/util/helpers.ts", &[1, 1])]);

    if on_path("rg") {
        let (status, literal) = search(&h, "q=needle".into()).await;
        assert_eq!(status, 200);
        assert_eq!(literal["tool"], "rg");
        assert_eq!(summary(&literal), every);
        assert_eq!(literal["files"][1]["size"], 36);

        let (status, regex) = search(&h, format!("q={}&regex=1&caseSensitive=1", q("NEEDLE\\s*="))).await;
        assert_eq!(status, 200);
        assert_eq!(summary(&regex), expect(&[("src/app.ts", &[2])]));

        let (_, globbed) = search(&h, format!("q=needle&include={}&exclude={}", q("src/**"), q("**/util/**"))).await;
        assert_eq!(summary(&globbed), expect(&[("src/app.ts", &[1, 2])]));

        assert_eq!(search(&h, format!("q={}&regex=1", q("(unclosed"))).await.0, 400);
    }

    // Without rg: git grep pre-filters, the node engine reads only those files over the link.
    let (git_only, _path) = harness_with_tools(&["git"]).await;
    git_fixture(&git_only).await;
    let (status, via_git) = search(&git_only, "q=needle".into()).await;
    assert_eq!(status, 200);
    assert_eq!(via_git["tool"], "node");
    assert_eq!(summary(&via_git), every);
    let grepped = git_only.connection.execs.borrow().iter().any(|exec| exec.command == "git" && exec.args[0] == "grep");
    assert!(grepped, "git grep ran in the box");
    let (status, without_rg) = search(&git_only, "q=needle&regex=1".into()).await;
    assert_eq!(status, 400);
    assert_eq!(without_rg["code"], "REGEX_UNSUPPORTED");

    // Neither: a walk, same matches (the ignored build output is searched only with includeIgnored on the host too).
    let (bare, _path) = harness_with_tools(&[]).await;
    git_fixture(&bare).await;
    let (status, via_walk) = search(&bare, "q=needle&caseSensitive=1".into()).await;
    assert_eq!(status, 200);
    let walked = expect(&[("build/out.js", &[1]), ("docs/guide.md", &[1]), ("src/app.ts", &[1]), ("src/util/helpers.ts", &[1, 1])]);
    assert_eq!(summary(&via_walk), walked);
    for h in [h, git_only, bare] {
        h.app.close().await.unwrap();
    }
}

// --- write, create, rename, delete ---

/// write, create, rename and delete act in the box
#[rt::test]
async fn write_create_rename_and_delete_act_in_the_box() {
    let h = harness(Options::default()).await;
    let script = h.put("run.sh", "#!/bin/sh\necho old\n").await;
    fs::chmod(&h.local("run.sh"), 0o755).await.unwrap();

    let write = send(&h.app, "PUT", "/api/fs/write", &json!({ "path": script, "content": "#!/bin/sh\necho new\n" })).await;
    assert_eq!(write.status_code, 200, "{}", write.body());
    assert_eq!(h.read_box("run.sh").await, b"#!/bin/sh\necho new\n");
    assert_eq!(fs::lstat(&h.local("run.sh")).await.unwrap().mode & 0o777, 0o755, "the file keeps its mode");

    let create = async |rel: &str, kind: &str| send(&h.app, "POST", "/api/fs/create", &json!({ "path": h.host(rel), "kind": kind })).await;
    let dir = create("a/b", "dir").await;
    assert_eq!(dir.status_code, 200, "{}", dir.body());
    assert!(fs::lstat(&h.local("a/b")).await.unwrap().is_directory());
    let file = create("a/b/new.txt", "file").await;
    assert_eq!(file.status_code, 200, "{}", file.body());
    assert!(h.read_box("a/b/new.txt").await.is_empty());
    let again = create("a/b/new.txt", "file").await;
    assert_eq!(again.status_code, 400);
    assert!(json_of(&again)["message"].as_str().unwrap().contains("EEXIST"));

    h.put("taken.txt", "occupied").await;
    let rename = async |path: &str, new_name: &str| send(&h.app, "POST", "/api/fs/rename", &json!({ "path": path, "newName": new_name })).await;
    let conflict = rename(&script, "taken.txt").await;
    assert_eq!(conflict.status_code, 409);
    assert_eq!(code_of(&conflict), "FS_EXISTS");
    let renamed = rename(&script, "start.sh").await;
    assert_eq!(renamed.status_code, 200, "{}", renamed.body());
    assert!(fs::exists(&h.local("start.sh")).await && !fs::exists(&h.local("run.sh")).await);
    assert_eq!(rename(&script, "../x").await.status_code, 400);
    assert_eq!(rename(&h.project_path, "other").await.status_code, 400);

    let removed = h.delete(&h.host("a")).await;
    assert_eq!(removed.status_code, 200, "{}", removed.body());
    assert!(!fs::exists(&h.local("a")).await);
    let closed: BTreeSet<_> = h.sessions.closed.borrow().iter().cloned().collect();
    assert_eq!(closed, BTreeSet::from([h.host("a")]), "sessions under the deleted tree are closed");
    assert_eq!(h.delete(&h.project_path).await.status_code, 400);
    assert!(fs::exists(&h.box_project).await, "the box project's folder is never deleted through the file browser");
    h.host_stub_is_empty().await;
    h.app.close().await.unwrap();
}

/// a path that is no string names no file, with boxes on or off
#[rt::test]
async fn a_path_that_is_no_string_names_no_file_with_boxes_on_or_off() {
    let h = harness(Options::default()).await;
    let plain_root = temp_dir("orq-boxfs-");
    let plain = server(resolved(&plain_root.join("daemon"), &plain_root.join("workspaces")), Services::default(), LOCAL);
    let mut cases = vec![
        ("GET", "/api/fs?path=a&path=b", None, "path required."),
        ("GET", "/api/fs/search?path=a&path=b&q=x", None, "path and q required."),
        ("DELETE", "/api/fs?path=a&path=b", None, "path required."),
        ("POST", "/api/fs/upload?destDir=a&relativePath=b&relativePath=c", None, "destDir and relativePath required."),
        ("POST", "/api/fs/upload?destDir=a&destDir=b&relativePath=c", None, "destDir and relativePath required."),
    ];
    for path in [json!(5), json!(["a"]), json!({ "a": 1 })] {
        cases.push(("PUT", "/api/fs/write", Some(json!({ "path": path, "content": "" })), "path required."));
        cases.push(("POST", "/api/fs/create", Some(json!({ "path": path, "kind": "dir" })), "path required."));
        cases.push(("POST", "/api/fs/rename", Some(json!({ "path": path, "newName": "b" })), "path required."));
    }
    for (method, url, payload, message) in &cases {
        for app in [&h.app, &plain] {
            let refused = match payload {
                Some(payload) => send(app, method, url, payload).await,
                None => call(app, method, url).await,
            };
            let expected = json!({ "code": "INVALID_REQUEST", "message": message });
            assert_eq!((refused.status_code, json_of(&refused)), (400, expected), "{method} {url}");
        }
    }
    plain.close().await.unwrap();
    h.app.close().await.unwrap();
}

/// a rename onto another hard link of the same file is refused, in the box and on the host
#[rt::test]
async fn a_rename_onto_another_hard_link_of_the_same_file_is_refused() {
    let h = harness(Options::default()).await;
    let host = join(&[&h.workspaces_dir, "acme", "host"]);
    fs::mkdir(&host, MkdirOptions::RECURSIVE).await.unwrap();
    for (dir, path) in [(&h.box_project, &h.project_path), (&host, &host)] {
        fs::write_file(&join(&[dir, "a.bin"]), "same").await.unwrap();
        fs::link(&join(&[dir, "a.bin"]), &join(&[dir, "b.bin"])).await.unwrap();
        let res = send(&h.app, "POST", "/api/fs/rename", &json!({ "path": join(&[path, "a.bin"]), "newName": "b.bin" })).await;
        assert_eq!(res.status_code, 409, "{}", res.body());
        assert_eq!(code_of(&res), "FS_EXISTS");
    }
    h.app.close().await.unwrap();
}

/// a rename that only changes the case goes through, in the box and on the host
#[rt::test]
async fn a_rename_that_only_changes_the_case_goes_through() {
    let h = harness(Options::default()).await;
    let host = join(&[&h.workspaces_dir, "acme", "host"]);
    fs::mkdir(&host, MkdirOptions::RECURSIVE).await.unwrap();
    for (dir, path) in [(&h.box_project, &h.project_path), (&host, &host)] {
        fs::write_file(&join(&[dir, "a.bin"]), "same").await.unwrap();
        // A disk that folds case finds the file itself under the new name.
        let res = send(&h.app, "POST", "/api/fs/rename", &json!({ "path": join(&[path, "a.bin"]), "newName": "A.bin" })).await;
        assert_eq!(res.status_code, 200, "{}", res.body());
        assert_eq!(fs::readdir(dir).await.unwrap(), ["A.bin"]);
    }
    h.app.close().await.unwrap();
}

/// deleting a symlink removes the link, never what it points to
#[rt::test]
async fn deleting_a_symlink_removes_the_link_never_what_it_points_to() {
    let h = harness(Options::default()).await;
    h.put("releases/v2/a.txt", "kept").await;
    fs::symlink("releases/v2", &h.local("latest")).await.unwrap();
    let in_box = h.delete(&h.host("latest")).await;
    assert_eq!(in_box.status_code, 200, "{}", in_box.body());
    assert_eq!(h.read_box("releases/v2/a.txt").await, b"kept");
    assert_eq!(fs::readdir(&h.box_project).await.unwrap(), ["releases"]);
    let closed: BTreeSet<_> = h.sessions.closed.borrow().iter().cloned().collect();
    assert_eq!(closed, BTreeSet::from([h.host("latest")]), "sessions in the target stay open");

    let host = join(&[&h.workspaces_dir, "acme", "host"]);
    let kept = join(&[&host, "releases", "v2", "a.txt"]);
    fs::mkdir(&dirname(&kept), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&kept, "kept").await.unwrap();
    fs::symlink("releases/v2", &join(&[&host, "latest"])).await.unwrap();
    let on_host = h.delete(&join(&[&host, "latest"])).await;
    assert_eq!(on_host.status_code, 200, "{}", on_host.body());
    assert_eq!(fs::read_file(&kept).await.unwrap(), b"kept");
    assert_eq!(fs::readdir(&host).await.unwrap(), ["releases"]);
    assert_eq!(h.delete(&h.workspaces_dir).await.status_code, 400);
    assert!(fs::exists(&host).await, "the workspaces root is never deleted");
    h.app.close().await.unwrap();
}

// --- upload, download ---

/// POST /api/fs/upload streams a multi-MB body into the box, with conflicts
#[rt::test]
async fn post_fs_upload_streams_a_multi_mb_body_into_the_box_with_conflicts() {
    let h = harness(Options::default()).await;
    let bytes = random_bytes(6 * 1024 * 1024 + 123);
    let upload = async |rel: &str, on_conflict: Option<&str>, payload: &[u8]| h.upload(&h.project_path, rel, on_conflict, payload).await;
    let first = upload("assets/data.bin", None, &bytes).await;
    assert_eq!(first.status_code, 200, "{}", first.body());
    assert_eq!(json_of(&first), json!({ "path": h.host("assets/data.bin"), "name": "data.bin", "size": bytes.len() }));
    assert!(h.read_box("assets/data.bin").await == bytes[..]);

    let conflict = json_of(&upload("assets/data.bin", None, b"conflict").await);
    assert_eq!((&conflict["conflict"], &conflict["conflictKind"]), (&json!(true), &json!("file")));
    let kept = json_of(&upload("assets/data.bin", Some("rename"), b"second").await);
    assert_eq!(kept["path"], h.host("assets/data (1).bin"));
    assert_eq!(h.read_box("assets/data (1).bin").await, b"second");
    assert_eq!(upload("assets/data.bin", Some("overwrite"), b"third").await.status_code, 200);
    assert_eq!(h.read_box("assets/data.bin").await, b"third");
    assert_eq!(json_of(&upload("assets", Some("error"), b"x").await)["conflictKind"], "dir");
    assert_eq!(json_of(&upload("assets/data.bin/inner.bin", Some("rename"), b"x").await)["conflictKind"], "parent");

    assert_eq!(upload("../escape.bin", None, b"invalid").await.status_code, 400);
    // No temp files left behind.
    let mut names = fs::readdir(&h.local("assets")).await.unwrap();
    names.sort();
    assert_eq!(names, ["data (1).bin", "data.bin"]);
    assert!(!fs::readdir(&h.box_project).await.unwrap().iter().any(|name| name.starts_with(".orq-upload-")));
    h.host_stub_is_empty().await;
    h.app.close().await.unwrap();
}

/// an upload or a create never replaces an entry that appeared meanwhile
#[rt::test]
async fn an_upload_or_a_create_never_replaces_an_entry_that_appeared_meanwhile() {
    let h = harness(Options::default()).await;
    let rival: Rc<RefCell<Option<String>>> = Rc::default();
    let next = rival.clone();
    h.wrap_requests(|below| {
        Rc::new(move |method, params, options| {
            // The rival's file lands after every check, right before the rename.
            if method == "fs.rename"
                && let Some(path) = next.take()
            {
                fs::sync::write_file(&path, "rival").unwrap();
            }
            below(method, params, options)
        })
    });
    let race = |name: &str| rival.replace(Some(h.local(name)));
    let upload = async |on_conflict: &str| {
        let res = h.upload(&h.project_path, "data.csv", Some(on_conflict), "mine").await;
        assert_eq!(res.status_code, 200, "{}", res.body());
        json_of(&res)
    };

    race("data.csv");
    assert_eq!(upload("error").await, json!({ "path": "", "name": "data.csv", "size": 0, "conflict": true, "conflictKind": "file" }));
    race("data (1).csv");
    assert_eq!(upload("rename").await["path"], h.host("data (2).csv"));
    race("new.txt");
    let created = send(&h.app, "POST", "/api/fs/create", &json!({ "path": h.host("new.txt"), "kind": "file" })).await;
    assert_eq!(created.status_code, 400);
    assert!(json_of(&created)["message"].as_str().unwrap().contains("EEXIST"));

    for name in ["data.csv", "data (1).csv", "new.txt"] {
        assert_eq!(h.read_box(name).await, b"rival", "{name}");
    }
    assert_eq!(h.read_box("data (2).csv").await, b"mine");
    let mut names = fs::readdir(&h.box_project).await.unwrap();
    names.sort();
    assert_eq!(names, ["data (1).csv", "data (2).csv", "data.csv", "new.txt"], "no temp files left behind");
    h.app.close().await.unwrap();
}

/// GET /api/fs/download streams a file and zips a folder in the box
#[rt::test]
async fn get_fs_download_streams_a_file_and_zips_a_folder_in_the_box() {
    let h = harness(Options::default()).await;
    let bytes = random_bytes(300 * 1024);
    let path = h.put("pkg/lib.bin", &bytes).await;
    h.put("pkg/notes/readme.txt", "notes\n").await;
    let file = h.get("/api/fs/download", &path, "").await;
    assert_eq!(file.status_code, 200);
    assert_eq!(file.header("content-length"), Some(bytes.len().to_string().as_str()));
    assert!(file.header("content-disposition").unwrap().contains("filename=\"lib.bin\""));
    assert!(file.raw_payload[..] == bytes[..]);

    let url = format!("/api/fs/download?path={}", q(&path));
    let ranged = h.app.inject(Inject::get(url).header("range", "bytes=1000-1999")).await.unwrap();
    assert_eq!(ranged.status_code, 206);
    assert_eq!(ranged.header("content-range"), Some(format!("bytes 1000-1999/{}", bytes.len()).as_str()));
    assert!(ranged.raw_payload[..] == bytes[1000..2000]);

    assert_eq!(h.get("/api/fs/download", &h.host("nope"), "").await.status_code, 404);

    let caps = json_of(&h.get("/api/fs/capabilities", &h.project_path, "").await);
    if caps["folderZip"] == true {
        let folder = h.get("/api/fs/download", &h.host("pkg"), "").await;
        assert_eq!(folder.status_code, 200);
        assert_eq!(folder.header("content-type"), Some("application/zip"));
        // bsdtar pads stdout to a block boundary; the reader requires the ZIP end record at EOF.
        let data = folder.raw_payload.clone();
        let end = rt::buffer::last_index_of(&data, b"PK\x05\x06").filter(|end| end + 22 <= data.len());
        let length = end.map_or(data.len(), |end| end + 22 + usize::from(u16::from_le_bytes([data[end + 20], data[end + 21]])));
        let zip = if data[length..].iter().all(|byte| *byte == 0) { data.slice(..length) } else { data };
        let archive = zip_js::from_buffer(zip, zip_js::Options::default()).await.unwrap();
        let mut names = Vec::new();
        while let Some(entry) = archive.read_entry().await.unwrap() {
            names.push(entry.file_name.clone());
        }
        assert!(names.iter().any(|name| name == "pkg/lib.bin"), "{names:?}");
        assert!(names.iter().any(|name| name == "pkg/notes/readme.txt"), "{names:?}");
    }
    h.app.close().await.unwrap();
}

/// GET /api/fs/download: a box zip tool that fails after its last byte fails the transfer
#[rt::test]
async fn a_box_zip_tool_that_fails_after_its_last_byte_fails_the_transfer() {
    let (h, path) = harness_with_tools(&["sleep"]).await;
    let tool = path.join("bsdtar");
    fs::write_file(&tool, "#!/bin/sh\nprintf PK\nexec 1>&-\nsleep 0.2\nexit 1\n").await.unwrap();
    fs::chmod(&tool, 0o755).await.unwrap();
    h.put("pkg/a.txt", "a").await;
    let folder = h.app.inject(Inject::get(format!("/api/fs/download?path={}", q(&h.host("pkg"))))).await;
    assert!(folder.is_err());
    h.app.close().await.unwrap();
}

/// GET /api/fs/download: the box's zip tool is killed for a client that left before it started
#[rt::test]
async fn the_boxs_zip_tool_is_killed_for_a_client_that_left_before_it_started() {
    if !on_path("sleep") {
        return;
    }
    let (h, path) = harness_with_tools(&["sleep"]).await;
    let tool = path.join("bsdtar");
    fs::write_file(&tool, "#!/bin/sh\nexec sleep 1\n").await.unwrap();
    fs::chmod(&tool, 0o755).await.unwrap();
    h.put("pkg/a.txt", "a").await;
    h.app.on_request(|request, _| async move {
        request.raw().destroy();
        Ok(())
    });
    let killed = Deferred::<bool>::new();
    let zip = Rc::new(RefCell::new(None));
    let (below, ended, started) = (h.connection.exec.borrow().clone(), killed.clone(), zip.clone());
    h.connection.exec.replace(Rc::new(move |options| {
        let zips = options.args.iter().any(|arg| arg == "./pkg");
        let child = below(options)?;
        if zips {
            let ended = ended.clone();
            child.on_exit(move |_, signal| _ = ended.resolve(signal == Some("SIGTERM")));
            started.replace(Some(child.clone()));
        }
        Ok(child)
    }));
    h.app.inject(Inject::get(format!("/api/fs/download?path={}", q(&h.host("pkg"))))).detach();
    assert!(killed.promise().await);
    // A process whose channel did not open before the link was lost reports it so: that error is heard.
    assert!(zip.take().unwrap().events().error.emit(&Error::new("The box's link is gone.")));
    h.app.close().await.unwrap();
}

// --- archive, parquet, capabilities ---

/// GET /api/fs/archive lists an archive with the box's tool
#[rt::test]
async fn get_fs_archive_lists_an_archive_with_the_boxs_tool() {
    if !on_path("zip") {
        return;
    }
    let h = harness(Options::default()).await;
    h.put("pack/one.txt", "1").await;
    h.put("pack/two/three.txt", "3").await;
    run("zip", &["-r", "-q", "pack.zip", "pack"], &h.box_project);
    let res = h.get("/api/fs/archive", &h.host("pack.zip"), "").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let body = json_of(&res);
    assert_eq!(body["supported"], true, "{}", body["reason"]);
    let names: Vec<_> = strings(&body["entries"], "name").iter().map(|name| name.replace('\\', "/").trim_end_matches('/').to_owned()).collect();
    for name in ["pack/one.txt", "pack/two/three.txt"] {
        assert!(names.iter().any(|entry| entry == name), "{name} in {names:?}");
    }
    let read = h.connection.execs.borrow().iter().any(|exec| exec.args.contains(&h.host("pack.zip")));
    assert!(read, "the box's tool read the archive");

    let (none, _path) = harness_with_tools(&[]).await;
    none.put("x.zip", "not really").await;
    let unsupported = json_of(&none.get("/api/fs/archive", &none.host("x.zip"), "").await);
    assert_eq!(unsupported["supported"], false);
    assert!(unsupported["reason"].as_str().unwrap().contains("box"));
    h.app.close().await.unwrap();
    none.app.close().await.unwrap();
}

/// GET /api/fs/archive lists the files in a compressed tar, not the tar 7-Zip sees
#[rt::test]
async fn get_fs_archive_lists_the_files_in_a_compressed_tar() {
    if !on_path("tar") || !on_path("gzip") {
        return;
    }
    // A box with 7-Zip and GNU tar, as a provisioned one has: no bsdtar.
    let (h, path) = harness_with_tools(&["tar", "gzip"]).await;
    let tool = path.join("7z");
    fs::write_file(&tool, "#!/bin/sh\nprintf 'Path = pack.tar\\nSize = 10240\\n'\n").await.unwrap();
    fs::chmod(&tool, 0o755).await.unwrap();
    h.put("pack/a file.txt", "abc").await;
    run("tar", &["-czf", "pack.tar.gz", "pack"], &h.box_project);
    let body = json_of(&h.get("/api/fs/archive", &h.host("pack.tar.gz"), "").await);
    let expected = json!([{ "name": "pack/", "size": 0, "dir": true }, { "name": "pack/a file.txt", "size": 3, "dir": false }]);
    assert_eq!(body["entries"], expected, "{}", body["reason"]);
    h.app.close().await.unwrap();
}

/// GET /api/fs/archive lists non-ASCII names in a box without a UTF-8 locale
#[rt::test]
async fn get_fs_archive_lists_non_ascii_names_without_a_utf8_locale() {
    if !on_path("bsdtar") || !on_path("tar") || !on_path("gzip") {
        return;
    }
    rt::env::set("LC_ALL", "C");
    let (h, _path) = harness_with_tools(&["bsdtar", "gzip"]).await;
    h.put("é.txt", "abc").await;
    run("tar", &["--format=pax", "-czf", "pack.tgz", "é.txt"], &h.box_project);
    let body = json_of(&h.get("/api/fs/archive", &h.host("pack.tgz"), "").await);
    assert_eq!(body["entries"], json!([{ "name": "é.txt", "size": 3, "dir": false }]), "{}", body["reason"]);
    h.app.close().await.unwrap();
}

/// GET /api/fs/parquet reads a window through ranged box reads
#[rt::test]
async fn get_fs_parquet_reads_a_window_through_ranged_box_reads() {
    let h = harness(Options::default()).await;
    let path = h.put("data/table.parquet", rt::base64::decode(PARQUET_FIXTURE)).await;
    let res = h.get("/api/fs/parquet", &path, "&offset=20&limit=10").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let body = json_of(&res);
    assert_eq!(body["supported"], true, "{}", body["reason"]);
    assert_eq!(body["rowCount"], 50);
    assert_eq!(strings(&body["columns"], "name"), ["id", "name"]);
    assert_eq!(body["offset"], 20);
    assert_eq!(body["rows"][0], json!([20, "row-20"]));
    assert_eq!(body["rows"][9], json!([29, "row-29"]));

    let sorted = json_of(&h.get("/api/fs/parquet", &path, "&offset=0&limit=2&orderBy=id&desc=1").await);
    assert_eq!(sorted["rows"], json!([[49, "row-49"], [48, "row-48"]]));
    assert_eq!(h.get("/api/fs/parquet", &path, "&orderBy=nope").await.status_code, 400);
    h.app.close().await.unwrap();
}

/// GET /api/fs/capabilities answers for the box with ?path and for the host without
#[rt::test]
async fn get_fs_capabilities_answers_for_the_box_with_a_path_and_for_the_host_without() {
    let (h, _path) = harness_with_tools(&["git"]).await;
    let in_box = json_of(&h.get("/api/fs/capabilities", &h.project_path, "").await);
    assert_eq!(in_box, json!({ "folderZip": false, "zipTool": null, "archiveTool": null, "regexSearch": false }));
    let host = json_of(&call(&h.app, "GET", "/api/fs/capabilities").await);
    assert!(host.get("regexSearch").is_none(), "the host answer is unchanged");
    h.app.close().await.unwrap();
}

// --- containment, readiness ---

/// containment: `..` and symlinks out of the box project are refused
#[rt::test]
async fn containment_refuses_dot_dot_and_symlinks_out_of_the_box_project() {
    let h = harness(Options::default()).await;
    let etc = h.connection.local("/etc");
    let outside = h.root.join("outside");
    // A file elsewhere in the box, and one outside the box entirely.
    fs::mkdir(&etc, MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&etc, "secret"]), "box secret").await.unwrap();
    fs::symlink("/etc", &h.local("box-etc")).await.unwrap();
    fs::symlink(&etc, &h.local("disk-etc")).await.unwrap();
    fs::symlink(&outside, &h.local("host-out")).await.unwrap();
    fs::mkdir(&outside, MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&join(&[&outside, "secret"]), "host secret").await.unwrap();

    for link in ["box-etc", "disk-etc", "host-out"] {
        let res = h.get("/api/fs/read", &h.host(&format!("{link}/secret")), "").await;
        assert_eq!(res.status_code, 403, "{link}: {}", res.body());
        assert_eq!(code_of(&res), "FS_FORBIDDEN");
    }
    let write = send(&h.app, "PUT", "/api/fs/write", &json!({ "path": h.host("box-etc/x"), "content": "x" })).await;
    assert_eq!(write.status_code, 403);
    assert_eq!(h.upload(&h.host("box-etc"), "x.bin", None, "x").await.status_code, 403);
    assert!(!fs::exists(&join(&[&etc, "x.bin"])).await);

    // `..` resolves out of the project before routing: the host's own sandbox answers.
    let dotdot = h.get("/api/fs/read", &format!("{}/../../../../etc/passwd", h.project_path), "").await;
    assert_eq!(dotdot.status_code, 403);
    h.app.close().await.unwrap();
}

/// a box listing's names that are no single segment (`..`, separators, NUL) are dropped, never joined into paths
#[rt::test]
async fn a_box_listings_names_that_are_no_single_segment_are_dropped() {
    let h = harness(Options::default()).await;
    h.put("ok.txt", "ok").await;
    h.wrap_requests(|below| {
        Rc::new(move |method, params, options| {
            let listing = method == "fs.readdir";
            let answer = below(method, params, options);
            Box::pin(async move {
                let mut result = answer.await?;
                if listing {
                    let fakes = ["../../../../etc/passwd", "..", ".", "", "a\\b", "nul\0x", "sub/dir"];
                    result.as_array_mut().unwrap().extend(fakes.map(|name| json!({ "name": name, "kind": "file", "size": 1, "mtimeMs": 0 })));
                }
                Ok(result)
            })
        })
    });
    let res = h.get("/api/fs", &h.project_path, "").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    let entries = &json_of(&res)["entries"];
    assert_eq!(strings(entries, "name"), ["ok.txt"]);
    assert!(strings(entries, "path").iter().all(|path| path.starts_with(&format!("{}/", h.project_path))));
    h.app.close().await.unwrap();
}

/// uploads route on where the file lands, and a host link into a box project is refused (never the host stub)
#[rt::test]
async fn uploads_route_on_where_the_file_lands_and_a_host_link_into_a_box_project_is_refused() {
    let h = harness(Options::default()).await;
    let workspace = join(&[&h.workspaces_dir, "acme"]);
    let upload = async |dest_dir: &str, rel: &str| h.upload(dest_dir, rel, None, "x").await;
    // A folder upload into the workspace whose first segment is the box project's folder.
    let into_workspace = upload(&workspace, "engine/a.txt").await;
    assert_eq!(into_workspace.status_code, 400, "{}", into_workspace.body());
    assert_eq!(code_of(&into_workspace), "INVALID_REQUEST");
    h.host_stub_is_empty().await;
    assert!(!fs::exists(&h.local("a.txt")).await);
    // Next to the box project, a host upload still goes to the host.
    let beside = upload(&workspace, "notes/b.txt").await;
    assert_eq!(beside.status_code, 200, "{}", beside.body());
    assert_eq!(fs::read_file_to_string(&join(&[&workspace, "notes/b.txt"])).await.unwrap(), "x");

    // A host symlink to the box project's folder: every route refuses it.
    let alias = join(&[&workspace, "alias"]);
    fs::symlink(&h.project_path, &alias).await.unwrap();
    // A link to a file the stub does not have.
    let dangling = join(&[&workspace, "dangling"]);
    fs::symlink(&join(&[&h.project_path, "w.txt"]), &dangling).await.unwrap();
    h.put("kept.txt", "box").await;
    let under = |name: &str| join(&[&alias, name]);
    let via_alias = [
        h.get("/api/fs", &alias, "").await,
        h.get("/api/fs/read", &under("kept.txt"), "").await,
        send(&h.app, "PUT", "/api/fs/write", &json!({ "path": under("x.txt"), "content": "x" })).await,
        send(&h.app, "POST", "/api/fs/create", &json!({ "path": under("d"), "kind": "dir" })).await,
        upload(&alias, "y.txt").await,
        upload(&workspace, "alias/z.txt").await,
        send(&h.app, "PUT", "/api/fs/write", &json!({ "path": dangling, "content": "x" })).await,
    ];
    for (index, res) in via_alias.iter().enumerate() {
        assert_eq!(res.status_code, 403, "{index}: {}", res.body());
        assert_eq!(code_of(res), "FS_FORBIDDEN");
    }
    h.host_stub_is_empty().await;
    h.app.close().await.unwrap();
}

/// a box that is not connected answers 409 BOX_NOT_READY; a destroyed one 410
#[rt::test]
async fn a_box_that_is_not_connected_answers_409_and_a_destroyed_one_410() {
    let h = harness(Options::default()).await;
    let path = h.put("a.txt", "a").await;
    h.connection.set_connected(false);
    let refused = [
        h.get("/api/fs", &h.project_path, "").await,
        h.get("/api/fs/read", &path, "").await,
        h.get("/api/fs/search", &h.project_path, "&q=a").await,
        h.get("/api/fs/download", &path, "").await,
        send(&h.app, "PUT", "/api/fs/write", &json!({ "path": path, "content": "b" })).await,
        h.delete(&path).await,
    ];
    for (index, res) in refused.iter().enumerate() {
        assert_eq!(res.status_code, 409, "{index}: {}", res.body());
        assert_eq!(code_of(res), "BOX_NOT_READY");
    }
    let upload = h.upload(&h.project_path, "x.bin", None, "x").await;
    assert_eq!(upload.status_code, 409);
    assert_eq!(upload.header("connection"), Some("close"));

    h.connection.set_connected(true);
    h.registry.record.borrow_mut().state = "destroyed".into();
    let gone = h.get("/api/fs/read", &path, "").await;
    assert_eq!(gone.status_code, 410);
    assert_eq!(code_of(&gone), "BOX_DESTROYED");
    // A host path next to it is untouched by the box's state.
    assert_eq!(h.get("/api/fs", &join(&[&h.workspaces_dir, "acme"]), "").await.status_code, 200);
    h.app.close().await.unwrap();
}

// --- Windows mapping, end to end ---

/// a Windows box that reports no inode: a rename onto another file whose name differs only in case is refused
#[rt::test]
async fn a_windows_box_refuses_a_rename_onto_another_file_differing_only_in_case() {
    let h = harness(Options { windows: true, ..Options::default() }).await;
    let main = h.put("Src/Main.cs", "one").await;
    h.put("Src/main.cs", "two").await;
    if fs::readdir(&h.local("Src")).await.unwrap().len() < 2 {
        return println!("the disk folds case");
    }
    let set_os = |os: BoxOs| Rc::make_mut(&mut h.connection.sys.borrow_mut()).os = os;
    let os = h.connection.sys.borrow().os;
    set_os(BoxOs::Win32);
    let res = send(&h.app, "POST", "/api/fs/rename", &json!({ "path": main, "newName": "main.cs" })).await;
    set_os(os);
    assert_eq!(res.status_code, 409, "{}", res.body());
    assert_eq!(code_of(&res), "FS_EXISTS");
    assert_eq!(h.read_box("Src/main.cs").await, b"two");
    h.app.close().await.unwrap();
}

/// a Windows box: every path in and out is a host path
#[rt::test]
async fn a_windows_box_has_a_host_path_in_and_out() {
    let h = harness(Options { windows: true, ..Options::default() }).await;
    let main = h.put("Src/Main.cs", "class Main { /* needle */ }\n").await;
    let list = json_of(&h.get("/api/fs", &h.host("Src"), "").await);
    assert_eq!(strings(&list["entries"], "path"), [main.as_str()]);
    assert_eq!(list["path"], h.host("Src"));
    let asked = h.connection.calls.borrow().iter().any(|call| call.params["path"].as_str().is_some_and(|path| path.starts_with("C:\\orq\\")));
    assert!(asked, "the box was asked for C:\\orq\\… paths");
    assert_eq!(json_of(&h.get("/api/fs/read", &main, "").await)["path"], main.as_str());

    // Case-only rename: the box reports no inode, the names match but for case.
    let paths = h.connection.paths();
    let (source, target) = (host_to_box_path(&paths, &main).unwrap(), host_to_box_path(&paths, &h.host("Src/main.cs")).unwrap());
    let plain = h.wrap_requests(|below| {
        Rc::new(move |method, mut params, options| {
            if method == "fs.stat" && params["path"] == target {
                params["path"] = source.clone().into();
            }
            below(method, params, options)
        })
    });
    let set_os = |os: BoxOs| Rc::make_mut(&mut h.connection.sys.borrow_mut()).os = os;
    let os = h.connection.sys.borrow().os;
    set_os(BoxOs::Win32);
    let renamed = send(&h.app, "POST", "/api/fs/rename", &json!({ "path": main, "newName": "main.cs" })).await;
    set_os(os);
    h.connection.request.replace(plain);
    assert_eq!(renamed.status_code, 200, "{}", renamed.body());

    let uploaded = h.upload(&h.host("Src"), "deep/file.txt", None, "hello").await;
    assert_eq!(json_of(&uploaded)["path"], h.host("Src/deep/file.txt"));

    if on_path("rg") {
        let found = json_of(&h.get("/api/fs/search", &h.project_path, "&q=needle").await);
        assert_eq!(strings(&found["files"], "path"), ["Src/main.cs"]);
        let separated = h.connection.execs.borrow().iter().any(|exec| exec.command == "rg" && exec.args[0] == "--path-separator");
        assert!(separated);
    }

    h.wrap_requests(|below| {
        Rc::new(move |method, params, options| {
            // Real agent errors name Windows box paths, rather than this fixture's Linux disk path.
            match params["path"].as_str() {
                Some(path) if method == "fs.stat" && path.ends_with("nope.txt") => {
                    let error = Error::new(format!("rename {path} {path}.bak: Access is denied.")).with_code("EACCES");
                    Box::pin(async move { Err(error) })
                }
                _ => below(method, params, options),
            }
        })
    });
    let denied = h.host("Bob's Docs, old/nope.txt");
    let missing = h.get("/api/fs/read", &denied, "").await;
    assert_eq!(missing.status_code, 400);
    assert_eq!(json_of(&missing)["message"], format!("rename {denied} {denied}.bak: Access is denied."), "error messages name host paths");
    h.host_stub_is_empty().await;
    h.app.close().await.unwrap();
}
