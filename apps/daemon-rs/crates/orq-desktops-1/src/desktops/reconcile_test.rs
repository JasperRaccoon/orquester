//! Port of apps/daemon/src/desktops/reconcile.test.ts
use super::*;
use ReconciledAppStatus::{Exited, Running};
use orq_config_3::config_pkg::DESKTOP_RECORD_SCHEMA;
use serde_json::{Value, json};

/// `apps`: (id, status, exit code).
fn record(id: &str, apps: &[(&str, &str, Option<i64>)]) -> DesktopRecord {
    let app = |(app_id, status, exit_code): &(&str, &str, Option<i64>)| {
        json!({
            "id": app_id,
            "desktopId": id,
            "command": "xterm",
            "cwd": "/w/p",
            "status": status,
            "exitCode": exit_code,
            "startedAt": "2026-09-30T00:00:00.000Z",
        })
    };
    let apps: Vec<Value> = apps.iter().map(app).collect();
    DESKTOP_RECORD_SCHEMA.parse_as(&json!({ "id": id, "projectPath": "/w/p", "createdAt": "2026-09-30T00:00:00.000Z", "apps": apps })).unwrap()
}
fn sessions(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}
fn windows(by_session: &[(&str, &[&str])]) -> IndexMap<String, Vec<String>> {
    by_session.iter().map(|(session, names)| ((*session).to_owned(), sessions(names))).collect()
}
fn exits(desktop: &str, app: &str, code: i64) -> IndexMap<String, AppExits> {
    [(desktop.to_owned(), [(app.to_owned(), Some(code))].into())].into()
}
fn loaded() -> ReconcileInput {
    ReconcileInput { index_loaded: true, ..Default::default() }
}
fn app(id: &str, status: ReconciledAppStatus, exit_code: Option<i64>) -> ReconciledApp {
    ReconciledApp { id: id.into(), status, exit_code }
}

/// record + live session + ready + no host.exit → running; apps by window / exit file / neither
#[test]
fn a_live_ready_host_is_running_its_apps_by_window_or_exit_file() {
    let result = reconcile(&ReconcileInput {
        records: vec![record("d1", &[("a1", "running", None), ("a2", "running", None), ("a3", "running", None), ("a4", "exited", Some(0))])],
        live_sessions: sessions(&["orqsvc-desktop-d1"]),
        windows_by_session: windows(&[("orqsvc-desktop-d1", &["host", "app-a1", "app-a2"])]),
        ready_files: [("d1".to_owned(), 3)].into(),
        app_exit_files: exits("d1", "a2", 3),
        ..loaded()
    });
    assert_eq!(result.reap, Vec::<String>::new());
    assert_eq!(
        result.desktops,
        [ReconciledDesktop {
            id: "d1".into(),
            status: ReconciledDesktopStatus::Running,
            display: Some(3),
            kill_session: false,
            apps: vec![
                app("a1", Running, None),
                // An exit file wins over a window still closing.
                app("a2", Exited, Some(3)),
                // Neither a window nor an exit file.
                app("a3", Exited, None),
                // Already exited: keeps its recorded code.
                app("a4", Exited, Some(0)),
            ],
        }]
    );
}

/// record without a live session → stopped; apps exited (exit file code or null)
#[test]
fn a_record_without_a_live_session_is_stopped() {
    let result = reconcile(&ReconcileInput {
        records: vec![record("d1", &[("a1", "running", None), ("a2", "running", None)])],
        ready_files: [("d1".to_owned(), 3)].into(),
        app_exit_files: exits("d1", "a1", 137),
        ..loaded()
    });
    assert_eq!(
        result.desktops,
        [ReconciledDesktop {
            id: "d1".into(),
            status: ReconciledDesktopStatus::Stopped,
            display: None,
            kill_session: false,
            apps: vec![app("a1", Exited, Some(137)), app("a2", Exited, None)],
        }]
    );
}

/// live session whose host exited, never became ready, or lost its host window → stopped, session killed
#[test]
fn a_live_session_without_a_working_host_is_stopped_and_killed() {
    let result = reconcile(&ReconcileInput {
        records: vec![record("d1", &[]), record("d2", &[]), record("d3", &[])],
        live_sessions: sessions(&["orqsvc-desktop-d1", "orqsvc-desktop-d2", "orqsvc-desktop-d3"]),
        windows_by_session: windows(&[("orqsvc-desktop-d1", &["host"]), ("orqsvc-desktop-d2", &["host"]), ("orqsvc-desktop-d3", &["app-x"])]),
        ready_files: [("d1".to_owned(), 1), ("d3".to_owned(), 3)].into(),
        host_exit_files: ["d1".to_owned()].into(),
        ..loaded()
    });
    assert_eq!(result.desktops.len(), 3);
    for desktop in result.desktops {
        assert_eq!(desktop.status, ReconciledDesktopStatus::Stopped, "{}", desktop.id);
        assert!(desktop.kill_session, "{}", desktop.id);
    }
}

/// live session without a record is reaped only when the index loaded
#[test]
fn an_unrecorded_session_is_reaped_only_when_the_index_loaded() {
    let base = ReconcileInput {
        records: vec![record("d1", &[])],
        live_sessions: sessions(&["orqsvc-desktop-d1", "orqsvc-desktop-orphan"]),
        windows_by_session: windows(&[("orqsvc-desktop-d1", &["host"])]),
        ready_files: [("d1".to_owned(), 0)].into(),
        ..loaded()
    };
    assert_eq!(reconcile(&base).reap, ["orqsvc-desktop-orphan"]);
    assert_eq!(reconcile(&ReconcileInput { index_loaded: false, ..base }).reap, Vec::<String>::new());
}

/// a live session whose record this build could not read is never reaped
#[test]
fn a_session_whose_record_could_not_be_read_is_never_reaped() {
    let result = reconcile(&ReconcileInput {
        live_sessions: sessions(&["orqsvc-desktop-future", "orqsvc-desktop-orphan"]),
        claimed_ids: vec!["future".into()],
        ..loaded()
    });
    assert_eq!(result.reap, ["orqsvc-desktop-orphan"]);
}
