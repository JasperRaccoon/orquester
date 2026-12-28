//! Port of apps/daemon/src/tmux-history-limit.test.ts
use super::tmux_test::TestTmux;
use super::*;

async fn run(args: &[&str]) -> String {
    let output = rt::process::exec_file("tmux", args, ExecFileOptions::default()).await.expect("tmux runs");
    output.stdout
}

/// "new sessions keep the client's scrollback in history; existing panes keep theirs"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "Homebrew's tmux gives existing panes the new limit too")]
async fn new_sessions_keep_the_clients_scrollback_existing_panes_keep_theirs() {
    let Some(TestTmux { ref tmux, ref dir, ref socket }) = TestTmux::new("orq-tmux-history-") else {
        return;
    };
    let limit = async |name: &str| run(&["-S", socket, "display-message", "-p", "-t", name, "#{history_limit}"]).await.trim().to_owned();

    // A pane an older daemon created, under tmux's default limit (`-f /dev/null`: no user config).
    run(&["-S", socket, "-f", "/dev/null", "new-session", "-d", "-s", "orq-old", "--", "sleep", "60"]).await;
    let before = limit("orq-old").await;

    let options = NewSessionOptions {
        id: "new".into(),
        cols: 80,
        rows: 24,
        cwd: dir.path().into(),
        bin: "sleep".into(),
        args: vec!["60".into()],
        ..Default::default()
    };
    tmux.new_session(options).await.expect("a session");

    assert_eq!(limit("orq-new").await, TERMINAL_SCROLLBACK_LINES.to_string());
    assert_eq!(limit("orq-old").await, before, "an existing pane's history is untouched");
    assert!(tmux.has_session("old").await);
}
