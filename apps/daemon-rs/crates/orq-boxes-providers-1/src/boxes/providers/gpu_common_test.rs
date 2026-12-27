use super::detached_start_command;
use rt::fs::{self, WatchOptions};
use rt::process::{self, SpawnOptions, SpawnSyncOptions, Stdio};
use rt::testing::temp_dir;
use rt::{Deferred, Error, Result};

// Each test runs `detached_start_command` the way a provider does (`<shell> -c <line>`), with a stand-in bootstrap that blocks on a
// FIFO until that shell has exited, then reports whether its file still exists and whether any process above it still carries the
// command line (the token rides in its base64).

/// "detachedStartCommand (sh): the bootstrap deletes its file and no ancestor keeps the command line"
#[rt::test]
async fn detached_start_command_sh() -> Result<()> {
    run_start_command("sh").await
}

/// "detachedStartCommand (bash): the bootstrap deletes its file and no ancestor keeps the command line"
#[rt::test]
async fn detached_start_command_bash() -> Result<()> {
    run_start_command("bash").await
}

async fn run_start_command(shell_name: &str) -> Result<()> {
    let status = |file: &str, args: &[&str]| process::spawn_sync(file, args, SpawnSyncOptions::default()).map(|run| run.status);
    if !cfg!(target_os = "linux") || status(shell_name, &["-c", "true"])? != Some(0) {
        return Ok(());
    }
    let dir = temp_dir("orq-gpu-start-");
    let fifo = dir.join("go");
    let report = dir.join("report");
    assert_eq!(status("mkfifo", &[&fifo])?, Some(0));
    let marker = "ORQ-TEST-BOOTSTRAP-TOKEN-0123456789";
    let script = format!(
        r#"#!/bin/sh
# {marker}
read go < '{fifo}'
if [ -e "$0" ]; then file=kept; else file=deleted; fi
leak=none
pid=$$
while [ "$pid" -gt 1 ]; do
  pid=$(awk '{{ print $4 }}' "/proc/$pid/stat" 2>/dev/null) || break
  [ -n "$pid" ] && [ "$pid" -gt 1 ] || break
  if tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null | grep -q -- 'base64 -d'; then leak=$pid; fi
done
echo "file=$file leak=$leak" > '{report}.tmp'
mv '{report}.tmp' '{report}'
"#
    );
    let line = detached_start_command(&script);
    assert!(!line.contains(marker), "the token travels only base64-encoded");
    let mut env = rt::env::all();
    env.insert("TMPDIR".into(), dir.path().into());
    let shell = process::spawn(shell_name, &["-c", &line], SpawnOptions { env: Some(env), stdio: Stdio::Ignore.into(), ..Default::default() })?;
    let exited = Deferred::new();
    let exit = exited.promise();
    shell.once_exit(move |code, _| {
        exited.resolve(code);
    });
    assert_eq!(exit.await, Some(0));
    // The provider's shell is gone: let the bootstrap look around.
    fs::write_file(&fifo, "go\n").await?;
    assert_eq!(wait_for_file(dir.path(), report).await?.trim(), "file=deleted leak=none");
    Ok(())
}

/// Resolves with the file's content once it exists (the stand-in renames it into place).
async fn wait_for_file(dir: &str, path: String) -> Result<String> {
    let found = Deferred::new();
    let read = {
        let (found, path) = (found.clone(), path.clone());
        move || {
            let (found, path) = (found.clone(), path.clone());
            rt::spawn(async move {
                if let Ok(content) = fs::read_file_to_string(&path).await {
                    found.resolve(content);
                }
            })
            .detach();
        }
    };
    let on_change = read.clone();
    let watcher = fs::watch(dir, WatchOptions::default(), move |_| on_change())?;
    read();
    let content = rt::time::timeout(20_000, found.promise()).await;
    watcher.close();
    content.ok_or_else(|| Error::new(format!("{path} never appeared")))
}
