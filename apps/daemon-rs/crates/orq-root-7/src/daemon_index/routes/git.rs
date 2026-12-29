//! A project's repo as a GitHub-Desktop-style tab. Stateless: every route resolves and sandboxes `path` (the project dir) to the fs root as
//! the file routes do, then shells out via `GitService`. Allowed on both transports (no secret is returned).
use super::{body, git_error, given, no_method, on, path_argument, query, refuse, words};
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::services::present;
use fastify::{Payload, Reply, Request};
use orq_api_5::api_pkg::GitOpResult;
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_root_3::git::{GitDiffOptions, GitLogOptions, GitService, GitStashCreateOptions, working_diff_max_bytes};
use rt::json::{Value, truthy, truthy_opt};
use rt::{LocalBoxFuture, Result, json, num, str16};
use serde::Serialize;
use std::future::Future;
use std::rc::Rc;

/// The `/api/git` routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    // The repo's status (isRepo:false, never an error, for a directory that is no repo). Paths are relative to the repo's top directory;
    // with `relativeTo=project`, to `path`.
    app.get("/api/git/status", on(ctx, |ctx, request, reply| async move {
        let in_project = in_project(&request);
        read(&ctx, &request, &reply, |git, cwd| async move {
            if in_project { git.status_in_project(&cwd).await } else { git.status(&cwd).await }
        })
        .await
    }));
    // The uncommitted changes as ONE patch, cut to `maxBytes` (a saved prompt's `{diff}`), plus the untracked files (`relativeTo`
    // as for status).
    app.get("/api/git/working-diff", on(ctx, |ctx, request, reply| async move {
        let max_bytes = working_diff_max_bytes(request.query().get("maxBytes"));
        let in_project = in_project(&request);
        read(&ctx, &request, &reply, |git, cwd| async move {
            if in_project { git.working_diff_in_project(&cwd, max_bytes).await } else { git.working_diff(&cwd, max_bytes).await }
        })
        .await
    }));
    app.get("/api/git/diff", on(ctx, diff));
    app.get("/api/git/log", on(ctx, log));
    app.get("/api/git/commit", on(ctx, commit_detail));
    app.get("/api/git/branches", on(ctx, |ctx, request, reply| async move {
        read(&ctx, &request, &reply, |git, cwd| async move { git.branches(&cwd).await }).await
    }));
    // Stage or unstage the files (everything when `files` is empty).
    app.post("/api/git/stage", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move { git.stage(&cwd, &pathspecs(&body)).await }).await
    }));
    app.post("/api/git/unstage", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move { git.unstage(&cwd, &pathspecs(&body)).await }).await
    }));
    // Commit the staged changes (the identity comes from ambient/includeIf config).
    app.post("/api/git/commit", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move {
            let summary = words(&body, "summary", "summary?.trim")?.unwrap_or("");
            // Read once there is a summary, and only when it is truthy.
            let described = !str16::trim(summary).is_empty() && truthy_opt(body.get("description"));
            let description = if described { words(&body, "description", "description.trim")? } else { None };
            git.commit(&cwd, summary, description).await
        })
        .await
    }));
    // Discard the files' working-tree changes (destructive; client-gated).
    app.post("/api/git/discard", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move { git.discard(&cwd, &discarded(&body)?).await }).await
    }));
    app.post("/api/git/fetch", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, _| async move { git.fetch(&cwd).await }).await
    }));
    app.post("/api/git/pull", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, _| async move { git.pull(&cwd).await }).await
    }));
    app.post("/api/git/push", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, _| async move { git.push(&cwd).await }).await
    }));
    app.post("/api/git/checkout", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move { git.checkout(&cwd, words(&body, "branch", "branch?.trim")?.unwrap_or("")).await }).await
    }));
    app.get("/api/git/stashes", on(ctx, |ctx, request, reply| async move {
        read(&ctx, &request, &reply, |git, cwd| async move { git.stash_list(&cwd).await }).await
    }));
    app.post("/api/git/stash", on(ctx, |ctx, request, reply| async move {
        change(&ctx, &request, &reply, |git, cwd, body| async move {
            let message = words(&body, "message", "opts.message?.trim")?.map(str::to_owned);
            let include_untracked = truthy_opt(body.get("includeUntracked"));
            git.stash_create(&cwd, GitStashCreateOptions { message, include_untracked }).await
        })
        .await
    }));
    app.post("/api/git/stash/apply", stash_route(ctx, |git, cwd, index, sha| Box::pin(async move { git.stash_apply(&cwd, index, &sha).await })));
    app.post("/api/git/stash/pop", stash_route(ctx, |git, cwd, index, sha| Box::pin(async move { git.stash_pop(&cwd, index, &sha).await })));
    app.post("/api/git/stash/drop", stash_route(ctx, |git, cwd, index, sha| Box::pin(async move { git.stash_drop(&cwd, index, &sha).await })));
}

/// Run `run` in the checked `path`.
async fn in_repo<T: Serialize, F: Future<Output = Result<T>>>(
    ctx: &ServerContext,
    reply: &Reply,
    path: Result<String>,
    run: impl FnOnce(Rc<GitService>, String) -> F,
) -> Result<Payload> {
    let result = async {
        let cwd = assert_inside_fs_root(&ctx.resolved.fs_root(), &path?).await?;
        run(present(&ctx.services.git, "status")?, cwd).await
    };
    match result.await {
        Ok(value) => super::answer(&value),
        Err(error) => git_error(reply, &error),
    }
}

fn path_required(reply: &Reply) -> Result<Payload> {
    refuse(reply, 400, "INVALID_REQUEST", "path required.")
}

/// A GET over `?path=`.
async fn read<T: Serialize, F: Future<Output = Result<T>>>(
    ctx: &ServerContext,
    request: &Request,
    reply: &Reply,
    run: impl FnOnce(Rc<GitService>, String) -> F,
) -> Result<Payload> {
    let query = query(request);
    if !truthy_opt(query.get("path")) {
        return path_required(reply);
    }
    in_repo(ctx, reply, path_argument(query.get("path")), run).await
}

/// A POST over the body's `path`.
async fn change<F: Future<Output = Result<GitOpResult>>>(
    ctx: &ServerContext,
    request: &Request,
    reply: &Reply,
    run: impl FnOnce(Rc<GitService>, String, Value) -> F,
) -> Result<Payload> {
    let body = body(request);
    if !truthy_opt(body.get("path")) {
        return path_required(reply);
    }
    in_repo(ctx, reply, path_argument(body.get("path")), |git, cwd| run(git, cwd, body)).await
}

/// `files.length > 0 ? [...files] : []` over `body.files ?? []`: what a git command is given, each as the text a process gets of it. What
/// has no length is no file: the command is then for everything. A text is its characters.
fn pathspecs(body: &Value) -> Vec<String> {
    match given(body, "files") {
        Some(Value::Array(files)) => files.iter().map(json::string).collect(),
        Some(Value::String(text)) => text.chars().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// `body.files ?? []` of a discard, which maps each file.
fn discarded(body: &Value) -> Result<Vec<String>> {
    match given(body, "files") {
        None => Ok(Vec::new()),
        Some(Value::String(text)) if text.is_empty() => Ok(Vec::new()),
        Some(Value::Array(files)) => files.iter().map(|file| file.as_str().map(str::to_owned).ok_or_else(|| no_method("file.replace", Some(file)))).collect(),
        files => Err(no_method("files.map", files)),
    }
}

/// `?relativeTo=project`: the paths are relative to the project dir, not to the repo's top directory.
fn in_project(request: &Request) -> bool {
    query(request).get("relativeTo").and_then(Value::as_str) == Some("project")
}

/// Unified diff for one file (working tree, index, or a commit). `file` is relative to the repo's top directory; with `relativeTo=project`,
/// to `path`.
async fn diff(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = query(&request);
    let Some(file) = query.get("file").filter(|file| truthy(file) && truthy_opt(query.get("path"))).map(json::string) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and file required.");
    };
    let staged = query.get("staged").and_then(Value::as_str) == Some("true");
    let options = GitDiffOptions { staged, commit: query.get("commit").map(json::string), in_project: in_project(&request) };
    read(&ctx, &request, &reply, |git, cwd| async move { git.diff(&cwd, &file, options).await }).await
}

/// Commit log (newest first), paged by skip/limit.
async fn log(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    // A parameter given several times is read as `parseInt(list)`: its first.
    let count = |name: &str| query.value(name).filter(|value| value.as_str() != Some("")).map(|value| num::parse_int(&value.to_string(), 10));
    let options = GitLogOptions { skip: count("skip"), limit: count("limit") };
    read(&ctx, &request, &reply, |git, cwd| async move { git.log(&cwd, options).await }).await
}

/// Full detail (metadata + per-file stats) for a single commit.
async fn commit_detail(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = query(&request);
    let Some(sha) = query.get("sha").filter(|sha| truthy(sha) && truthy_opt(query.get("path"))) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "path and sha required.");
    };
    read(&ctx, &request, &reply, |git, cwd| async move {
        git.commit_detail(&cwd, sha.as_str().ok_or_else(|| no_method("sha.trim", Some(sha)))?).await
    })
    .await
}

type StashOperation = fn(Rc<GitService>, String, i64, String) -> LocalBoxFuture<'static, Result<GitOpResult>>;

/// Apply, pop or drop one stash: its POSITION in the list plus the SHA the client saw there. The index alone is a racy handle (another client
/// can push/drop a stash and shift the list under this one, so a Drop would destroy an unrelated, unrecoverable stash): the service re-checks
/// that `stash@{index}` still resolves to `sha` and answers 409 otherwise. No client can name a raw revision here.
fn stash_route(ctx: &Rc<ServerContext>, operation: StashOperation) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, Result<Payload>> + 'static {
    let ctx = ctx.clone();
    move |request, reply| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let body = body(&request);
            let index = body.get("index").filter(|index| index.is_number()).and_then(Value::as_f64);
            let sha = body.get("sha").filter(|sha| truthy(sha)).map(json::string);
            let (true, Some(index), Some(sha)) = (truthy_opt(body.get("path")), index, sha) else {
                return refuse(&reply, 400, "INVALID_REQUEST", "path, index and sha required.");
            };
            // No position in the list: refused by the service.
            let index = num::safe_int(index).unwrap_or(-1);
            in_repo(&ctx, &reply, path_argument(body.get("path")), |git, cwd| operation(git, cwd, index, sha)).await
        })
    }
}
