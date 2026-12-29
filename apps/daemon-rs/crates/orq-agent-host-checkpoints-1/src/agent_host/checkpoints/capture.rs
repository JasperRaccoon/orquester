//! Port of apps/daemon/src/agent-host/checkpoints/capture.ts
//!
//! Checkpoints: capturing one tree into a hidden ref.
//!
//! The whole capture runs against an **isolated temporary index** placed inside the repository's git common dir (not `TMPDIR`, so it shares
//! the object store and survives `ProtectSystem=strict`), with a fixed author/committer identity so a capture never depends on the user's git
//! config. The user's index, HEAD, branches, stash and visible reflog are never written.
//!
//! `git add -A` → `git write-tree` → `git commit-tree` → `git update-ref`.
//!
//! Ported from T3 Code (MIT): apps/server/src/vcs/GitVcsDriver.ts
use indexmap::IndexMap;
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::{GitError, GitExitError, GitRunInput, GitRunner, GitRunnerFiles};
use rt::abort::{AbortController, AbortSignal};
use rt::fs::{self, RmOptions};
use rt::time::set_timeout;
use rt::{Result, crypto, path, promise, str16};
use std::cell::RefCell;
use std::rc::Rc;

const CHECKPOINT_CAPTURE_OPERATION: &str = "checkpoints.capture";

const CHECKPOINT_RECOVERY_MAX_CANDIDATES: usize = 64;
const CHECKPOINT_RECOVERY_TIMEOUT_MS: i64 = 5_000;
const WORKSPACE_FILES_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `core.fsmonitor=false` keeps a user's fsmonitor daemon out of our private index;
/// `sparse.expectFilesOutsideOfPatterns=false` overrides a user's `true`, so git still clears skip-worktree on files present outside the cone
/// and the capture sees their contents.
const INDEX_CONFIG: [&str; 4] = ["-c", "core.fsmonitor=false", "-c", "sparse.expectFilesOutsideOfPatterns=false"];

/// Git renames loose objects and refs into place without fsync by default, so an unclean restart can leave 0-byte files under
/// `refs/orquester/**` that break every later fetch and push. Checkpoint writes flush before they are published; macOS defaults to
/// writeout-only, which does not reach the disk.
const DURABLE_WRITE: [&str; 4] = ["-c", "core.fsync=objects,reference", "-c", "core.fsyncMethod=fsync"];

const IDENTITY_ENV: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Orquester"),
    ("GIT_AUTHOR_EMAIL", "orquester@localhost"),
    ("GIT_COMMITTER_NAME", "Orquester"),
    ("GIT_COMMITTER_EMAIL", "orquester@localhost"),
];

/// The git env vars a nested-repo probe must NOT inherit from this capture.
const NESTED_REPO_ENV: [&str; 6] =
    ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES"];

/// [`GitRunInput::env`].
type CaptureEnv = IndexMap<String, Option<String>>;

/// [`capture_checkpoint`]'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureInput {
    pub cwd: String,
    /// The full ref name to publish, from `checkpoint_ref_for_thread_turn`.
    pub r#ref: String,
}

fn args(parts: &[&[&str]]) -> Vec<String> {
    parts.iter().flat_map(|part| part.iter()).map(|arg| (*arg).to_owned()).collect()
}

/// True when `cwd` sits inside a git work tree. A non-git project skips silently: a missing directory, no git binary, a hung probe all mean
/// "no checkpoints here", never "fail the turn". A box that cannot answer is an error, because whether it holds checkpoints is then unknown.
pub async fn is_inside_work_tree(runner: &dyn GitRunner, cwd: &str) -> Result<bool> {
    let in_box = runner.files_for(cwd).await?.is_some();
    let result = runner
        .run(GitRunInput {
            operation: "checkpoints.isInsideWorkTree".to_owned(),
            cwd: cwd.to_owned(),
            args: args(&[&["rev-parse", "--is-inside-work-tree"]]),
            allow_non_zero_exit: true,
            timeout_ms: Some(10_000),
            max_output_bytes: Some(4_096),
            ..Default::default()
        })
        .await;
    match result {
        Ok(result) => Ok(result.exit_code == 0 && str16::trim(&result.stdout) == "true"),
        Err(error) if in_box && !matches!(error.code().as_deref(), Some("ENOENT" | "ENOTDIR")) => Err(error),
        Err(_) => Ok(false),
    }
}

async fn resolve_git_common_dir(runner: &dyn GitRunner, cwd: &str) -> Result<String> {
    let result = runner
        .run(GitRunInput {
            operation: "checkpoints.resolveGitCommonDir".to_owned(),
            cwd: cwd.to_owned(),
            args: args(&[&["rev-parse", "--git-common-dir"]]),
            max_output_bytes: Some(64 * 1024),
            ..Default::default()
        })
        .await?;
    let git_common_dir = str16::trim(&result.stdout);
    // git in a Windows box prints an absolute path as `C:/…`.
    let absolute = path::is_absolute(git_common_dir) || rt::re!(r"^[A-Za-z]:[\\/]").test(git_common_dir);
    Ok(if absolute { git_common_dir.to_owned() } else { path::resolve(&[cwd, git_common_dir]) })
}

/// `nested` is a repository below `cwd` and the recovery budget's signal. It is probed with `-C`, not from another `cwd`: the runner is picked
/// by `cwd`, and the nested repository is where the project's is. The probe must die with the budget: without the signal an unresponsive nested
/// mount would run to the runner's 30 s default and turn "5 s total" into ~35 s.
async fn has_head_commit(runner: &dyn GitRunner, cwd: &str, env: CaptureEnv, nested: Option<(&str, &AbortSignal)>) -> Result<bool> {
    let directory: &[&str] = &nested.map_or(vec![], |(directory, _)| vec!["-C", directory]);
    let result = runner
        .run(GitRunInput {
            operation: CHECKPOINT_CAPTURE_OPERATION.to_owned(),
            cwd: cwd.to_owned(),
            args: args(&[directory, &["rev-parse", "--verify", "HEAD"]]),
            allow_non_zero_exit: true,
            max_output_bytes: Some(4_096),
            env,
            signal: nested.map(|(_, signal)| signal.clone()),
            timeout_ms: nested.map(|_| CHECKPOINT_RECOVERY_TIMEOUT_MS),
            ..Default::default()
        })
        .await?;
    Ok(result.exit_code == 0)
}

/// The commit a checkpoint ref points at, or `None` when the ref is absent.
pub async fn resolve_checkpoint_commit(runner: &dyn GitRunner, cwd: &str, r#ref: &str) -> Result<Option<String>> {
    let result = runner
        .run(GitRunInput {
            operation: "checkpoints.resolveCheckpointCommit".to_owned(),
            cwd: cwd.to_owned(),
            args: args(&[&["rev-parse", "--verify", "--quiet", &format!("{ref}^{{commit}}")]]),
            allow_non_zero_exit: true,
            max_output_bytes: Some(4_096),
            ..Default::default()
        })
        .await?;
    if result.exit_code != 0 {
        return Ok(None);
    }
    let commit = str16::trim(&result.stdout);
    Ok((!commit.is_empty()).then(|| commit.to_owned()))
}

/// One capture: every git command of it runs in `cwd` with `env`.
struct Capture<'a> {
    runner: &'a dyn GitRunner,
    cwd: &'a str,
    temp_index_path: String,
    /// [`IDENTITY_ENV`] and the temporary index.
    env: CaptureEnv,
    /// boxes: a repository in a box has its files there ([`GitRunner::files_for`]).
    remote_files: Option<Rc<dyn GitRunnerFiles>>,
}

/// Capture the working tree (tracked + staged + untracked-nonignored) into `input.ref`. Ignored files are never staged: `-A` respects
/// `.gitignore`, so a checkpoint is exactly what the diff shows.
///
/// The temporary index is removed at the end, so the caller must not drop this future half way: run it inside `rt::spawn`.
pub async fn capture_checkpoint(runner: &dyn GitRunner, input: CaptureInput) -> Result<()> {
    let CaptureInput { cwd, r#ref } = &input;
    let remote_files = runner.files_for(cwd).await?;
    let git_common_dir = resolve_git_common_dir(runner, cwd).await?;
    let temp_index_path = path::join(&[&git_common_dir, &format!("orq-checkpoint-index-{}", crypto::random_uuid())]);
    let mut env: CaptureEnv = IDENTITY_ENV.iter().map(|(key, value)| ((*key).to_owned(), Some((*value).to_owned()))).collect();
    env.insert("GIT_INDEX_FILE".to_owned(), Some(temp_index_path.clone()));
    let capture = Capture { runner, cwd, temp_index_path, env, remote_files };
    let result = capture.publish(r#ref).await;
    capture.cleanup_temp_index().await;
    result
}

impl Capture<'_> {
    /// A command of this capture: its operation, directory and environment.
    fn command(&self, args: Vec<String>) -> GitRunInput {
        GitRunInput { operation: CHECKPOINT_CAPTURE_OPERATION.to_owned(), cwd: self.cwd.to_owned(), args, env: self.env.clone(), ..Default::default() }
    }

    /// Forced process termination can leave git's private index lock behind, and a stale lock poisons every later capture.
    async fn cleanup_temp_index(&self) {
        let targets = [self.temp_index_path.clone(), format!("{}.lock", self.temp_index_path)];
        promise::all_settled(targets.map(|target| {
            let remote_files = self.remote_files.clone();
            async move {
                let _ = match remote_files {
                    Some(files) => files.rm(&target).await,
                    None => fs::rm(&target, RmOptions::FORCE).await,
                };
            }
        }))
        .await;
    }

    async fn publish(&self, r#ref: &str) -> Result<()> {
        let head_exists = has_head_commit(self.runner, self.cwd, self.env.clone(), None).await?;
        let mut sparse_checkout = self.is_sparse_checkout().await?;
        if sparse_checkout {
            // `git add --sparse` only exists from 2.34; without it the flag below would fail the whole capture on an old git.
            let help = self
                .runner
                .run(GitRunInput { allow_non_zero_exit: true, max_output_bytes: Some(64 * 1024), ..self.command(args(&[&["add", "-h"]])) })
                .await?;
            sparse_checkout = rt::re!(r"--(?:\[no-\])?sparse\b").test(&format!("{}{}", help.stdout, help.stderr));
        }

        if head_exists {
            // boxes: the reuse writes the copied index's timestamps, which only a local file allows.
            let reused_index = self.remote_files.is_none() && self.reuse_live_index(sparse_checkout).await.unwrap_or(false);
            if !reused_index {
                if sparse_checkout {
                    let cone = self
                        .runner
                        .run(GitRunInput {
                            allow_non_zero_exit: true,
                            max_output_bytes: Some(4_096),
                            ..self.command(args(&[&["config", "--bool", "core.sparseCheckoutCone"]]))
                        })
                        .await?;
                    // Rebuilding a non-cone index loses exclusions; refuse rather than publish false deletions for present-but-skipped
                    // files.
                    if str16::trim(&cone.stdout) != "true" {
                        return Err(
                            GitError::new(CHECKPOINT_CAPTURE_OPERATION, "cannot rebuild a checkpoint index for a non-cone sparse checkout").into()
                        );
                    }
                }
                self.cleanup_temp_index().await;
                // A fresh sparse index represents excluded directories without marking them deleted.
                let read_tree = if sparse_checkout {
                    args(&[&INDEX_CONFIG, &["-c", "index.sparse=true", "read-tree", "--reset", "HEAD"]])
                } else {
                    args(&[&["read-tree", "HEAD"]])
                };
                self.runner.run(GitRunInput { retry_transient: true, ..self.command(read_tree) }).await?;
            }
        }

        self.stage_working_tree(sparse_checkout).await?;

        let write_tree = self
            .runner
            .run(GitRunInput { retry_transient: true, ..self.command(args(&[&INDEX_CONFIG, &DURABLE_WRITE, &["write-tree"]])) })
            .await?;
        let tree_oid = str16::trim(&write_tree.stdout);
        if tree_oid.is_empty() {
            return Err(GitError::new(CHECKPOINT_CAPTURE_OPERATION, "git write-tree returned an empty tree oid").into());
        }

        let message = format!("orquester checkpoint ref={ref}");
        let commit_tree = self
            .runner
            .run(GitRunInput { retry_transient: true, ..self.command(args(&[&DURABLE_WRITE, &["commit-tree", tree_oid, "-m", &message]])) })
            .await?;
        let commit_oid = str16::trim(&commit_tree.stdout);
        if commit_oid.is_empty() {
            return Err(GitError::new(CHECKPOINT_CAPTURE_OPERATION, "git commit-tree returned an empty commit oid").into());
        }

        self.runner
            .run(GitRunInput { retry_transient: true, ..self.command(args(&[&DURABLE_WRITE, &["update-ref", r#ref, commit_oid]])) })
            .await?;
        Ok(())
    }

    async fn is_sparse_checkout(&self) -> Result<bool> {
        let sparse_config = self
            .runner
            .run(GitRunInput {
                allow_non_zero_exit: true,
                max_output_bytes: Some(4_096),
                ..self.command(args(&[&["config", "--bool", "core.sparseCheckout"]]))
            })
            .await?;
        Ok(str16::trim(&sparse_config.stdout) == "true")
    }

    /// Copy the live index and reset it to HEAD, keeping its stat data so `git add` does not have to re-hash the whole tree, and, on a sparse
    /// checkout, so present-but-skipped files are not published as deletions.
    ///
    /// False when the index carries any manual flag (a lowercase `ls-files -v` tag, or a skip-worktree bit that the sparse rules do not
    /// explain), in which case the caller rebuilds a fresh index instead, as it does for any failure here.
    async fn reuse_live_index(&self, sparse_checkout: bool) -> Result<bool> {
        let index_path_result = self
            .runner
            .run(GitRunInput {
                env: CaptureEnv::default(),
                max_output_bytes: Some(64 * 1024),
                ..self.command(args(&[&["rev-parse", "--path-format=absolute", "--git-path", "index"]]))
            })
            .await?;
        let live_path = str16::trim(&index_path_result.stdout);
        let stats = fs::stat(live_path).await?;
        // Stay below the source timestamp even if Date rounded up, preserving git's racy-timestamp check.
        let index_time = ((stats.mtime_ms() - 1.0) / 1000.0).floor();
        if index_time <= 0.0 {
            return Ok(false);
        }
        fs::copy_file(live_path, &self.temp_index_path, 0).await?;
        // Retain stat data only where the copied index already matches HEAD.
        self.runner
            .run(GitRunInput { retry_transient: true, ..self.command(args(&[&INDEX_CONFIG, &["read-tree", "--reset", "HEAD"]])) })
            .await?;
        // read-tree can rewrite the index, so restore its racy timestamp after.
        fs::utimes(&self.temp_index_path, index_time, index_time).await?;

        let scan = Rc::new(RefCell::new(IndexFlagScanner::new(sparse_checkout)));
        let scanner = scan.clone();
        self.runner
            .run(GitRunInput {
                // Inspect every tag but retain almost nothing: the scanner sees each chunk before the cap is applied.
                max_output_bytes: Some(4_096),
                on_stdout_chunk: Some(Rc::new(move |chunk| scanner.borrow_mut().push(chunk))),
                ..self.command(args(&[&INDEX_CONFIG, &["ls-files", "--full-name", "--sparse", "-v", "-z"]]))
            })
            .await?;
        let (special_flags, skipped_paths) = {
            let mut scan = scan.borrow_mut();
            (scan.special, std::mem::take(&mut scan.skipped_paths))
        };

        if !skipped_paths.is_empty() && !special_flags {
            let selected = self
                .runner
                .run(GitRunInput {
                    stdin: Some(format!("{}\0", skipped_paths.join("\0"))),
                    max_output_bytes: Some(1),
                    ..self.command(args(&[&INDEX_CONFIG, &["sparse-checkout", "check-rules", "-z"]]))
                })
                .await?;
            // Any selected skipped file carries a manual flag, not a sparse exclusion.
            if !selected.stdout.is_empty() || selected.stdout_truncated {
                return Ok(false);
            }
        }
        // Sparse git clears skip-worktree for present files; a manual flag still needs a full reset.
        Ok(!special_flags)
    }

    async fn stage_files(&self, sparse_checkout: bool, exclusions: &[String], signal: Option<AbortSignal>) -> Result<()> {
        let sparse: &[&str] = if sparse_checkout { &["--sparse"] } else { &[] };
        // Preserve absent skipped entries, but capture present nonignored files outside the cone.
        let mut args = args(&[&INDEX_CONFIG, &DURABLE_WRITE, &["add"], sparse, &["-A", "--", "."]]);
        args.extend_from_slice(exclusions);
        self.runner.run(GitRunInput { retry_transient: true, signal, ..self.command(args) }).await?;
        Ok(())
    }

    /// `git add -A -- .`, with one bounded retry that excludes untracked embedded repositories: git refuses to stage a nested repo that has no
    /// commit yet. Discovery happens only after staging fails, so an ordinary checkpoint never pays for another file scan.
    async fn stage_working_tree(&self, sparse_checkout: bool) -> Result<()> {
        let Err(error) = self.stage_files(sparse_checkout, &[], None).await else { return Ok(()) };
        if !error.is::<GitExitError>() {
            return Err(error);
        }
        // One budget covers discovery, queued git admission, probes and the retry.
        let controller = AbortController::new();
        let budget = controller.clone();
        let timer = set_timeout(CHECKPOINT_RECOVERY_TIMEOUT_MS, move || budget.abort()).unref();
        let recovered = match self.find_unstageable_nested_repos(&controller.signal()).await {
            Ok(exclusions) if !exclusions.is_empty() => {
                self.stage_files(sparse_checkout, &exclusions, Some(controller.signal())).await.is_ok()
            }
            _ => false,
        };
        timer.clear();
        // The original failure stands: the recovery is a best effort, not a second class of error.
        if recovered { Ok(()) } else { Err(error) }
    }

    async fn find_unstageable_nested_repos(&self, signal: &AbortSignal) -> Result<Vec<String>> {
        let untracked = self
            .runner
            .run(GitRunInput {
                max_output_bytes: Some(WORKSPACE_FILES_MAX_OUTPUT_BYTES),
                signal: Some(signal.clone()),
                ..self.command(args(&[&["ls-files", "--others", "--exclude-standard", "-z", "--", "."]]))
            })
            .await?;
        if untracked.stdout_truncated {
            return Ok(vec![]);
        }
        let candidates: Vec<&str> = untracked.stdout.split('\0').filter(|entry| entry.ends_with('/')).collect();
        // Refuse excessive recovery work before probing any nested repository.
        if candidates.len() > CHECKPOINT_RECOVERY_MAX_CANDIDATES {
            return Ok(vec![]);
        }

        let mut exclusions = vec![];
        for entry in candidates {
            if signal.aborted() {
                return Ok(vec![]);
            }
            // boxes: the nested checkout lives where the repository does.
            let git_dir = path::join(&[self.cwd, entry, ".git"]);
            let has_git_dir = match &self.remote_files {
                Some(files) => files.exists(&git_dir).await.unwrap_or(false),
                None => fs::stat(&git_dir).await.is_ok(),
            };
            if !has_git_dir {
                continue;
            }
            // Discover the child's own repository instead of inheriting ours.
            let mut env = self.env.clone();
            env.extend(NESTED_REPO_ENV.map(|key| (key.to_owned(), None)));
            if !has_head_commit(self.runner, self.cwd, env, Some((entry, signal))).await? {
                exclusions.push(format!(":(exclude,literal){entry}"));
            }
        }
        Ok(exclusions)
    }
}

/// Scans `git ls-files -v -z` output byte by byte. Each record is `<tag><space><path>\0`; a lowercase tag means assume-unchanged, and `S` means
/// skip-worktree: manual when the checkout is not sparse.
struct IndexFlagScanner {
    sparse_checkout: bool,
    special: bool,
    record_start: bool,
    skipped: bool,
    record: Vec<u8>,
    skipped_paths: Vec<String>,
}
impl IndexFlagScanner {
    fn new(sparse_checkout: bool) -> Self {
        Self { sparse_checkout, special: false, record_start: true, skipped: false, record: vec![], skipped_paths: vec![] }
    }
    fn push(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            if self.record_start {
                self.skipped = byte == b'S';
            }
            if self.skipped && self.sparse_checkout {
                if byte != 0 {
                    self.record.push(byte);
                } else {
                    let record = std::mem::take(&mut self.record);
                    // Not "/": a file, not a sparse directory entry.
                    if record.last() != Some(&b'/') {
                        match std::str::from_utf8(record.get(2..).unwrap_or_default()) {
                            Ok(name) => self.skipped_paths.push(name.to_owned()),
                            Err(_) => self.special = true,
                        }
                    }
                }
            }
            if self.record_start && (byte.is_ascii_lowercase() || (!self.sparse_checkout && byte == b'S')) {
                self.special = true;
            }
            self.record_start = byte == 0;
        }
    }
}
