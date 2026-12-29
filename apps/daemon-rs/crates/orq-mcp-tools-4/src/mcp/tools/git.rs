//! Port of apps/daemon/src/mcp/tools/git.ts
//!
//! Catalog family module `git` (get_git_state): read-only views over the
//! daemon's git routes, capped like get_turn_diff. No git write tools.
use super::object;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{GitDiffResponse, GitWorkingDiffResponse, ToolsetId};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{expect_ok, tool_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, fit_json_bytes, fitting_rows, result_bytes};
use orq_mcp_2::mcp::addressing::{ProjectRef, caller_host_path, named_or_own_project};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolCaller, ToolSpec, define_tool,
};
use rt::Result;
use rt::json::{self, Map, Value, set};
use rt::path::{is_absolute, relative, resolve};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::rc::Rc;
use zod::z;

/// Rows a list view keeps before it says `truncated` (each a short record).
const MAX_GIT_FILES: usize = 300;
const MAX_GIT_BRANCHES: usize = 200;
const MAX_GIT_UNTRACKED: usize = 200;
/// A commit body's most characters in `log`.
const MAX_COMMIT_BODY_CHARS: i64 = 1_000;
const DEFAULT_GIT_LOG: i64 = 20;
const MAX_GIT_LOG: i64 = 100;

rt::string_enum! {
    /// get_git_state's `view`.
    enum GitView { Status = "status", Branches = "branches", Log = "log", Diff = "diff" }
}

#[derive(Deserialize)]
struct GitArgs {
    project: Option<String>,
    view: GitView,
    path: Option<String>,
    staged: bool,
    #[serde(with = "rt::serde_ext::int")]
    limit: i64,
}

/// A file of a project: its host path, and its project-relative one.
struct ProjectFile {
    absolute: String,
    relative: String,
}

/// `path` (as the caller spells it, `caller_host_path`) inside the project; refused outside it.
fn file_in_project(project_path: &str, path: &str, caller: &ToolCaller) -> Result<ProjectFile> {
    let absolute = resolve(&[&caller_host_path(caller.thread(), path, project_path)?]);
    let rel = relative(project_path, &absolute);
    if rel.is_empty() || rel == ".." || rel.starts_with("../") || is_absolute(&rel) {
        return Err(tool_error("INVALID_ARGUMENT", format!("path \"{}\" is not a file inside the project.", clip_text(path, MAX_ECHO_CHARS))));
    }
    Ok(ProjectFile { absolute, relative: rel })
}

/// `{ [key]: rows }` in at most `budget` bytes: the first `max` rows that fit and, when some were left out, how many.
fn capped(rows: &[Value], max: usize, key: &str, budget: i64) -> Map<String, Value> {
    let whole = object(json!({ (key): rows }));
    if rows.len() <= max && result_bytes(&whole) <= budget {
        return whole;
    }
    let (first, rest) = key.split_at(1);
    let omitted = format!("omitted{}{rest}", first.to_uppercase());
    let cut = |kept: usize| object(json!({ (key): rows[..kept], (format!("{key}Truncated")): true, (omitted.as_str()): rows.len() - kept }));
    cut(fitting_rows(rows, budget - result_bytes(&cut(0))).min(max))
}

/// A diff text cut to what the rest of the result leaves of one result (as get_turn_diff fits its diff).
fn with_diff(mut frame: Map<String, Value>, diff: &str, cut_already: bool) -> Map<String, Value> {
    set(&mut frame, "diff", "");
    set(&mut frame, "truncated", true);
    let fitted = fit_json_bytes(diff, MAX_RESULT_BYTES - result_bytes(&frame));
    set(&mut frame, "diff", fitted.text);
    set(&mut frame, "truncated", cut_already || fitted.truncated);
    frame
}

/// An argument the view would ignore is refused (before any card): `path` and `staged` belong to a one-file diff.
fn assert_args(args: &GitArgs) -> Result<()> {
    if args.path.is_some() && args.view != GitView::Diff {
        return Err(tool_error("INVALID_ARGUMENT", "path applies to view \"diff\" only."));
    }
    if args.staged && args.path.is_none() {
        let message = "staged applies to a one-file diff: pass path (the whole-tree diff is staged and unstaged changes together).";
        return Err(tool_error("INVALID_ARGUMENT", message));
    }
    Ok(())
}

/// `{ project, commits }`, and that older ones were left out.
fn log_result(label: &str, commits: &[Map<String, Value>], truncated: bool) -> Map<String, Value> {
    let mut result = object(json!({ "project": label, "commits": commits }));
    if truncated {
        set(&mut result, "truncated", true);
    }
    result
}

/// `GET path?path=<project>&…`, its body.
async fn git_read<T: DeserializeOwned>(ctx: &ScopeContext, project: &ProjectRef, path: &str, more: &[(&str, String)]) -> Result<T> {
    let mut query = IndexMap::from([("path".to_owned(), project.path.clone())]);
    query.extend(more.iter().map(|(key, value)| ((*key).to_owned(), value.clone())));
    let opts = DaemonRequestOptions { query: Some(query), ..Default::default() };
    expect_ok(ctx.api.request(DaemonMethod::Get, path, opts).await?)
}

/// `body[key]`, a list, taken out of the body.
fn take_rows(body: &mut Map<String, Value>, key: &str) -> Result<Vec<Value>> {
    json::from_value(json::delete(body, key).unwrap_or_default())
}

async fn run_git_state(args: GitArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let project = named_or_own_project(args.project.as_deref(), &ctx).await?;
    assert_args(&args)?;
    // `${workspace}/${name}`: a resolved project always has both.
    let label = format!("{}/{}", project.workspace.as_deref().unwrap_or("null"), project.name.as_deref().unwrap_or("null"));
    match args.view {
        GitView::Status => {
            let mut status: Map<String, Value> = git_read(&ctx, &project, "/api/git/status", &[("relativeTo", "project".to_owned())]).await?;
            let files = take_rows(&mut status, "files")?;
            let mut result = object(json!({ "project": label }));
            result.extend(status);
            let budget = MAX_RESULT_BYTES - result_bytes(&result);
            result.extend(capped(&files, MAX_GIT_FILES, "files", budget));
            Ok(result)
        }
        GitView::Branches => {
            let mut branches: Map<String, Value> = git_read(&ctx, &project, "/api/git/branches", &[]).await?;
            let mut result = object(json!({ "project": label }));
            if let Some(current) = branches.get("current") {
                set(&mut result, "current", current);
            }
            let (local, remote) = (take_rows(&mut branches, "local")?, take_rows(&mut branches, "remote")?);
            let budget = MAX_RESULT_BYTES - result_bytes(&result);
            // The local branches leave room for what the remote list takes at least: that it was cut, and by how many.
            let local = capped(&local, MAX_GIT_BRANCHES, "local", budget - result_bytes(&capped(&remote, 0, "remote", 0)));
            let remote = capped(&remote, MAX_GIT_BRANCHES, "remote", budget - result_bytes(&local));
            result.extend(local);
            result.extend(remote);
            Ok(result)
        }
        GitView::Log => {
            let mut commits: Vec<Map<String, Value>> = git_read(&ctx, &project, "/api/git/log", &[("limit", args.limit.to_string())]).await?;
            commits.truncate(args.limit as usize);
            for commit in &mut commits {
                let body = clip_text(commit.get("body").and_then(Value::as_str).unwrap_or_default(), MAX_COMMIT_BODY_CHARS);
                set(commit, "body", body);
            }
            // Oldest commits go first when the page would not fit one result.
            let mut kept = commits.len();
            while kept > 0 && result_bytes(&log_result(&label, &commits[..kept], true)) > MAX_RESULT_BYTES {
                kept -= 1;
            }
            Ok(log_result(&label, &commits[..kept], kept < commits.len()))
        }
        GitView::Diff => {
            if let Some(path) = &args.path {
                let file = file_in_project(&project.path, path, &ctx.caller)?;
                let query = [("file", file.relative.clone()), ("relativeTo", "project".to_owned()), ("staged", args.staged.to_string())];
                let res: GitDiffResponse = git_read(&ctx, &project, "/api/git/diff", &query).await?;
                let frame = object(json!({ "project": label, "file": file.relative, "staged": args.staged, "binary": res.binary }));
                return Ok(with_diff(frame, &res.diff, false));
            }
            let query = [("relativeTo", "project".to_owned()), ("maxBytes", MAX_RESULT_BYTES.to_string())];
            let res: GitWorkingDiffResponse = git_read(&ctx, &project, "/api/git/working-diff", &query).await?;
            let mut frame = object(json!({ "project": label, "isRepo": res.is_repo }));
            let untracked: Vec<Value> = res.untracked.into_iter().map(Value::from).collect();
            // The untracked files take at most half of the result: the rest is the diff's.
            frame.extend(capped(&untracked, MAX_GIT_UNTRACKED, "untracked", MAX_RESULT_BYTES / 2));
            Ok(with_diff(frame, &res.diff, res.truncated))
        }
    }
}

fn get_git_state() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "get_git_state".into(),
        title: "Get git state".into(),
        description: "A project's git state. status: branch, upstream, ahead/behind, changed files (paths from the project, as `path` takes them; ../ is outside it). branches. log: newest commits. diff: uncommitted changes vs HEAD plus untracked files, or one file's (`path`, `staged`). Cut to fit (truncated flags).".into(),
        input: z::shape([
            ("project", z::string().min(1).optional().describe("Path or workspace/project.")),
            ("view", z::enum_(GitView::ALL.iter().map(|view| view.as_str()))),
            ("path", z::string().min(1).max(4096).optional().describe("diff: one file in the project.")),
            ("staged", z::boolean().default(false)),
            ("limit", z::number().int().min(1).max(MAX_GIT_LOG).default(DEFAULT_GIT_LOG).describe("log: commits.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::FilesGit,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
    };
    let scope = async |args: GitArgs, ctx: ScopeContext| {
        assert_args(&args)?;
        let project = named_or_own_project(args.project.as_deref(), &ctx).await?;
        let file = args.path.as_deref().map(|path| file_in_project(&project.path, path, &ctx.caller)).transpose()?;
        let paths = file.map(|file| vec![file.absolute]);
        Ok(ScopeClaim { projects: vec![project.path], reads: ScopeReads::Content, paths, ..Default::default() })
    };
    define_tool(OrquesterTool::new(spec, scope, run_git_state))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_git_state()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn git_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
