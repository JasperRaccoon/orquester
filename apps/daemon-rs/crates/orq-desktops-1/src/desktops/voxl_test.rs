//! Port of apps/daemon/src/desktops/voxl.test.ts
use super::*;
use rt::fs::{MkdirOptions, WriteFileOptions};
use rt::process::{SpawnSyncOptions, exec_file_sync};
use rt::testing::temp_dir;

fn password() -> String {
    "c0ffee".repeat(8)
}

/// "voxl's argv pins loopback, no file transfer, no audio; the password is in its env file"
#[test]
fn voxls_argv_pins_loopback_the_password_is_in_its_env_file() {
    let password = password();
    let args = voxl_args(43_210);
    for flag in ["--addr=127.0.0.1", "--port=43210", "--file-transfers=none", "--audio-enabled=false", "--enable-resize=true", "--enable-clipboard=true"] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    let env = voxl_env_file_content(&VoxlEnvOptions {
        display: 7,
        xauthority: "/d/it's/Xauthority".into(),
        run_dir: "/d/run".into(),
        password: password.clone(),
        port: 43_210,
    });
    let lines: Vec<&str> = env.split('\n').collect();
    for line in ["DISPLAY=':7'", r"XAUTHORITY='/d/it'\''s/Xauthority'", &format!("VOXL_PASSWORD='{password}'")] {
        assert!(lines.contains(&line), "{line}");
    }
    // What a restarted daemon reads back to reach a voxl that is still running.
    assert_eq!(parse_voxl_env_file(Some(&env)), Some(VoxlEnvFile { port: 43_210, password }));
    assert_eq!(parse_voxl_env_file(Some("DISPLAY=':7'\n")), None);
    assert_eq!(parse_voxl_env_file(None), None);
}

/// "voxl's log: the listen line for this port, a taken port, and the line that says why it stopped"
#[test]
fn voxls_log_the_listen_line_a_taken_port_and_why_it_stopped() {
    let log = "[2026-11-10T06:42:01Z WARN  voxl::capture] Xvfb framebuffer not found for :7; falling back to GetImage\n\
               [2026-11-10T06:42:01Z INFO  voxl] listening on http://127.0.0.1:43210\n";
    assert!(voxl_listening(log, 43_210));
    assert!(!voxl_listening(log, 4321));
    let panic = "thread 'main' panicked at src/lib.rs:410:10:\nbind: Os { code: 98, kind: AddrInUse, message: \"Address already in use\" }\n";
    assert!(voxl_bind_failed(panic));
    assert!(!voxl_bind_failed(log));
    let refused = "[x ERROR voxl] video init failed: X connect: refused";
    assert_eq!(voxl_failure_line(&format!("{log}{refused}\n")), refused);
    let fallback = "[x WARN voxl::capture] Xvfb framebuffer not found; falling back to GetImage\n";
    assert_eq!(voxl_failure_line(fallback), "", "the GetImage fallback is no reason");
}

/// "a viewer's sz is clamped to the desktop size limits or dropped; other commands pass unchanged"
#[test]
fn a_viewers_sz_is_clamped_or_dropped_other_commands_pass() {
    for (text, passed) in [
        ("sz,1920,1080", Some("sz,1920,1080")),
        ("sz,32768,32768", Some("sz,7680,4320")),
        ("sz,10,10", Some("sz,320,240")),
        ("sz,-1,5", None),
        ("sz,1e9,5", None),
        ("sz", None),
        ("m,10,20", Some("m,10,20")),
        ("size,1,1", Some("size,1,1")),
    ] {
        assert_eq!(filter_voxl_client_text(text).as_deref(), passed, "{text}");
    }
}

/// An executable `sh` script at `path`. Another process writes it: a child forked by a parallel test would briefly hold our own write descriptor
/// (ETXTBSY).
fn script(path: &str, body: &str) {
    let options = SpawnSyncOptions { input: Some(format!("#!/bin/sh\n{body}\n").into_bytes()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", path], options).unwrap();
}

/// "host status: voxl from ORQUESTER_VOXL_BIN, else <appdir>/bin, else PATH; a binary that does not run is unavailable"
#[rt::test]
async fn host_status_finds_voxl_and_a_binary_that_does_not_run_is_unavailable() {
    let root = temp_dir("orq-voxl-probe-");
    let (appdir, path_dir) = (root.join("appdir"), root.join("path"));
    sync::mkdir(&path::join(&[&appdir, "bin"]), MkdirOptions::RECURSIVE).unwrap();
    sync::mkdir(&path_dir, MkdirOptions::new()).unwrap();
    let probe = async |bin: Option<&str>| {
        let env: Env = bin.map(|bin| ("ORQUESTER_VOXL_BIN".to_owned(), bin.to_owned())).into_iter().collect();
        let path_dir = path_dir.clone();
        let options = VoxlProbeOptions {
            base_dir: appdir.clone(),
            env: Some(Rc::new(move || env.clone())),
            path: Some(Rc::new(move || path_dir.clone())),
        };
        VoxlProbe::new(options).status().await
    };

    // (A host with deploy's /usr/local/bin/voxl finds that one last.)
    if !sync::exists("/usr/local/bin/voxl") {
        let none = probe(None).await;
        assert!(!none.available);
        assert_eq!(none.path, None);
        assert!(none.reason.unwrap().contains("not installed"));
    }

    let found = |version: &str, path: String| DesktopVoxlStatus { available: true, version: Some(version.into()), path: Some(path), reason: None };
    let on_path = path::join(&[&path_dir, "voxl"]);
    script(&on_path, "echo 'voxl 0.3.3'");
    assert_eq!(probe(None).await, found("0.3.3", on_path));

    let in_appdir = path::join(&[&appdir, "bin", "voxl"]);
    script(&in_appdir, "echo 'voxl 0.3.4'");
    assert_eq!(probe(None).await, found("0.3.4", in_appdir));

    let broken = root.join("broken-voxl");
    script(&broken, "echo 'error while loading shared libraries: libx264.so.164' >&2; exit 127");
    let failed = probe(Some(&broken)).await;
    assert!(!failed.available);
    assert_eq!(failed.path, Some(broken));
    assert!(failed.reason.unwrap().contains("libx264.so.164"));

    let missing = probe(Some(&root.join("nope"))).await;
    assert!(!missing.available, "an explicit binary that is not there is not replaced by another");
}

/// "a voxl that did not run is tried again at the next look, though its binary is unchanged"
#[rt::test]
async fn a_voxl_that_did_not_run_is_tried_again_at_the_next_look() {
    let root = temp_dir("orq-voxl-probe-");
    let (bin, library) = (root.join("voxl"), root.join("libx264.so.164"));
    script(&bin, &format!("[ -e '{library}' ] || {{ echo 'libx264.so.164: cannot open shared object file' >&2; exit 127; }}\necho 'voxl 0.3.4'"));
    let env = Env::from([("ORQUESTER_VOXL_BIN".to_owned(), bin.clone())]);
    let probe = VoxlProbe::new(VoxlProbeOptions { base_dir: root.path().to_owned(), env: Some(Rc::new(move || env.clone())), path: None });
    assert!(probe.status().await.reason.unwrap().contains("libx264.so.164"));
    sync::write_file_with(&library, "", WriteFileOptions::new()).unwrap();
    assert_eq!(probe.status().await, DesktopVoxlStatus { available: true, version: Some("0.3.4".into()), path: Some(bin), reason: None });
}
