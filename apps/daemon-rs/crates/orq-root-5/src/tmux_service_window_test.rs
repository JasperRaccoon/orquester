//! Port of apps/daemon/src/tmux-service-window.test.ts: the desktop helpers (`list_service_sessions`, `new_service_window`,
//! `list_service_windows`) against a throwaway `-S` server, never the daemon's.
use super::tmux_test::TestTmux;
use super::*;

/// "service windows: named first window, extra windows, pane pids"
#[rt::test]
async fn named_first_window_extra_windows_and_pane_pids() {
    let Some(TestTmux { ref tmux, .. }) = TestTmux::new("orq-tmux-win-") else {
        return;
    };
    let sleeping = |name: &str, window_name: Option<&str>| NewServiceSessionOptions {
        name: name.into(),
        window_name: window_name.map(Into::into),
        cwd: "/tmp".into(),
        bin: "sleep".into(),
        args: vec!["60".into()],
        ..Default::default()
    };
    tmux.new_service_session(sleeping("orqsvc-desktop-a", Some("host"))).await.expect("a service session");
    let window = NewServiceWindowOptions {
        session: "orqsvc-desktop-a".into(),
        name: "app-one two".into(),
        cwd: "/tmp".into(),
        bin: "sleep".into(),
        args: vec!["60".into()],
        ..Default::default()
    };
    tmux.new_service_window(window).await.expect("a window");
    tmux.new_service_session(sleeping("orqsvc-other", None)).await.expect("another session");

    let windows = tmux.list_service_windows("orqsvc-desktop-a").await.expect("its windows");
    assert_eq!(windows.iter().map(|window| window.name.as_str()).collect::<Vec<_>>(), ["host", "app-one two"]);
    assert!(windows.iter().all(|window| window.pane_pid > 1));
    assert_eq!(tmux.list_service_sessions("orqsvc-desktop-").await.expect("a list"), ["orqsvc-desktop-a"]);
    assert_eq!(tmux.list_service_windows("orqsvc-desktop-missing").await.expect("none"), []);
}

/// "service window helpers keep the orqsvc- guard"
#[rt::test]
async fn helpers_keep_the_orqsvc_guard() {
    let tmux = Tmux::new(path::join(&[&rt::os::tmpdir(), "orquester-guard-must-not-be-created", "tmux.sock"]));
    let window = NewServiceWindowOptions {
        session: "orq-abc".into(),
        name: "x".into(),
        cwd: "/tmp".into(),
        bin: "sleep".into(),
        args: vec!["1".into()],
        ..Default::default()
    };
    let refused = [
        tmux.list_service_sessions("orq-").await.expect_err("a user prefix"),
        tmux.list_service_windows("orq-abc").await.expect_err("a user session"),
        tmux.new_service_window(window).await.expect_err("a window in a user session"),
    ];
    for error in refused {
        assert!(error.message().contains("orqsvc-"), "{error:?}");
    }
}

/// "listServiceSessions is empty when no server runs"
#[rt::test]
async fn list_service_sessions_is_empty_when_no_server_runs() {
    let Some(TestTmux { ref tmux, .. }) = TestTmux::new("orq-tmux-win-") else {
        return;
    };
    assert_eq!(tmux.list_service_sessions("orqsvc-desktop-").await.expect("no server is no error"), Vec::<String>::new());
}
