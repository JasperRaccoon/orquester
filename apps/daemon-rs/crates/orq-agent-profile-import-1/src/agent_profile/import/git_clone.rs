//! Port of apps/daemon/src/agent-profile/import/git-clone.ts
//!
//! Agent profile imports: the default `git clone` (spec §6): argv only (no shell), a shallow single-branch clone with no tags and
//! `core.symlinks=false`, the agent-CLI environment (no daemon secrets) plus git's no-prompt switches, a protocol allowlist, and a
//! deadline after which the process group is killed.
//!
//! With `core.symlinks=false` git checks a repository symlink out as a small file holding the link's target. So that the scan can see
//! (and refuse) it, every path the index records as a symlink (mode 120000) is turned back into a symlink after the clone. Nothing in
//! the import code ever follows one.
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{AgentCliRun, RedactCliOutputOptions, redact_cli_output, run_agent_cli};
use rt::fs::{lstat, read_file_to_string, symlink, unlink};
use rt::path::join;
use rt::{LocalBoxFuture, str16};
use std::rc::Rc;

/// Clones a URL (at a ref, a branch or tag, when given) into a destination that must not exist yet: `(url, ref, dest, options)`.
/// Callers fill `timeout_ms` only; a wrapper around [`git_clone`] may set the rest.
pub type GitCloneFn = Rc<dyn Fn(String, Option<String>, String, GitCloneOptions) -> LocalBoxFuture<'static, rt::Result<()>>>;

/// [`git_clone`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GitCloneOptions {
    pub timeout_ms: i64,
    /// `GIT_ALLOW_PROTOCOL`; `https:ssh` by default. Tests widen it to `file` for a local bare repo.
    pub allow_protocols: Option<String>,
    /// The git binary; `git` on the session PATH by default.
    pub bin: Option<String>,
}

/// Longest git detail an error carries (UTF-16 units).
const DETAIL_MAX: usize = 1000;

/// The `git clone` argv for `url` at `ref` into `dest`.
fn git_clone_args(url: &str, r#ref: Option<&str>, dest: &str) -> Vec<String> {
    let mut args = vec!["clone", "--depth", "1"];
    if let Some(r#ref) = r#ref {
        args.extend(["--branch", r#ref]);
    }
    args.extend(["--no-tags", "--single-branch", "-c", "core.symlinks=false", "--", url, dest]);
    args.into_iter().map(str::to_owned).collect()
}

fn detail(text: &str) -> String {
    let redacted = redact_cli_output(text, &RedactCliOutputOptions::default());
    let trimmed = str16::trim(&redacted);
    if str16::len(trimmed) > DETAIL_MAX { format!("{}…", str16::slice(trimmed, 0, DETAIL_MAX as i64 - 1)) } else { trimmed.to_owned() }
}

/// The default [`GitCloneFn`]. Every failure is a 400 `IMPORT_FAILED` with git's redacted stderr.
pub async fn git_clone(url: &str, r#ref: Option<&str>, dest: &str, options: GitCloneOptions) -> rt::Result<()> {
    let bin = options.bin.as_deref().unwrap_or("git");
    let env: IndexMap<String, String> = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", ""),
        ("SSH_ASKPASS", ""),
        ("GCM_INTERACTIVE", "never"),
        ("GIT_ALLOW_PROTOCOL", options.allow_protocols.as_deref().unwrap_or("https:ssh")),
        ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    let run = AgentCliRun {
        bin: bin.to_owned(),
        args: git_clone_args(url, r#ref, dest),
        timeout_ms: options.timeout_ms,
        env: Some(env),
        kill_grace_ms: Some(500),
        ..AgentCliRun::default()
    };
    let result = match run_agent_cli(run).await {
        Ok(result) => result,
        Err(error) => return Err(profile_errors::import_failed(format!("git could not be started: {}", detail(error.message()))).into()),
    };
    if result.timed_out {
        // `Math.round(timeoutMs / 1000)`.
        let seconds = (options.timeout_ms + 500).div_euclid(1000);
        return Err(profile_errors::import_failed(format!("Cloning took longer than {seconds} s and was stopped.")).into());
    }
    if result.code != Some(0) {
        let mut why = detail(&result.stderr);
        if why.is_empty() {
            let ended = result.code.map(|code| code.to_string()).or_else(|| result.signal.map(|signal| signal.to_string()));
            why = format!("exit code {}", ended.as_deref().unwrap_or("null"));
        }
        return Err(profile_errors::import_failed(format!("git clone failed: {why}")).into());
    }
    restore_symlinks(bin, dest, options.timeout_ms).await
}

/// Turns every index entry of mode 120000 back into a symlink (see the module header).
async fn restore_symlinks(bin: &str, dest: &str, timeout_ms: i64) -> rt::Result<()> {
    let listed = run_agent_cli(AgentCliRun {
        bin: bin.to_owned(),
        args: ["-C", dest, "ls-files", "-s", "-z"].map(str::to_owned).to_vec(),
        timeout_ms,
        kill_grace_ms: Some(500),
        ..AgentCliRun::default()
    })
    .await?;
    if listed.timed_out || listed.code != Some(0) {
        return Err(profile_errors::import_failed(format!("git could not list the clone: {}", detail(&listed.stderr))).into());
    }
    for record in listed.stdout.split('\0') {
        let Some((_, rel)) = record.split_once('\t') else { continue };
        if !record.starts_with("120000 ") {
            continue;
        }
        let path = join(&[dest, rel]);
        match lstat(&path).await {
            Ok(st) if st.is_file() => {}
            _ => continue,
        }
        let Ok(target) = read_file_to_string(&path).await else { continue };
        unlink(&path).await?;
        symlink(if !target.is_empty() && !target.contains('\0') { &target } else { "missing" }, &path).await?;
    }
    Ok(())
}

/// [`git_clone`] as the [`GitCloneFn`] the import stores default to.
pub fn default_git_clone() -> GitCloneFn {
    Rc::new(|url, r#ref, dest, options| Box::pin(async move { git_clone(&url, r#ref.as_deref(), &dest, options).await }))
}

#[cfg(test)]
#[path = "git_clone_test.rs"]
mod git_clone_test;
