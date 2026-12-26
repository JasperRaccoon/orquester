//! Port of apps/daemon/src/desktops/host-env.test.ts
use super::*;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::temp_dir;
use std::collections::HashMap;

fn layout() -> DesktopLayout {
    desktop_layout("/srv/app/daemon/desktops/abc123", None)
}
fn vars(entries: &[(&str, &str)]) -> Env {
    entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}
fn options() -> AppEnvOptions {
    AppEnvOptions {
        base: vars(&[("PATH", "/usr/bin"), ("HOME", "/home/u")]),
        layout: layout(),
        display: 7,
        render_node: false,
        render_threads: 4,
        user: Env::default(),
    }
}
fn var<'a>(env: &'a Env, key: &str) -> Option<&'a str> {
    env.get(key).map(String::as_str)
}

/// "app env: scrubs tmux, ORQUESTER_* and Wayland from the base, adds the desktop wiring"
#[test]
fn app_env_scrubs_the_base_and_adds_the_desktop_wiring() {
    let result = build_app_env(&AppEnvOptions {
        base: vars(&[
            ("PATH", "/usr/bin"),
            ("TMUX", "/tmp/tmux-1/default,1,0"),
            ("TMUX_PANE", "%1"),
            ("ORQUESTER_HTTP_PASSWORD", "secret"),
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":99"),
            ("KEEP", "yes"),
        ]),
        ..options()
    });
    for (key, value) in [
        ("TMUX", None),
        ("TMUX_PANE", None),
        ("ORQUESTER_HTTP_PASSWORD", None),
        ("WAYLAND_DISPLAY", None),
        ("KEEP", Some("yes")),
        ("DISPLAY", Some(":7")),
        ("XAUTHORITY", Some("/srv/app/daemon/desktops/abc123/Xauthority")),
        ("PULSE_SERVER", Some("unix:/srv/app/daemon/desktops/abc123/pulse/native")),
        ("PULSE_CLIENTCONFIG", Some("/srv/app/daemon/desktops/abc123/client.conf")),
        ("DBUS_SESSION_BUS_ADDRESS", Some("unix:path=/srv/app/daemon/desktops/abc123/bus")),
        ("XDG_RUNTIME_DIR", Some("/srv/app/daemon/desktops/abc123/run")),
    ] {
        assert_eq!(var(&result, key), value, "{key}");
    }
}

/// "app env: software GL only without a render node"
#[test]
fn app_env_software_gl_only_without_a_render_node() {
    assert_eq!(var(&build_app_env(&options()), "LIBGL_ALWAYS_SOFTWARE"), Some("1"));
    let with_node = AppEnvOptions { render_node: true, base: vars(&[("LIBGL_ALWAYS_SOFTWARE", "1")]), ..options() };
    assert_eq!(var(&build_app_env(&with_node), "LIBGL_ALWAYS_SOFTWARE"), None);
}

/// "app env: LP_NUM_THREADS from the desktop, the user's value wins"
#[test]
fn app_env_the_users_value_wins() {
    assert_eq!(var(&build_app_env(&options()), "LP_NUM_THREADS"), Some("4"));
    assert_eq!(var(&build_app_env(&AppEnvOptions { render_threads: 2, ..options() }), "LP_NUM_THREADS"), Some("2"));
    let user = vars(&[("LP_NUM_THREADS", "8"), ("DISPLAY", ":1"), ("FOO", "bar")]);
    let overridden = build_app_env(&AppEnvOptions { user, ..options() });
    assert_eq!(var(&overridden, "LP_NUM_THREADS"), Some("8"));
    assert_eq!(var(&overridden, "DISPLAY"), Some(":1"));
    assert_eq!(var(&overridden, "FOO"), Some("bar"));
}

/// "socket dir fallback above 100 bytes"
#[test]
fn socket_dir_fallback_above_100_bytes() {
    let host = FallbackSocketHost { tmp_dir: "/tmp".to_owned(), uid: 1000 };
    assert_eq!(fallback_socket_dir("/var/lib/orquester/daemon/desktops/abcdef012345", "abcdef012345", &host), None);
    let long = format!("/{}/desktops/abcdef012345", "x".repeat(90));
    assert!(path::join(&[&long, "pulse", "native"]).len() > SOCKET_PATH_LIMIT);
    let fallback = fallback_socket_dir(&long, "abcdef012345", &host);
    assert_eq!(fallback.as_deref(), Some("/tmp/orqd-1000-abcdef012345"));
    let moved = desktop_layout(&long, fallback.as_deref());
    assert_eq!(moved.vnc_socket, "/tmp/orqd-1000-abcdef012345/vnc.sock");
    assert_eq!(moved.pulse_socket, "/tmp/orqd-1000-abcdef012345/pulse/native");
    assert_eq!(moved.bus, "/tmp/orqd-1000-abcdef012345/bus");
    // Everything that is not a socket stays in the desktop dir.
    assert_eq!(moved.xauthority, format!("{long}/Xauthority"));
    assert_eq!(moved.ready, format!("{long}/ready"));
}

/// "default.pa loads one native socket, the orq null sink as default"
#[test]
fn default_pa_loads_one_native_socket_and_the_orq_null_sink() {
    let text = default_pa_content(&layout());
    for part in [
        r#"module-native-protocol-unix socket="/srv/app/daemon/desktops/abc123/pulse/native" auth-anonymous=1"#,
        "module-null-sink sink_name=orq",
        "set-default-sink orq",
    ] {
        assert!(text.contains(part), "{part}");
    }
}

/// "env file round-trips nasty values through a real sh unchanged"
#[rt::test]
async fn env_file_round_trips_nasty_values_through_a_real_sh() {
    let dir = temp_dir("orq-desktop-env-");
    let values = vars(&[
        ("QUOTES", r#"a'b"c''d"#),
        ("DOLLAR", "$HOME ${PATH} $(id) `id`"),
        ("SPACES", "  lead and trail  "),
        ("UNICODE", "héllo – 日本語 🎧"),
        ("BACKSLASH", r"a\b\\c\n"),
        ("EMPTY", ""),
        ("GLOB", "* ? [a-z]"),
        ("SEMI", "x; rm -rf /tmp/nothing & echo pwned | cat"),
    ]);
    let command = r#"sh -c 'echo "$1"' _ "it's $HOME""#;
    let mut env = values.clone();
    env.insert("BAD-KEY".to_owned(), "skipped".to_owned());
    env.insert("PATH".to_owned(), rt::env::get("PATH").unwrap_or_else(|| "/usr/bin".to_owned()));
    let file = dir.write("app.env", app_env_file_content(&env, "/tmp/some dir", command));
    let options = ExecFileOptions { env: Some(Env::default()), ..Default::default() };
    let out = exec_file("/bin/sh", &["-c", r#"set -a; . "$1"; set +a; env -0"#, "sh", &file], options).await.unwrap().stdout;
    let seen: HashMap<&str, &str> = out.split('\0').filter_map(|entry| entry.split_once('=')).filter(|(key, _)| !key.is_empty()).collect();
    for (key, value) in &values {
        assert_eq!(seen.get(key.as_str()), Some(&value.as_str()), "{key}");
    }
    assert_eq!(seen.get("ORQ_APP_CWD"), Some(&"/tmp/some dir"));
    assert_eq!(seen.get("ORQ_APP_COMMAND"), Some(&command));
    assert!(!seen.contains_key("BAD-KEY"));
}

/// "env file never writes app-run.sh's own names or bash read-only variables"
#[test]
fn env_file_never_writes_reserved_names() {
    let env = vars(&[("__orq_base", "/tmp/x"), ("ORQ_APP_CWD", "/etc"), ("UID", "0"), ("KEEP", "yes")]);
    let content = app_env_file_content(&env, "/w/p", "xterm");
    assert!(!rt::re!("__orq_base|^UID=", "m").test(&content));
    assert!(rt::re!("^KEEP='yes'$", "m").test(&content));
    assert!(rt::re!(r"^ORQ_APP_CWD='\/w\/p'$", "m").test(&content));
    assert!(is_reserved_app_env_key("__orq_dir") && is_reserved_app_env_key("ORQ_APP_COMMAND") && !is_reserved_app_env_key("ORQ"));
}
