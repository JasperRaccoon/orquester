//! Port of apps/daemon/src/boxes/remote/exec/git.ts
//!
//! GitService's route into a box: for a project that lives in a box, `git` runs THERE through `orq-agent`, with the same argv,
//! timeouts, buffer caps, per-repo serialization (GitService keys it by the project path, which the box shares) and output parsing as
//! on the host. The git panel's 2 s status polling (`GitWatcher`) calls `GitService::status`, so it runs in the box too. Workflow git
//! triggers are unaffected: they `ls-remote` the remote URL from the host.
//!
//! Env: never the host's. git gets the box user's HOME (so the box's own `~/.gitconfig`, with the workspace identity, HTTPS → SSH
//! rewrites and pinned host keys the box setup writes, applies). Remote access is SSH only, signed by the host's restricted ssh-agent
//! channel (`git_auth.rs`); no key or token is ever in the box.
use super::run::{BoxRunOptions, run_in_box};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxFsKind, BoxFsStat, BoxFsStatParams, BoxOs, BoxPathParams, box_methods, host_to_box_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxReadFileOptions, BoxRegistry, ProjectLocation};
use orq_root_3::git::{GitExecRoute, GitRouteResolver, UntrackedFs, UntrackedStat};
use rt::date::Date;
use rt::path::posix;
use rt::stream::Readable;
use rt::{Error, Result};
use std::rc::Rc;

/// Read at most `length` bytes of a stream.
async fn read_at_most(stream: Readable, length: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunks = stream.iter();
    while let Some(chunk) = chunks.next().await {
        bytes.extend_from_slice(&chunk?);
        if bytes.len() >= length {
            stream.destroy();
            break;
        }
    }
    bytes.truncate(length);
    Ok(bytes)
}

fn to_box(connection: &dyn BoxConnection, host_path: &str) -> Result<String> {
    host_to_box_path(&connection.paths(), host_path)
}

fn no_such_file(path: &str) -> Error {
    Error::new(format!("No such file in the box: {path}")).with_code("ENOENT")
}

async fn stat(connection: &dyn BoxConnection, path: &str, follow_symlinks: Option<bool>) -> Result<BoxFsStat> {
    let params = BoxFsStatParams { path: to_box(connection, path)?, follow_symlinks };
    connection.request(box_methods::FsStat, params, Default::default()).await?.ok_or_else(|| no_such_file(path))
}

/// The box's files, by host-form path (the box mirrors them); mapped to the box at each call.
struct BoxUntrackedFs(Rc<dyn BoxConnection>);
#[async_trait(?Send)]
impl UntrackedFs for BoxUntrackedFs {
    fn sep(&self) -> &'static str {
        if self.0.sys().os == BoxOs::Win32 { "\\" } else { "/" }
    }
    fn join(&self, dir: &str, file: &str) -> String {
        posix::join(&[dir, file])
    }
    async fn lstat(&self, path: &str) -> Result<UntrackedStat> {
        let info = stat(&*self.0, path, Some(false)).await?;
        Ok(UntrackedStat { is_symbolic_link: info.kind == BoxFsKind::Symlink, is_file: info.kind == BoxFsKind::File })
    }
    async fn readlink(&self, path: &str) -> Result<String> {
        let connection = &*self.0;
        let link = to_box(connection, path)?;
        let options = BoxRunOptions { timeout: Some(15_000), ..Default::default() };
        let target = if connection.sys().os == BoxOs::Win32 {
            let args = ["-NoProfile", "-NonInteractive", "-Command", "[Console]::Out.Write((Get-Item -LiteralPath $env:ORQ_LINK).Target)"];
            let env = IndexMap::from_iter([("ORQ_LINK".to_owned(), link)]);
            run_in_box(connection, "powershell.exe", &args, BoxRunOptions { env: Some(env), ..options }).await?
        } else {
            run_in_box(connection, "readlink", &[link], options).await?
        };
        Ok(rt::re!(r"\r?\n$").replace(&target.stdout, ""))
    }
    async fn realpath(&self, path: &str) -> Result<String> {
        let params = BoxPathParams { path: to_box(&*self.0, path)? };
        self.0.request(box_methods::FsRealpath, params, Default::default()).await
    }
    async fn read_head(&self, path: &str, length: usize) -> Result<Vec<u8>> {
        let options = BoxReadFileOptions { length: Some(length as i64), ..Default::default() };
        read_at_most(self.0.read_file(&to_box(&*self.0, path)?, options).await?, length).await
    }
}

/// The git route of one connected box. TS keeps it in a `WeakMap` by connection; it has no state of its own, so here it is made per
/// call (a cached one could not hold the connection it runs on).
pub fn box_git_route(connection: &Rc<dyn BoxConnection>) -> GitExecRoute {
    let (running, dating) = (connection.clone(), connection.clone());
    GitExecRoute {
        runner: Rc::new(move |file, args, options| {
            let connection = running.clone();
            Box::pin(async move {
                let mut env = IndexMap::from_iter([("HOME".to_owned(), connection.sys().home.clone())]);
                env.extend(options.env);
                let options =
                    BoxRunOptions { cwd: Some(options.cwd), env: Some(env), max_buffer: Some(options.max_buffer), timeout: options.timeout, ..Default::default() };
                run_in_box(&*connection, &file, &args, options).await
            })
        }),
        mtime: Rc::new(move |path| {
            let connection = dating.clone();
            Box::pin(async move { Date::new(stat(&*connection, &path, None).await?.mtime_ms).to_iso_string() })
        }),
        fs: Rc::new(BoxUntrackedFs(connection.clone())),
    }
}

/// The resolver GitService takes as `route`: `None` for a host project (decided from the registry alone, so host repos pay nothing),
/// the box's route once it is connected, and the registry's `BOX_NOT_READY` (409) otherwise. `locate` and `require_connected` are used.
pub fn create_box_git_route_resolver(registry: Rc<dyn BoxRegistry>) -> GitRouteResolver {
    Rc::new(move |cwd| {
        let registry = registry.clone();
        Box::pin(async move {
            if matches!(registry.locate(&cwd), ProjectLocation::Host) {
                return Ok(None);
            }
            Ok(registry.require_connected(&cwd).await?.as_ref().map(box_git_route))
        })
    })
}

#[cfg(test)]
#[path = "git_test.rs"]
mod git_test;
