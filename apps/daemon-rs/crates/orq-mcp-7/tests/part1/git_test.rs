//! Port of apps/daemon/src/mcp/tools/git.test.ts
use crate::support::*;
use mcp_sdk::types::CallToolResult;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{ThreadCaller, ToolCaller};
use orq_mcp_tools_4::mcp::tools::git::git_family;
use rt::json::get_array;
use rt::{Result, str16};
use serde_json::{Value, json};
use std::rc::Rc;

struct Rig {
    _root: Root,
    api: Rc<FakeDaemonApi>,
    project: String,
}
impl Rig {
    fn new() -> Self {
        let root = Root::new("mcp-git-", &["acme/api"]);
        let api = FakeDaemonApi::new();
        api.set_roots(&root.path);
        Self { project: root.join("acme/api"), _root: root, api }
    }
    fn chat(&self) -> ThreadCaller {
        ThreadCaller { runtime_mode: RuntimeMode::Auto, ..chat_of(&self.project) }
    }
    async fn try_run(&self, args: Value) -> Result<Value> {
        let family = git_family();
        run_tool(family.iter().find(|tool| tool.name == "get_git_state").unwrap(), &self.api, EXTERNAL, args).await
    }
    async fn run(&self, args: Value) -> Value {
        self.try_run(args).await.unwrap()
    }
    async fn execute(&self, args: Value, caller: ToolCaller) -> CallToolResult {
        execute(&approvals(None), &self.api, caller, "get_git_state", args).await
    }
}

/// `value[key].length`, for a list.
#[track_caller]
fn len(value: &Value, key: &str) -> usize {
    get_array(value, &[key]).unwrap().len()
}

/// get_git_state status: the project's status with its file list capped (filesTruncated, omittedFiles)
#[rt::test]
async fn status_caps_its_file_list() {
    let r = Rig::new();
    let files: Vec<Value> =
        (0..325).map(|i| json!({ "path": format!("src/f{i}.ts"), "status": "modified", "staged": false, "unstaged": true })).collect();
    let (project, all) = (r.project.clone(), files.clone());
    r.api.serve_fn("GET", "/api/git/status", move |call| {
        let in_project = query(call, "relativeTo").as_deref() == Some("project");
        let files = if in_project && query(call, "path").as_ref() == Some(&project) { all.clone() } else { vec![] };
        let status = json!({
            "isRepo": true, "branch": "main", "detached": false, "upstream": "origin/main", "ahead": 1, "behind": 0, "lastFetched": null, "files": files,
        });
        reply(200, status)
    });
    let status = r.run(json!({ "project": "acme/api", "view": "status" })).await;
    assert_eq!((&status["project"], &status["branch"], &status["ahead"]), (&json!("acme/api"), &json!("main"), &json!(1)));
    let kept = len(&status, "files");
    assert!(kept > 0 && kept < files.len());
    assert_eq!((&status["filesTruncated"], &status["omittedFiles"]), (&json!(true), &json!(files.len() - kept)));
    assert_eq!(status["files"], json!(files[..kept]));
    let none = |extra: Value| {
        let mut status = json!({
            "isRepo": false, "branch": null, "detached": false, "upstream": null, "ahead": 0, "behind": 0, "lastFetched": null, "files": [],
        });
        rt::json::spread(status.as_object_mut().unwrap(), &extra);
        status
    };
    r.api.serve("GET", "/api/git/status", 200, none(json!({})));
    assert_eq!(r.run(json!({ "project": "acme/api", "view": "status" })).await, none(json!({ "project": "acme/api" })));
}

/// get_git_state branches and log: lists capped; the log asks for `limit` commits, clips bodies and fits one result
#[rt::test]
async fn branches_and_log() {
    let r = Rig::new();
    let local: Vec<Value> = (0..201).map(|i| json!({ "name": format!("b{i}"), "current": i == 0, "ahead": 0, "behind": 0 })).collect();
    r.api.serve("GET", "/api/git/branches", 200, json!({ "current": "main", "local": local, "remote": ["origin/main"] }));
    let branches = r.run(json!({ "project": "acme/api", "view": "branches" })).await;
    let kept = len(&branches, "local");
    assert!(kept > 0 && kept < 201);
    assert_eq!((&branches["localTruncated"], &branches["omittedLocal"]), (&json!(true), &json!(201 - kept)));
    assert_eq!(branches["remote"], json!(["origin/main"]));
    assert_eq!(branches.get("remoteTruncated"), None);

    let serve_log = |text: String| {
        r.api.serve_fn("GET", "/api/git/log", move |call| {
            let commit = |i: usize| {
                json!({
                    "sha": format!("{i:a>40}"), "shortSha": i.to_string(), "parents": [], "subject": format!("Commit {i}"), "body": text,
                    "authorName": "J", "authorEmail": "j@x.io", "date": "2026-10-15T00:00:00Z", "refs": [],
                })
            };
            let limit: usize = query(call, "limit").unwrap().parse().unwrap();
            reply(200, (0..limit).map(commit).collect::<Vec<_>>())
        });
    };
    serve_log("語".repeat(5_000));
    let log = r.run(json!({ "project": "acme/api", "view": "log", "limit": 100 })).await;
    assert_eq!(last_call(&r.api)["query"]["limit"], "100");
    let kept = len(&log, "commits");
    assert!(kept > 0 && kept < 100, "{kept} commits");
    assert_eq!(log["truncated"], true);
    assert!(bytes(&log) <= 60_000);
    let clipped = log["commits"][0]["body"].as_str().unwrap();
    assert!(!clipped.is_empty() && str16::len(clipped) < 5_000, "a long body is clipped");
    assert!(clipped.ends_with('…'));
    serve_log(String::new());
    let short = r.run(json!({ "project": "acme/api", "view": "log" })).await;
    assert_eq!((len(&short, "commits"), short.get("truncated")), (20, None));
}

/// get_git_state diff: the working diff cut to one result with untracked files capped; one file's diff by project-relative path, staged or not
#[rt::test]
async fn diffs() {
    let r = Rig::new();
    let untracked: Vec<String> = (0..203).map(|i| format!("new{i}.txt")).collect();
    let huge = json!({ "isRepo": true, "diff": "+".repeat(200_000), "truncated": false, "untracked": untracked });
    r.api.serve("GET", "/api/git/working-diff", 200, huge);
    let working = r.run(json!({ "project": "acme/api", "view": "diff" })).await;
    assert_eq!(working["truncated"], true);
    assert!(bytes(&working) <= 60_000);
    assert!(working["diff"].as_str().unwrap().len() > 30_000);
    let kept = len(&working, "untracked");
    assert!(kept > 0 && kept < 203);
    assert_eq!(working["omittedUntracked"], json!(203 - kept));
    // A diff the daemon already cut says so even when it fits.
    r.api.serve("GET", "/api/git/working-diff", 200, json!({ "isRepo": true, "diff": "small", "truncated": true, "untracked": [] }));
    let cut = json!({ "project": "acme/api", "isRepo": true, "untracked": [], "diff": "small", "truncated": true });
    assert_eq!(r.run(json!({ "project": "acme/api", "view": "diff" })).await, cut);

    r.api.serve_fn("GET", "/api/git/diff", |call| {
        let part = |key| query(call, key).unwrap_or_else(|| "undefined".into());
        assert_eq!(part("relativeTo"), "project", "the route reads the path from the project, not from the repo's top directory");
        reply(200, json!({ "diff": format!("diff of {} staged={}", part("file"), part("staged")), "binary": false }))
    });
    let one = r.run(json!({ "project": "acme/api", "view": "diff", "path": "src/a.ts", "staged": true })).await;
    let expected = json!({
        "project": "acme/api", "file": "src/a.ts", "staged": true, "binary": false, "diff": "diff of src/a.ts staged=true", "truncated": false,
    });
    assert_eq!(one, expected);
    let absolute = format!("{}/src/b.ts", r.project);
    let inside = r.run(json!({ "project": "acme/api", "view": "diff", "path": absolute })).await;
    assert_eq!(inside["file"], "src/b.ts", "an absolute path inside the project");
    for path in ["../web/x.ts", "/etc/passwd", "."] {
        let refusal = r.try_run(json!({ "project": "acme/api", "view": "diff", "path": path })).await;
        assert_eq!(error_code(refusal), "INVALID_ARGUMENT", "{path}");
    }
    let ignored = r.try_run(json!({ "project": "acme/api", "view": "status", "path": "src/a.ts" })).await;
    assert_eq!(error_code(ignored), "INVALID_ARGUMENT");
}

/// get_git_state: long paths and names are cut to one result, with how many were left out
#[rt::test]
async fn long_paths_are_cut_to_one_result() {
    let r = Rig::new();
    let long = |i: usize| format!("packages/feature/{i:03}-{}", "d".repeat(180));
    let names: Vec<String> = (0..200).map(long).collect();
    let file = |i| json!({ "path": format!("new/{}", long(i)), "oldPath": format!("old/{}", long(i)), "status": "renamed", "staged": true, "unstaged": false });
    let files: Vec<Value> = (0..300).map(file).collect();
    r.api.serve("GET", "/api/git/status", 200, json!({ "isRepo": true, "branch": "main", "files": files }));
    let status = r.run(json!({ "project": "acme/api", "view": "status" })).await;
    assert!((59_001..=60_000).contains(&bytes(&status)), "{} bytes", bytes(&status));
    let kept = len(&status, "files");
    assert_eq!((&status["branch"], &status["filesTruncated"], &status["omittedFiles"]), (&json!("main"), &json!(true), &json!(300 - kept)));
    assert_eq!(status["files"], json!(files[..kept]));

    let branch = |name: &String| json!({ "name": name, "upstream": format!("origin/{name}"), "current": false, "ahead": 0, "behind": 0 });
    let local: Vec<Value> = names.iter().map(branch).collect();
    r.api.serve("GET", "/api/git/branches", 200, json!({ "current": "main", "local": local, "remote": names }));
    let branches = r.run(json!({ "project": "acme/api", "view": "branches" })).await;
    assert!(bytes(&branches) <= 60_000, "{} bytes", bytes(&branches));
    let kept = len(&branches, "local");
    assert!(kept > 0);
    assert_eq!((&branches["omittedLocal"], &branches["omittedRemote"]), (&json!(200 - kept), &json!(200 - len(&branches, "remote"))));

    let untracked: Vec<String> = names.iter().map(|name| name.repeat(2)).collect();
    let working = json!({ "isRepo": true, "diff": "+".repeat(200_000), "truncated": false, "untracked": untracked });
    r.api.serve("GET", "/api/git/working-diff", 200, working);
    let working = r.run(json!({ "project": "acme/api", "view": "diff" })).await;
    assert!(bytes(&working) <= 60_000, "{} bytes", bytes(&working));
    let kept = len(&working, "untracked");
    assert!(kept > 0);
    assert_eq!(working["omittedUntracked"], json!(200 - kept));
    assert!(working["diff"].as_str().unwrap().len() > 29_000, "the diff keeps half of the result");
}

/// get_git_state defaults to the chat project, requires an external project, and rejects ignored arguments before approval
#[rt::test]
async fn defaults_and_ignored_arguments() {
    let r = Rig::new();
    r.api.serve("GET", "/api/git/status", 200, json!({ "isRepo": false, "files": [] }));
    let own = ok(&r.execute(json!({ "view": "status" }), r.chat().into()).await);
    assert_eq!(own["project"], "acme/api");
    let homeless = ThreadCaller { project_path: String::new(), workspace: String::new(), ..r.chat() };
    let chat = || ToolCaller::from(r.chat());
    for (args, caller, code, field) in [
        (json!({ "view": "status" }), EXTERNAL, "INVALID_ARGUMENT", "project"),
        (json!({ "view": "status" }), homeless.into(), "PROJECT_NOT_FOUND", "project"),
        (json!({ "project": "acme/nope", "view": "status" }), chat(), "PROJECT_NOT_FOUND", "acme"),
        (json!({ "view": "status", "path": "src/a.ts" }), chat(), "INVALID_ARGUMENT", "path"),
        (json!({ "view": "diff", "staged": true }), chat(), "INVALID_ARGUMENT", "staged"),
        (json!({ "view": "log", "staged": true }), chat(), "INVALID_ARGUMENT", "staged"),
    ] {
        let message = refused(&r.execute(args, caller).await, code);
        assert!(message.contains(field), "{message}");
    }
}
