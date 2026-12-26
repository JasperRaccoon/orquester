//! TS covers this module from `import.test.ts` (its store's crate); the outcomes here are what the TS module answers.
use super::*;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};

async fn git(cwd: &str, args: &[&str]) {
    let config = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"];
    let mut env = rt::env::all();
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    let options = ExecFileOptions { cwd: Some(cwd.into()), env: Some(env), ..ExecFileOptions::default() };
    exec_file("git", &[&config[..], args].concat(), options).await.unwrap();
}

/// A bare repository's `file://` URL: `skill.md`, a symlink, a symlink with an odd name.
async fn bare_repo(dir: &TempDir) -> String {
    let work = dir.join("work");
    dir.write("work/skill.md", "hello\n");
    dir.write("work/sub/keep", "");
    symlink("/etc/passwd", &join(&[&work, "sub", "a link\tñ"])).await.unwrap();
    git(dir.path(), &["init", "-q", &work]).await;
    git(&work, &["add", "-A"]).await;
    git(&work, &["commit", "-q", "-m", "skills"]).await;
    git(dir.path(), &["clone", "-q", "--bare", &work, &dir.join("bare.git")]).await;
    format!("file://{}", dir.join("bare.git"))
}

fn options(timeout_ms: i64, bin: Option<String>, allow: Option<&str>) -> GitCloneOptions {
    GitCloneOptions { timeout_ms, bin, allow_protocols: allow.map(Into::into) }
}

#[rt::test]
async fn clones_a_branch_and_restores_symlinks() {
    let dir = temp_dir("orquester-import-git-");
    let url = bare_repo(&dir).await;
    let dest = dir.join("dest");
    git_clone(&url, Some("main"), &dest, options(30_000, None, Some("file"))).await.unwrap();
    assert_eq!(read_file_to_string(&join(&[&dest, "skill.md"])).await.unwrap(), "hello\n");
    assert_eq!(rt::fs::readlink(&join(&[&dest, "sub", "a link\tñ"])).await.unwrap(), "/etc/passwd");
}

#[rt::test]
async fn every_failure_is_an_import_failed_saying_why() {
    let dir = temp_dir("orquester-import-git-");
    let url = bare_repo(&dir).await;
    let script = |name: &str, body: &str| {
        let path = dir.write(name, format!("#!/bin/sh\n{body}\n"));
        rt::fs::sync::chmod(&path, 0o755).unwrap();
        path
    };
    let cases = [
        (None, options(30_000, None, None), "fatal: transport 'file' not allowed"),
        (Some("no-such-branch"), options(30_000, None, Some("file")), "fatal: Remote branch no-such-branch not found in upstream origin"),
        (None, options(30_000, Some("/nope/git".into()), None), "git could not be started: spawn /nope/git ENOENT"),
        (None, options(30_000, Some(script("fails", "exit 3")), None), "git clone failed: exit code 3"),
        (None, options(30_000, Some(script("killed", "kill -9 $$")), None), "git clone failed: exit code SIGKILL"),
        (None, options(30_000, Some(script("long", "printf '%01200d' 0 >&2; exit 1")), None), &format!("git clone failed: {}…", "0".repeat(999))),
        (None, options(600, Some(script("hangs", "exec sleep 60")), None), "Cloning took longer than 1 s and was stopped."),
    ];
    for (i, (r#ref, options, why)) in cases.into_iter().enumerate() {
        let error = git_clone(&url, r#ref, &dir.join(&format!("dest{i}")), options).await.expect_err(why);
        assert_eq!(error.code(), Some("IMPORT_FAILED"));
        assert!(error.message().ends_with(why), "{}", error.message());
    }
}
