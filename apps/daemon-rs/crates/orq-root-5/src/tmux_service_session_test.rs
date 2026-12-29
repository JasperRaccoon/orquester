//! Port of apps/daemon/src/tmux-service-session.test.ts
use super::tmux_test::TestTmux;
use super::*;

fn sleeping(name: &str, seconds: &str) -> NewServiceSessionOptions {
    NewServiceSessionOptions { name: name.into(), cwd: "/tmp".into(), bin: "sleep".into(), args: vec![seconds.into()], ..Default::default() }
}

/// "service session lives outside orq- namespace and survives listSessions/reattach scans"
#[rt::test]
async fn service_session_lives_outside_the_orq_namespace() {
    let Some(TestTmux { ref tmux, .. }) = TestTmux::new("orq-tmux-svc-") else {
        return;
    };
    tmux.new_service_session(sleeping("orqsvc-test", "60")).await.expect("a service session");
    assert!(tmux.has_service_session("orqsvc-test").await.expect("an answer"));
    let sessions = tmux.list_sessions().await.expect("an answer");
    assert!(
        !sessions.iter().any(|session| session == "svc-test" || session.contains("orqsvc")),
        "list_sessions (the reaper's input) must not see the service session"
    );
    // Another session keeps the server up, so the answer is tmux's "can't find session": a session that is gone, not a tmux that failed
    // (which is an error).
    tmux.new_service_session(sleeping("orqsvc-keep", "60")).await.expect("another one");
    tmux.kill_service_session("orqsvc-test").await;
    assert!(!tmux.has_service_session("orqsvc-test").await.expect("an answer"));
    tmux.kill_service_session("orqsvc-keep").await;
    assert!(!tmux.has_service_session("orqsvc-keep").await.expect("an answer"), "and no server at all is no session");
}

/// "newServiceSession rejects non-orqsvc names"
#[rt::test]
async fn new_service_session_rejects_non_orqsvc_names() {
    let tmux = Tmux::new(path::join(&[&rt::os::tmpdir(), "orquester-guard-must-not-be-created", "tmux.sock"]));
    for name in ["orq-evil", "random"] {
        let error = tmux.new_service_session(sleeping(name, "1")).await.expect_err(name);
        assert!(error.message().contains("orqsvc-"), "{error:?}");
    }
}
