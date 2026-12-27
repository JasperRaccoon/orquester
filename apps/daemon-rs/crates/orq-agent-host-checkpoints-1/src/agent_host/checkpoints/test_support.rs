//! Port of apps/daemon/src/agent-host/checkpoints/test-support.ts
//!
//! Test-only helpers: real temporary git repositories.
//!
//! The checkpoint service is almost entirely a conversation with `git`, so its tests talk to real repositories rather than to a mocked
//! process runner: a fake would only assert that we still pass the arguments we already wrote. Nothing here is imported by production code.
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::process::{self, ExecFileOptions, SpawnOptions, exec_file, spawn};
use rt::{Env, Error, Result, buffer, crypto, os, path, promise, sort, str16};
use std::cell::RefCell;
use std::rc::Rc;

const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Test User"),
    ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
    ("GIT_COMMITTER_NAME", "Test User"),
    ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
];

/// A temporary repository, removed by [`TempRepo::cleanup`].
#[derive(Clone, Debug)]
pub struct TempRepo {
    /// The directory [`TempRepo::cleanup`] removes: the work tree's and the fake home's parent.
    root: String,
    /// The work tree.
    pub dir: String,
    /// What the service is handed: PATH and HOME only. No identity: a capture must supply its own, and must not depend on the user's git
    /// config.
    pub git_env: Env,
}
impl TempRepo {
    /// [`TempRepo::git_env`] with [`IDENTITY`].
    fn user_env(&self) -> Env {
        let mut env = self.git_env.clone();
        env.extend(IDENTITY.map(|(key, value)| (key.to_owned(), value.to_owned())));
        env
    }
    async fn run(&self, args: &[&str], env: Env) -> Result<String> {
        let options = ExecFileOptions { cwd: Some(self.dir.clone()), env: Some(env), max_buffer: Some(32 * 1024 * 1024), ..Default::default() };
        Ok(exec_file("git", args, options).await?.stdout)
    }
    /// Run git in the work tree with a full identity (the "user" acting). Its stdout.
    pub async fn git(&self, args: &[&str]) -> Result<String> {
        self.run(args, self.user_env()).await
    }
    /// Run git without taking the index lock, for read-only assertions.
    pub async fn git_read_only(&self, args: &[&str]) -> Result<String> {
        let mut env = self.user_env();
        env.insert("GIT_OPTIONAL_LOCKS".to_owned(), "0".to_owned());
        self.run(args, env).await
    }
    /// Run git with a stdin body (`update-ref --stdin`).
    pub async fn git_stdin(&self, stdin: &str, args: &[&str]) -> Result<String> {
        let child = spawn("git", args, SpawnOptions { cwd: Some(self.dir.clone()), env: Some(self.user_env()), ..Default::default() })?;
        let output: [Rc<RefCell<Vec<u8>>>; 2] = Default::default();
        let [stdout, stderr] = output.clone();
        child.stdout().on_data(move |chunk| stdout.borrow_mut().extend_from_slice(chunk));
        child.stderr().on_data(move |chunk| stderr.borrow_mut().extend_from_slice(chunk));
        child.stdin().end_with(stdin.to_owned());
        let code = child.close_event().await?.code.unwrap_or(0);
        let [stdout, stderr] = output.map(|bytes| buffer::to_utf8(&bytes.borrow()));
        if code != 0 {
            return Err(Error::new(format!("git {} exited {code}: {stderr}", args.first().unwrap_or(&"undefined"))));
        }
        Ok(stdout)
    }
    /// Write a file of the work tree, creating its directories.
    pub async fn write(&self, relative_path: &str, contents: &str) -> Result<()> {
        let target = path::join(&[&self.dir, relative_path]);
        fs::mkdir(&path::dirname(&target), MkdirOptions::RECURSIVE).await?;
        fs::write_file(&target, contents).await
    }
    /// Remove the repository and its home.
    pub async fn cleanup(&self) -> Result<()> {
        fs::rm(&self.root, RmOptions::RECURSIVE_FORCE).await
    }
}

/// A new repository with `main` checked out and no commit.
pub async fn create_temp_repo() -> Result<TempRepo> {
    let root = fs::mkdtemp(&path::join(&[&os::tmpdir(), "orq-ckpt-"])).await?;
    let dir = path::join(&[&root, "work"]);
    let home = path::join(&[&root, "home"]);
    promise::all([dir.clone(), home.clone()].map(|made| async move { fs::mkdir(&made, MkdirOptions::new()).await })).await?;

    let git_env = Env::from([
        ("PATH".to_owned(), process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned())),
        ("HOME".to_owned(), home),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
    ]);
    let repo = TempRepo { root, dir, git_env };
    repo.git(&["init", "-q", "-b", "main", "."]).await?;
    Ok(repo)
}

/// Everything a capture must leave byte-identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserGitState {
    pub index_sha: String,
    pub head: String,
    pub branches: String,
    pub stashes: String,
    pub status: String,
    pub head_reflog: String,
}

/// The user's git state right now. Reads the index bytes FIRST: a later `git status` would refresh its stat cache and rewrite it for reasons
/// that have nothing to do with us.
pub async fn snapshot_user_git_state(repo: &TempRepo) -> Result<UserGitState> {
    let git_dir = path::join(&[&repo.dir, ".git"]);
    let index_bytes = fs::read_file(&path::join(&[&git_dir, "index"])).await.unwrap_or_default();
    Ok(UserGitState {
        index_sha: crypto::sha256_hex(index_bytes),
        head: fs::read_file_to_string(&path::join(&[&git_dir, "HEAD"])).await?,
        branches: repo.git_read_only(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/"]).await?,
        stashes: repo.git_read_only(&["stash", "list"]).await?,
        status: repo.git_read_only(&["status", "--porcelain"]).await?,
        head_reflog: repo.git_read_only(&["reflog", "--format=%H %gs"]).await.unwrap_or_default(),
    })
}

/// The paths a checkpoint ref's tree contains, sorted.
pub async fn tree_paths(repo: &TempRepo, r#ref: &str) -> Result<Vec<String>> {
    let stdout = repo.git_read_only(&["ls-tree", "-r", "--name-only", &format!("{ref}^{{commit}}")]).await?;
    Ok(sorted_lines(&stdout))
}

/// The refs matching `pattern`, sorted.
pub async fn ref_names(repo: &TempRepo, pattern: &str) -> Result<Vec<String>> {
    let stdout = repo.git_read_only(&["for-each-ref", "--format=%(refname)", pattern]).await?;
    Ok(sorted_lines(&stdout))
}

fn sorted_lines(stdout: &str) -> Vec<String> {
    let mut lines = stdout.split('\n').map(str16::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
    sort::sort(&mut lines);
    lines
}
