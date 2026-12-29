//! What the daemon's answer, or its absence, comes to. The direct tests of `profile-refresh.test.ts` are ported in
//! `orq-agent-host-2/tests/part4/profile_refresh.rs`; this file adds the 401, unreadable, cut-off, too-large and timeout answers. Each is the
//! TS client's to the same bytes.
use super::*;
use rt::net::{Server, ServerOptions, Socket, create_server};
use rt::testing::{TempDir, temp_dir};
use std::cell::RefCell;

/// A stand-in daemon that does `answer` once the whole request arrived, and what it was sent.
async fn daemon(dir: &TempDir, answer: impl Fn(&Socket) + 'static) -> (Server, Rc<RefCell<String>>) {
    let seen: Rc<RefCell<String>> = Rc::default();
    let (into, answer) = (seen.clone(), Rc::new(answer));
    let server = create_server(ServerOptions::default(), move |socket| {
        let (into, answer, from) = (into.clone(), answer.clone(), socket.clone());
        socket.on_error(|_| ());
        socket.on_data(move |chunk| {
            into.borrow_mut().push_str(&String::from_utf8_lossy(chunk));
            let whole = into.borrow().ends_with('}');
            if whole {
                answer(&from);
            }
        });
    });
    server.listen(dir.join("daemon.sock")).await.unwrap();
    (server, seen)
}

async fn asked(dir: &TempDir, timeout_ms: Option<i64>) -> LaunchProfileAnswer {
    let path = dir.join("daemon.sock");
    let options = DaemonLaunchProfileClientOptions { socket_path: Rc::new(move || path.clone()), token: "tok".into(), timeout_ms };
    create_daemon_launch_profile_client(options)("t1", "p1", Some(FetchLaunchProfileContext { account_id: "a".into() })).await
}

fn reply(status: i64, body: &str) -> impl Fn(&Socket) + 'static {
    let text = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    move |socket| socket.end_with(text.clone())
}

#[rt::test]
async fn each_answer_is_a_launch_a_refusal_or_unavailable() {
    let refused = LaunchProfileAnswer::Refused { code: "GONE".into(), message: "m".into() };
    let fallback = Some(HostThreadProfileFallback { previous_profile_id: "p".into(), notice: "n".into() });
    let launch = LaunchProfileAnswer::Launch { launch: ThreadLaunchProfileResponse { fallback, ..Default::default() } };
    for (status, body, expected) in [
        (404, r#"{"code":"GONE","message":"m"}"#, refused),
        (404, r#"{"message":"Route not found"}"#, unavailable("the daemon answered 404")),
        (401, r#"{"code":"A","message":"m"}"#, unavailable("the daemon answered 401")),
        (500, r#"{"code":"A","message":"m"}"#, unavailable("the daemon answered 500")),
        (200, r#"{"profile":null,"fallback":{"previousProfileId":"p","notice":"n"},"homePath":""}"#, launch),
        (200, "{}", unavailable("the daemon's answer did not read")),
        (200, "nope", unavailable("the daemon's answer did not read")),
    ] {
        let dir = temp_dir("launch-profile-");
        let (server, seen) = daemon(&dir, reply(status, body)).await;
        assert_eq!(asked(&dir, None).await, expected, "{status} {body}");
        let _closed = server.close();
        let seen = seen.borrow();
        assert!(seen.starts_with("POST /api/agent-host/threads/launch-profile HTTP/1.1\r\n"), "{seen}");
        assert!(seen.contains("\r\nauthorization: Bearer tok\r\n"), "{seen}");
        assert!(seen.ends_with("\r\n\r\n{\"threadId\":\"t1\",\"profileId\":\"p1\",\"accountId\":\"a\"}"), "{seen}");
    }
}

#[rt::test]
async fn a_daemon_that_does_not_answer_whole_is_unavailable_with_why() {
    let dir = temp_dir("launch-profile-");
    let missing = format!("connect ENOENT {}", dir.join("daemon.sock"));
    assert_eq!(asked(&dir, None).await, unavailable(missing));

    let cut: fn(&Socket) = |socket| {
        let closing = socket.clone();
        socket.write_cb("HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{", move |_| closing.destroy());
    };
    let large: fn(&Socket) = |socket| {
        socket.write(format!("HTTP/1.1 200 OK\r\nContent-Length: 9000000\r\n\r\n{}", "x".repeat(5_000_000)));
    };
    for (answer, timeout_ms, reason) in [
        ((|_| ()) as fn(&Socket), Some(150), "the daemon did not answer in time"),
        (|socket| socket.destroy(), None, "socket hang up"),
        (cut, None, "the daemon's answer was cut off"),
        (large, None, "the daemon's answer was too large"),
    ] {
        let dir = temp_dir("launch-profile-");
        let (server, _) = daemon(&dir, answer).await;
        assert_eq!(asked(&dir, timeout_ms).await, unavailable(reason));
        let _closed = server.close();
    }
}
