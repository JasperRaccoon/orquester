//! Port of apps/daemon/src/boxes/tooling/install.ts
//!
//! Installing one verified tooling archive inside a box, over its `BoxConnection` only: the same stage → verify → extract →
//! smoke-test → rename steps as the host installer (`plugins/ts_rust/installer.rs`).
//!
//! ```text
//! tooling/<tool>/.tmp/<version>-<uuid>/archive.tgz   streamed from the host cache (binary)
//! tooling/<tool>/.tmp/<version>-<uuid>/extract/      `tar -xzf` in the box (`tar.exe` on Windows)
//! tooling/<tool>/versions/<version>/                 the archive's `strip_prefix` dir, renamed in once its entry binary passed the smoke test
//! ```
//!
//! The version dir carries a marker naming the integrity it was installed from, so a provision that finds it in place installs nothing. Any
//! failure removes the staging dir and leaves `versions/` as it was.
use super::types::{ToolArtifact, ToolingStep, ToolingStepError, ToolingTargetContext};
use orq_api_5::api_pkg::{BoxFsChmodParams, BoxFsKind, BoxFsMkdirParams, BoxFsRenameParams, BoxFsRmParams, BoxFsStatParams, BoxOs, BoxPathParams, box_methods};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxConnectionExt, BoxExecOptions, BoxProcessExt, BoxReadFileOptions, BoxRequestOptions, BoxWriteFileOptions,
};
use rt::abort::{AbortController, AbortSignal};
use rt::date::Date;
use rt::fs::{ReadStreamOptions, create_read_stream};
use rt::process::SIGKILL;
use rt::stream::{Readable, finished};
use rt::{Deferred, Error, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Written into each installed version dir: what it was installed from.
pub const TOOLING_INSTALL_MARKER: &str = ".orq-tooling.json";
pub const TOOLING_EXTRACT_TIMEOUT_MS: i64 = 2 * 60_000;
pub const TOOLING_SMOKE_TEST_TIMEOUT_MS: i64 = 30_000;
/// Output kept from a process run in the box (the rest is dropped).
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// How a [`run_in_box`] ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoxRunResult {
    /// `None` when killed by a signal, never started, or timed out.
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    /// Why the process did not start (ENOENT, EACCES, …).
    pub spawn_error: Option<String>,
}

/// What [`run_in_box`] runs.
#[derive(Clone)]
pub struct RunInBoxOptions {
    pub command: String,
    pub args: Vec<String>,
    /// Box path.
    pub cwd: Option<String>,
    pub timeout_ms: i64,
    pub signal: AbortSignal,
}

/// Run a command in the box to completion: no shell, killed at `timeout_ms` or when `signal` aborts (then `timed_out`, or a "cancelled"
/// error).
pub async fn run_in_box(connection: &dyn BoxConnection, options: RunInBoxOptions) -> Result<BoxRunResult> {
    if options.signal.aborted() {
        return Err(Error::new("cancelled"));
    }
    let controller = AbortController::new();
    let timed_out: Rc<Cell<bool>> = Rc::default();
    // A deadline, not a wait: the process ends when it ends.
    let (expired, killing) = (timed_out.clone(), controller.clone());
    let deadline = rt::time::set_timeout(options.timeout_ms, move || {
        expired.set(true);
        killing.abort();
    });
    let cancelled = controller.clone();
    let listener = options.signal.on_abort(move |_| cancelled.abort());
    let result = box_run(connection, &options, controller.signal(), &timed_out).await;
    deadline.clear();
    options.signal.off(listener);
    result
}

async fn box_run(connection: &dyn BoxConnection, options: &RunInBoxOptions, kill: AbortSignal, timed_out: &Cell<bool>) -> Result<BoxRunResult> {
    let proc = connection.exec(BoxExecOptions {
        command: options.command.clone(),
        args: options.args.clone(),
        cwd: options.cwd.clone(),
        signal: Some(kill.clone()),
        ..Default::default()
    })?;
    proc.stdin().end();
    let (stdout, stderr) = (proc.stdout(), proc.stderr());
    let (out, err) = (collect(&stdout), collect(&stderr));
    let killing = proc.clone();
    let kill_on_abort = kill.on_abort(move |_| {
        killing.kill(Some(SIGKILL));
    });
    let outcome: Deferred<Result<(Option<i64>, Option<String>)>> = Deferred::new();
    let exited = outcome.clone();
    proc.once_exit(move |code, signal| {
        exited.resolve(Ok((code, signal.map(str::to_owned))));
    });
    let failed = outcome.clone();
    proc.once_error(move |error| {
        failed.reject(error.clone());
    });
    let outcome = outcome.promise().await;
    kill.off(kill_on_abort);
    if options.signal.aborted() {
        return Err(Error::new("cancelled"));
    }
    let text = |bytes: &RefCell<Vec<u8>>| rt::buffer::to_utf8(&bytes.borrow());
    let (exit_code, signal) = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let timed_out = timed_out.get();
            let spawn_error = (!timed_out).then(|| error.code().unwrap_or(error.message()).to_owned());
            return Ok(BoxRunResult { exit_code: None, signal: None, stdout: text(&out), stderr: text(&err), timed_out, spawn_error });
        }
    };
    // The exit can come before the last output: read both streams to their end.
    let ends = [finished(&stdout), finished(&stderr)];
    let _ = rt::promise::all_settled(ends).await;
    let timed_out = timed_out.get();
    Ok(BoxRunResult { exit_code: exit_code.filter(|_| !timed_out), signal, stdout: text(&out), stderr: text(&err), timed_out, spawn_error: None })
}

/// What the stream says, up to [`MAX_OUTPUT_BYTES`].
fn collect(stream: &Readable) -> Rc<RefCell<Vec<u8>>> {
    let bytes: Rc<RefCell<Vec<u8>>> = Rc::default();
    let to = bytes.clone();
    stream.on_data(move |chunk| {
        let mut bytes = to.borrow_mut();
        let room = MAX_OUTPUT_BYTES.saturating_sub(bytes.len());
        bytes.extend(chunk.iter().take(room));
    });
    bytes
}

/// A small text file from the box; `None` when it does not exist or is larger than `max_bytes` (default 64 KiB). `path` is a box path.
pub async fn read_box_text(connection: &dyn BoxConnection, path: &str, max_bytes: Option<i64>) -> Result<Option<String>> {
    let max_bytes = max_bytes.unwrap_or(64 * 1024);
    let params = BoxFsStatParams { path: path.to_owned(), ..Default::default() };
    let info = match connection.request(box_methods::FsStat, params, BoxRequestOptions::default()).await? {
        Some(info) if info.kind == BoxFsKind::File && info.size <= max_bytes => info,
        _ => return Ok(None),
    };
    // Bounded by the stat's size: a file that grew since is read up to it, and never past `max_bytes`.
    let stream = connection.read_file(path, BoxReadFileOptions { length: Some(info.size), ..Default::default() }).await?;
    let mut all = Vec::new();
    let mut chunks = stream.iter();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if (all.len() + chunk.len()) as i64 > max_bytes {
            stream.destroy();
            return Ok(None);
        }
        all.extend_from_slice(&chunk);
    }
    Ok(Some(rt::buffer::to_utf8(&all)))
}

/// Options of [`install_artifact_in_box`].
#[derive(Clone)]
pub struct InstallArtifactOptions {
    /// The verified archive in the host cache.
    pub archive_path: String,
    pub signal: AbortSignal,
    pub now: Rc<dyn Fn() -> Date>,
}

/// Install `artifact` in the box unless its version dir already holds it. Answers whether anything was installed; fails with a
/// [`ToolingStepError`].
pub async fn install_artifact_in_box(
    connection: &dyn BoxConnection,
    context: &ToolingTargetContext,
    artifact: &ToolArtifact,
    options: InstallArtifactOptions,
) -> Result<bool> {
    let rules = context.path;
    let versions_dir = context.versions_dir(&artifact.tool);
    if is_installed(connection, context, artifact).await {
        return Ok(false);
    }
    let staging_root = rules.join(&[&rules.dirname(&versions_dir), ".tmp"]);
    let staging = rules.join(&[&staging_root, &format!("{}-{}", artifact.version, rt::crypto::random_uuid())]);
    let installed = install_staged(connection, context, artifact, &options, &versions_dir, &staging_root, &staging).await;
    let _ = remove(connection, &staging).await;
    installed.map(|()| true)
}

async fn install_staged(
    connection: &dyn BoxConnection,
    context: &ToolingTargetContext,
    artifact: &ToolArtifact,
    options: &InstallArtifactOptions,
    versions_dir: &str,
    staging_root: &str,
    staging: &str,
) -> Result<()> {
    let rules = context.path;
    let windows = context.target.os == BoxOs::Win32;
    let version_dir = context.version_dir(&artifact.tool, &artifact.version);
    let entry_segments: Vec<&str> = artifact.entry.split('/').collect();
    let signal = &options.signal;
    step(ToolingStep::Upload, signal, async {
        // Leftovers of a provision cut short (provisions of one box run one at a time).
        remove(connection, staging_root).await?;
        let extract = BoxFsMkdirParams { path: rules.join(&[staging, "extract"]), recursive: Some(true), mode: Some(0o700) };
        connection.request(box_methods::FsMkdir, extract, BoxRequestOptions::default()).await?;
        let archive = rules.join(&[staging, "archive.tgz"]);
        let source: Readable = create_read_stream(&options.archive_path, ReadStreamOptions::default()).into();
        connection.write_file(&archive, source.into(), BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) }).await?;
        let landed = BoxFsStatParams { path: archive, ..Default::default() };
        let landed = connection.request(box_methods::FsStat, landed, BoxRequestOptions::default());
        let (sent, landed) = rt::promise::finish2(rt::fs::stat(&options.archive_path), landed).await?;
        let landed = landed.map(|landed| landed.size);
        if landed != Some(sent.size) {
            return Err(Error::new(format!("the box received {} of {} bytes", landed.unwrap_or(0), sent.size)));
        }
        Ok(())
    })
    .await?;

    let mut install_dir = vec![staging, "extract"];
    install_dir.extend(artifact.strip_prefix.split('/').filter(|part| !part.is_empty()));
    let install_dir = rules.join(&install_dir);
    let mut binary = vec![install_dir.as_str()];
    binary.extend(&entry_segments);
    let binary = rules.join(&binary);
    step(ToolingStep::Extract, signal, async {
        // Relative archive path with cwd: GNU tar would read a `C:`-style path as a remote host.
        let tar = RunInBoxOptions {
            command: if windows { "tar.exe" } else { "tar" }.to_owned(),
            args: ["-xzf", "archive.tgz", "-C", "extract"].map(str::to_owned).to_vec(),
            cwd: Some(staging.to_owned()),
            timeout_ms: TOOLING_EXTRACT_TIMEOUT_MS,
            signal: signal.clone(),
        };
        let result = run_in_box(connection, tar).await?;
        if let Some(spawn_error) = result.spawn_error.filter(|error| !error.is_empty()) {
            return Err(Error::new(format!("tar failed to start ({spawn_error})")));
        }
        if result.timed_out {
            return Err(Error::new(format!("tar did not finish within {}s", TOOLING_EXTRACT_TIMEOUT_MS / 1000)));
        }
        if result.exit_code != Some(0) {
            let detail = rt::re!(r"\r?\n").split(rt::str16::trim(&result.stderr)).first().copied().unwrap_or_default();
            if !detail.is_empty() {
                return Err(Error::new(format!("tar failed: {detail}")));
            }
            let ended = result.exit_code.map(|code| code.to_string()).or(result.signal);
            return Err(Error::new(format!("tar exited with {}", ended.as_deref().unwrap_or("null"))));
        }
        let info = BoxFsStatParams { path: binary.clone(), ..Default::default() };
        let info = connection.request(box_methods::FsStat, info, BoxRequestOptions::default()).await?;
        if info.is_none_or(|info| info.kind != BoxFsKind::File) {
            // The path inside the archive below its top dir: `lib/tsc` (tsc-rs), `tsrs`.
            let inside = artifact.strip_prefix.split('/').skip(1).chain(entry_segments.iter().copied()).filter(|part| !part.is_empty());
            return Err(Error::new(format!("the archive has no {}", inside.collect::<Vec<_>>().join("/"))));
        }
        if !windows {
            for path in [&install_dir, &binary] {
                let params = BoxFsChmodParams { path: path.clone(), mode: 0o755 };
                connection.request(box_methods::FsChmod, params, BoxRequestOptions::default()).await?;
            }
        }
        Ok(())
    })
    .await?;

    let smoke_test = &artifact.smoke_test;
    step(ToolingStep::SmokeTest, signal, async {
        let timeout_ms = smoke_test.timeout_ms.unwrap_or(TOOLING_SMOKE_TEST_TIMEOUT_MS);
        let name = format!("{} {}", artifact.tool, smoke_test.args.join(" "));
        let name = rt::str16::trim(&name);
        let run = RunInBoxOptions {
            command: binary.clone(),
            args: smoke_test.args.clone(),
            cwd: Some(install_dir.clone()),
            timeout_ms,
            signal: signal.clone(),
        };
        let result = run_in_box(connection, run).await?;
        if let Some(spawn_error) = result.spawn_error.filter(|error| !error.is_empty()) {
            return Err(Error::new(format!("{name} failed to start ({spawn_error})")));
        }
        if result.timed_out {
            return Err(Error::new(format!("{name} did not finish within {}s", rt::num::round_i64(timeout_ms as f64 / 1000.0))));
        }
        if result.exit_code != Some(0) {
            let ended = result.exit_code.map_or_else(|| "a signal".to_owned(), |code| format!("code {code}"));
            return Err(Error::new(format!("{name} exited with {ended}")));
        }
        if !rt::re!(r"\r?\n").split(&result.stdout).iter().any(|line| line.starts_with(&smoke_test.expect_line_prefix)) {
            return Err(Error::new(format!("{name} printed no \"{}\" line", rt::str16::trim(&smoke_test.expect_line_prefix))));
        }
        Ok(())
    })
    .await?;

    step(ToolingStep::Install, signal, async {
        let marker = serde_json::json!({
            "tool": artifact.tool,
            "version": artifact.version,
            "integrity": artifact.integrity,
            "installedAt": (options.now)().to_iso_string()?,
        });
        let marker = format!("{}\n", rt::json::stringify(&marker));
        let marker_path = rules.join(&[&install_dir, TOOLING_INSTALL_MARKER]);
        connection.write_file(&marker_path, marker.into(), BoxWriteFileOptions { mode: Some(0o644), mkdirs: None }).await?;
        let versions = BoxFsMkdirParams { path: versions_dir.to_owned(), recursive: Some(true), mode: None };
        connection.request(box_methods::FsMkdir, versions, BoxRequestOptions::default()).await?;
        // A dir of this version without a matching marker is an older or broken install.
        remove(connection, &version_dir).await?;
        let rename = BoxFsRenameParams { from: install_dir.clone(), to: version_dir.clone(), ..Default::default() };
        connection.request(box_methods::FsRename, rename, BoxRequestOptions::default()).await
    })
    .await
}

/// `fs.rm`, recursive and with `force`.
async fn remove(connection: &dyn BoxConnection, path: &str) -> Result<()> {
    let params = BoxFsRmParams { path: path.to_owned(), recursive: Some(true), force: Some(true) };
    connection.request(box_methods::FsRm, params, BoxRequestOptions::default()).await
}

/// Whether the version dir holds this exact release (marker integrity and entry binary).
async fn is_installed(connection: &dyn BoxConnection, context: &ToolingTargetContext, artifact: &ToolArtifact) -> bool {
    let version_dir = context.version_dir(&artifact.tool, &artifact.version);
    let holds = async {
        let Some(text) = read_box_text(connection, &context.path.join(&[&version_dir, TOOLING_INSTALL_MARKER]), None).await? else {
            return Ok(false);
        };
        if rt::json::parse(&text)?.get("integrity").and_then(|integrity| integrity.as_str()) != Some(&artifact.integrity) {
            return Ok(false);
        }
        let mut entry = vec![version_dir.as_str()];
        entry.extend(artifact.entry.split('/'));
        let entry = BoxFsStatParams { path: context.path.join(&entry), ..Default::default() };
        let entry = connection.request(box_methods::FsStat, entry, BoxRequestOptions::default()).await?;
        Ok::<_, Error>(entry.is_some_and(|entry| entry.kind == BoxFsKind::File))
    };
    holds.await.unwrap_or(false)
}

/// Delete every installed version of `tool` in the box but `keep`. Best effort: a running binary on Windows cannot go.
pub async fn prune_box_versions(connection: &dyn BoxConnection, context: &ToolingTargetContext, tool: &str, keep: &str) {
    let versions_dir = context.versions_dir(tool);
    let params = rt::json::to_value(&BoxPathParams { path: versions_dir.clone() });
    // Read by name alone: an entry with an odd kind goes too.
    let entries = connection.request_value("fs.readdir", params, BoxRequestOptions::default()).await.unwrap_or_default();
    for name in entries.as_array().into_iter().flatten().filter_map(|entry| entry.get("name")?.as_str()) {
        if name != keep {
            let _ = remove(connection, &context.path.join(&[&versions_dir, name])).await;
        }
    }
}

/// Run one step: abort-aware, any failure answered as a [`ToolingStepError`] for that step.
async fn step(name: ToolingStep, signal: &AbortSignal, body: impl Future<Output = Result<()>>) -> Result<()> {
    if signal.aborted() {
        return Err(ToolingStepError::new(name, "cancelled").into());
    }
    let Err(error) = body.await else { return Ok(()) };
    if error.is::<ToolingStepError>() {
        return Err(error);
    }
    let message = if signal.aborted() { "cancelled" } else { error.message() };
    Err(ToolingStepError::new(name, message).into())
}

#[cfg(test)]
#[path = "install_test.rs"]
mod install_test;
