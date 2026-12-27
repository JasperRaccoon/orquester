//! Port of apps/daemon/src/desktops/voxl-streams.integration.test.ts
//!
//! A real desktop (Xvnc, Openbox) with `video: voxl` and a real voxl, in a temp appdir on a throwaway `tmux -S` server — never the daemon's: a
//! viewer through the relay starts voxl, gets its `hello` and a key frame; switching to RFB stops voxl; stopping the desktop leaves nothing
//! behind.
//! voxl: ORQUESTER_VOXL_BIN, else the spike's build at /tmp/voxl-spike/voxl, else the host's.
use super::super::audio::{DesktopAudioSink, DesktopAudioSpawn, DesktopAudioSubscribe};
use super::super::host_env::desktop_session_name;
use super::super::host_status::{DesktopHostProbe, resolve_tool};
use super::super::manager::{CreateDesktopInput, DesktopManager, DesktopManagerOptions, RequestedDesktopSize};
use super::super::voxl::{VoxlProbe, VoxlProbeOptions};
use super::super::ws_routes::{DesktopWsDeps, register_desktop_ws_routes};
use super::*;
use fastify::Fastify;
use orq_api_5::api_pkg::{DesktopStatus, DesktopSummary, DesktopVideoBackend, DesktopVoxlStreamState, UpdateDesktopRequest, desktop_routes};
use orq_config_3::config_pkg::{desktop_runtime_dir, desktops_index_path, desktops_runtime_dir};
use orq_root_5::tmux::{Tmux, tmux_available, tmux_version_ok};
use rt::console::Logger;
use rt::events::Subscription;
use rt::fs::{MkdirOptions, sync};
use rt::process::{ExecFileOptions, exec_file, kill};
use rt::testing::temp_dir;
use rt::{Deferred, path};
use serde_json::Value;
use std::collections::BTreeSet;
use ws::{ClientOptions, WebSocket};

const SPIKE_VOXL: &str = "/tmp/voxl-spike/voxl";
const TOKEN: &str = "it-token";

/// Only what goes wrong is said.
struct Errors;
impl Logger for Errors {
    fn error(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// Not used by this test.
struct NoAudio;
impl DesktopAudioSubscribe for NoAudio {
    fn subscribe(&self, _: &str, _: &str, _: Rc<dyn DesktopAudioSink>, _: Option<DesktopAudioSpawn>) -> Subscription {
        unreachable!("no audio socket here")
    }
}

fn voxl_probe(base_dir: &str) -> Rc<VoxlProbe> {
    let bin = rt::env::get("ORQUESTER_VOXL_BIN").or_else(|| sync::exists(SPIKE_VOXL).then(|| SPIKE_VOXL.to_owned()));
    let env: Env = bin.map(|bin| ("ORQUESTER_VOXL_BIN".to_owned(), bin)).into_iter().collect();
    VoxlProbe::new(VoxlProbeOptions { base_dir: base_dir.to_owned(), env: Some(Rc::new(move || env.clone())), path: None, version: None })
}

async fn until(manager: &Rc<DesktopManager>, id: &str, matches: impl Fn(&DesktopSummary) -> bool + 'static) {
    if manager.get(id).is_some_and(|summary| matches(&summary)) {
        return;
    }
    let (done, wanted) = (Deferred::new(), id.to_owned());
    let settle = done.clone();
    let listener = manager.events.updated.on(move |summary| {
        if summary.id == wanted && matches(summary) {
            settle.resolve(());
        }
    });
    let reached = rt::time::timeout(20_000, done.promise()).await;
    listener.off();
    reached.expect("timed out waiting for the desktop");
}

/// Live (non-zombie) processes of the process groups in `pgids`.
fn live_members(pgids: &BTreeSet<i64>) -> Vec<String> {
    let mut found = Vec::new();
    for entry in sync::readdir("/proc").unwrap().into_iter().filter(|entry| entry.bytes().all(|byte| byte.is_ascii_digit())) {
        let Ok(stat) = sync::read_file_to_string(&format!("/proc/{entry}/stat")) else { continue };
        let Some(close) = stat.rfind(')') else { continue };
        let fields: Vec<&str> = stat[close + 2..].split(' ').collect();
        if pgids.contains(&fields[2].parse().unwrap()) && fields[0] != "Z" {
            found.push(format!("{entry} {}", &stat[..=close]));
        }
    }
    found
}

/// Kills what is left of the desktop's process groups when the test ends, also when it fails.
struct Groups {
    pgids: BTreeSet<i64>,
    tmux_socket: String,
}
impl Drop for Groups {
    fn drop(&mut self) {
        _ = rt::process::spawn_sync("tmux", &["-S", &self.tmux_socket, "kill-server"], Default::default());
        for pgid in self.pgids.iter().filter(|pgid| **pgid > 1) {
            _ = kill(-pgid, SIGKILL);
        }
    }
}

/// `hello` and the first key frame voxl sends `client`, which answers its pings and acknowledges its frames.
async fn hello_and_keyframe(client: &WebSocket) -> (Value, usize) {
    let (done, hello) = (Deferred::<std::result::Result<(Value, usize), String>>::new(), Rc::<RefCell<Option<Value>>>::default());
    let viewer = client.clone();
    client.on_open(move || viewer.send("v,1").unwrap());
    let (viewer, got) = (client.clone(), done.clone());
    client.on_message(move |data, binary| {
        if !binary {
            let message = rt::json::parse_bytes(data).unwrap();
            if message["t"] == "ping" {
                _ = viewer.send(format!("po,{}", rt::json::string(&message["s"])));
            }
            if message["t"] == "hello" {
                *hello.borrow_mut() = Some(message);
            }
            return;
        }
        // A video frame: type 0x01, flags (bit 0: key frame), frame number at 2..6.
        if data[0] != 0x01 {
            return;
        }
        _ = viewer.send(format!("a,{}", u32::from_be_bytes(data[2..6].try_into().unwrap())));
        if let Some(hello) = &*hello.borrow()
            && data[1] & 1 == 1
        {
            got.resolve(Ok((hello.clone(), data.len())));
        }
    });
    let closed = done.clone();
    client.once_close(move |code, reason| _ = closed.resolve(Err(format!("relay closed {code} {}", String::from_utf8_lossy(reason)))));
    rt::time::timeout(20_000, done.promise()).await.expect("no hello and key frame from voxl").unwrap()
}

/// "a voxl desktop: a viewer through the relay gets hello and a key frame; RFB stops voxl; stop leaves nothing"
#[rt::test]
async fn a_voxl_desktop_a_viewer_gets_hello_and_a_key_frame() {
    let missing: Vec<_> = ["Xvnc", "openbox", "dbus-daemon", "tmux"].into_iter().filter(|tool| resolve_tool(tool, None).is_none()).collect();
    if !missing.is_empty() {
        return eprintln!("skipped: missing {}", missing.join(", "));
    }
    if !tmux_available() || !tmux_version_ok() {
        return eprintln!("skipped: tmux ≥ 3.2 unavailable");
    }
    let voxl = voxl_probe("/nonexistent").status().await.unwrap();
    if !voxl.available {
        return eprintln!("skipped: voxl unavailable: {}", voxl.reason.as_deref().unwrap_or("not found"));
    }

    let dir = temp_dir("orq-voxl-it-");
    let appdir = sync::realpath(&dir).unwrap();
    let tmux_socket = path::join(&[&appdir, "tmux.sock"]);
    sync::mkdir(&desktops_runtime_dir(&appdir), MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
    let project = path::join(&[&appdir, "proj"]);
    sync::mkdir(&project, MkdirOptions::RECURSIVE).unwrap();
    let mut groups = Groups { pgids: BTreeSet::new(), tmux_socket: tmux_socket.clone() };
    let probe = DesktopHostProbe::new(Default::default());
    let voxl = voxl_probe(&appdir);
    let host_status = Rc::new(move || -> LocalBoxFuture<'static, _> {
        let probe = probe.clone();
        Box::pin(async move { probe.status().await })
    });
    let manager = DesktopManager::new(DesktopManagerOptions {
        voxl_status: Some(Rc::new(move || {
            let voxl = voxl.clone();
            Box::pin(async move { voxl.status().await })
        })),
        logger: Some(Rc::new(Errors)),
        ..DesktopManagerOptions::new(&*appdir, desktops_index_path(&appdir), Rc::new(Tmux::new(&*tmux_socket)), host_status)
    });
    manager.load().await;
    manager.reattach().await.unwrap();
    let app = Fastify::default();
    app.register_websocket().await.unwrap();
    let desktops = manager.clone();
    let deps = DesktopWsDeps {
        authorize: Rc::new(|token, _| token == Some(TOKEN)),
        vnc_socket_path: Rc::new(|_| None),
        vnc_stream: None,
        audio_source: Rc::new(|_| None),
        audio: Rc::new(NoAudio),
        voxl_upstream: Some(Rc::new(move |id| desktops.voxl_upstream(id))),
    };
    register_desktop_ws_routes(&app, deps).await.unwrap();
    app.listen((0, "127.0.0.1")).await.unwrap();

    let created = manager
        .create(CreateDesktopInput {
            project_path: project.clone(),
            project_real_path: project,
            size: Some(RequestedDesktopSize { width: 1024.0, height: 768.0 }),
            ..Default::default()
        })
        .await
        .unwrap();
    let id = created.id.clone();
    assert_eq!(created.status, DesktopStatus::Running, "{:?}", created.error);
    assert_eq!(created.video, Some(DesktopVideoBackend::Voxl), "the host's voxl makes voxl the default");
    until(&manager, &id, |summary| summary.voxl.as_ref().is_some_and(|voxl| voxl.state == DesktopVoxlStreamState::Ready)).await;
    let tmux = Tmux::new(&*tmux_socket);
    let session = desktop_session_name(&id);
    let windows = tmux.list_service_windows(&session).await.unwrap();
    groups.pgids.extend(windows.iter().map(|window| window.pane_pid));
    assert!(!windows.iter().any(|window| window.name == "voxl"), "no voxl before a viewer");

    let url = format!("ws://127.0.0.1:{}{}?token={TOKEN}", app.server().port(), desktop_routes::voxl_socket(&id));
    let client = WebSocket::new(&url, ClientOptions::default()).unwrap();
    let (hello, keyframe) = hello_and_keyframe(&client).await;
    assert_eq!((&hello["w"], &hello["h"]), (&Value::from(1024), &Value::from(768)));
    assert!(keyframe > 16);
    let windows = tmux.list_service_windows(&session).await.unwrap();
    let voxl_pid = windows.iter().find(|window| window.name == "voxl").expect("voxl runs as the session's voxl window").pane_pid;
    groups.pgids.insert(voxl_pid);
    let runtime = desktop_runtime_dir(&appdir, &id);
    let read = |name: &str| sync::read_file_to_string(&path::join(&[&runtime, name])).unwrap();
    let env = read("voxl.env");
    let password = env.lines().find_map(|line| line.strip_prefix("VOXL_PASSWORD='")?.strip_suffix('\'')).unwrap();
    assert!(!password.is_empty() && password.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    assert!(!read("voxl.log").contains(password), "voxl never logs its password");
    let cmdline = sync::read_file_to_string(&format!("/proc/{voxl_pid}/cmdline")).unwrap_or_default();
    assert!(!cmdline.contains(password), "nor is it in an argv");

    // Switching to RFB stops voxl (the viewer's relay closes); the desktop runs on.
    let closed = client.closed();
    let switched = manager.update(&id, UpdateDesktopRequest { video: Some(DesktopVideoBackend::Rfb) }).await.unwrap();
    closed.await;
    assert_eq!(switched.status, DesktopStatus::Running);
    assert_eq!(switched.video, Some(DesktopVideoBackend::Rfb));
    assert!(!tmux.list_service_windows(&session).await.unwrap().iter().any(|window| window.name == "voxl"));
    assert_eq!(live_members(&[voxl_pid].into()), [""; 0], "voxl is gone");

    let stopped = manager.stop(&id).await.unwrap();
    assert_eq!(stopped.status, DesktopStatus::Stopped);
    assert_eq!(live_members(&groups.pgids), [""; 0]);

    for client in app.websocket_server().unwrap().clients() {
        client.terminate();
    }
    app.close().await.unwrap();
    manager.shutdown().await;
    _ = exec_file("tmux", &["-S", &tmux_socket, "kill-server"], ExecFileOptions::default()).await;
}
