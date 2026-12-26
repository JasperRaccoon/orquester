//! Port of packages/config/src/desktops-config.test.ts
use super::test_support::{plain, same, with};
use super::*;
use rt::json::Value;
use serde_json::json;

fn desktop(overrides: Value) -> Value {
    with(json!({ "id": "d-1", "projectPath": "/ws/acme/game", "createdAt": "2026-09-30T10:00:00.000Z" }), overrides)
}
fn app(overrides: Value) -> Value {
    let app = json!({ "id": "a-1", "desktopId": "d-1", "command": "xterm", "cwd": "/ws/acme/game", "startedAt": "2026-09-30T10:01:00.000Z" });
    with(app, overrides)
}
/// The file read from `desktops`.
#[track_caller]
fn read(desktops: Value) -> DesktopsFile {
    parse_desktops_file(&json!({ "version": 1, "desktops": desktops })).unwrap()
}
fn written(file: &DesktopsFile) -> Value {
    serialize_desktops_file(file).into()
}

/// desktop paths live under the daemon dir
#[test]
fn desktop_paths_live_under_the_daemon_dir() {
    assert_eq!(desktops_index_path("/appdir"), "/appdir/daemon/desktops.json");
    assert_eq!(desktops_runtime_dir("/appdir"), "/appdir/daemon/desktops");
    assert_eq!(desktop_runtime_dir("/appdir", "abc"), "/appdir/daemon/desktops/abc");
    assert_eq!(desktop_screenshots_dir("/appdir", "abc"), "/appdir/daemon/desktop-screenshots/abc");
    assert_eq!(app_bin_dir("/appdir"), "/appdir/bin");
    assert_eq!(voxl_binary_path("/appdir"), "/appdir/bin/voxl");
}

/// a record's video backend is voxl only when it says so; anything else reads as rfb and is kept
#[test]
fn a_records_video_backend_is_voxl_only_when_it_says_so() {
    let file = read(json!([
        desktop(json!({ "id": "a", "video": "voxl" })),
        desktop(json!({ "id": "b" })),
        desktop(json!({ "id": "c", "video": "h264" })),
        desktop(json!({ "id": "d", "video": 7 }))
    ]));
    let video: Vec<_> = file.desktops.iter().map(|record| desktop_record_video(record).as_str()).collect();
    assert_eq!(video, ["voxl", "rfb", "rfb", "rfb"]);
    assert_eq!(file.rejected.len(), 0, "a malformed video never rejects the record");
    let out = written(&file);
    let video: Vec<_> = out["desktops"].as_array().unwrap().iter().map(|record| record.get("video").cloned()).collect();
    assert_eq!(video, [Some(json!("voxl")), None, Some(json!("h264")), Some(json!(7))]);
}

/// defaults are applied to desktop and app records
#[test]
fn defaults_are_applied_to_desktop_and_app_records() {
    let file = read(json!([desktop(json!({ "apps": [app(json!({}))] }))]));
    assert_eq!(file.desktops.len(), 1);
    let record = &file.desktops[0];
    assert_eq!(record.title, "Desktop");
    assert_eq!(record.order, 0.0);
    assert_eq!(record.display, None);
    assert_eq!(record.size, DesktopSize { width: 1280, height: 800 });
    assert_eq!(record.render_threads, 4);
    assert_eq!(record.socket_dir, None);
    let launched = &record.apps[0];
    assert!(launched.env.is_empty());
    assert_eq!(launched.exit_code, None);
    assert_eq!(launched.pgid, None);
    assert_eq!(launched.exited_at, None);
    // A missing status is not trusted as running.
    assert_eq!(launched.status, DesktopAppStatus::Exited);
    assert_eq!(parse_desktops_file(&json!({})).unwrap(), create_default_desktops_file());
}

/// unknown record fields and top-level keys survive a parse/serialise round trip
#[test]
fn unknown_fields_survive_a_round_trip() {
    let launched = app(json!({ "status": "running", "pgid": 42, "gpu": "none" }));
    let raw = json!({
        "version": 1,
        "futureKey": { "nested": [1, 2] },
        "desktops": [desktop(json!({ "audio": true, "video": "h264", "apps": [launched] }))],
        "recent": {}
    });
    let out = written(&parse_desktops_file(&raw).unwrap());
    assert_eq!(out["futureKey"], json!({ "nested": [1, 2] }));
    let record = &out["desktops"][0];
    assert_eq!(record["audio"], true);
    assert_eq!(record["video"], "h264");
    assert_eq!(record["apps"][0]["gpu"], "none");
    assert_eq!(record["apps"][0]["pgid"], 42);
}

/// a VM desktop names its box and its directory there; older records run on this machine
#[test]
fn a_vm_desktop_names_its_box_and_its_directory_there() {
    let r#box = json!({ "id": "box-1", "dir": "/home/ubuntu/.orquester/desktops/d-2" });
    let file = read(json!([desktop(json!({})), desktop(json!({ "id": "d-2", "box": r#box }))]));
    assert_eq!(file.desktops[0].r#box, None);
    same(&file.desktops[1].r#box, r#box.clone());
    same(&parse_desktops_file(&plain(&written(&file))).unwrap().desktops[1].r#box, r#box);
    // A box field this build cannot read is never taken for "this machine": the record is kept aside.
    let odd = desktop(json!({ "id": "d-3", "box": { "id": "" } }));
    assert_eq!(read(json!([odd])).rejected, [odd]);
}

/// a bad record is kept verbatim in rejected while the good ones load
#[test]
fn a_bad_record_is_kept_verbatim_in_rejected() {
    let bad = json!({ "id": 7, "projectPath": ["nope"] });
    let duplicate = desktop(json!({ "title": "Second d-1" }));
    let file = read(json!([desktop(json!({})), bad, duplicate, desktop(json!({ "id": "d-2" }))]));
    let ids: Vec<_> = file.desktops.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["d-1", "d-2"]);
    assert_eq!(file.rejected, [bad.clone(), duplicate.clone()]);
    assert_eq!(written(&file)["desktops"].as_array().unwrap()[2..], [bad, duplicate]);
}

/// the outer shape still throws (quarantine, never overwrite)
#[test]
fn the_outer_shape_still_throws() {
    assert!(parse_desktops_file(&json!({ "version": 2, "desktops": [] })).is_err());
    let error = parse_desktops_file(&json!({ "version": 1, "desktops": "nope" })).unwrap_err();
    assert_eq!(error.message(), "Not a version-1 desktops file (desktops: Expected array, received string)");
}

/// size is clamped to the display bounds
#[test]
fn size_is_clamped_to_the_display_bounds() {
    let file = read(json!([
        desktop(json!({ "id": "s", "size": { "width": 10, "height": 10 } })),
        desktop(json!({ "id": "l", "size": { "width": 100000, "height": 100000 } })),
        desktop(json!({ "id": "o", "size": { "width": 1279.6, "height": 800.4 } }))
    ]));
    let sizes: Vec<_> = file.desktops.iter().map(|d| (d.size.width, d.size.height)).collect();
    assert_eq!(sizes, [(320, 240), (7680, 4320), (1280, 800)]);
}

/// recent launches are capped per project; unreadable entries are set aside, not used
#[test]
fn recent_launches_are_capped_per_project() {
    let mut launches = vec![json!({ "command": 5 })];
    launches.extend((0..25).map(|i| json!({ "command": format!("app-{i}"), "cwd": "/ws/acme/game", "lastUsedAt": "2026-09-30T10:00:00.000Z" })));
    let raw = json!({ "version": 1, "desktops": [], "recent": { "/ws/acme/game": launches, "/ws/acme/other": "nope" } });
    let file = parse_desktops_file(&raw).unwrap();
    let recent = &file.recent["/ws/acme/game"];
    assert_eq!(recent.len(), 20);
    assert_eq!(recent[0].command, "app-0");
    assert!(recent[0].env.is_empty());
    assert!(!file.recent.contains_key("/ws/acme/other"));
}

/// unreadable recent entries are written back verbatim
#[test]
fn unreadable_recent_entries_are_written_back_verbatim() {
    let raw = json!({
        "version": 1,
        "desktops": [],
        "recent": {
            "/ws/acme/game": [{ "command": 5 }, { "command": "xterm", "cwd": "/ws/acme/game", "lastUsedAt": "2026-09-30T10:00:00.000Z" }],
            "/ws/acme/other": "nope"
        }
    });
    let recent = &written(&parse_desktops_file(&raw).unwrap())["recent"];
    assert_eq!(recent["/ws/acme/game"].as_array().unwrap()[1..], [json!({ "command": 5 })]);
    assert_eq!(recent["/ws/acme/other"], json!(["nope"]));
}

/// one unreadable app entry is kept verbatim and does not wipe the others
#[test]
fn one_unreadable_app_entry_is_kept_verbatim() {
    let bad = json!({ "id": "a-2", "desktopId": "d-1", "pgid": "not-a-number", "future": true });
    let file = read(json!([desktop(json!({ "apps": [app(json!({})), bad] }))]));
    let ids: Vec<_> = file.desktops[0].apps.iter().map(|app| app.id.as_str()).collect();
    assert_eq!(ids, ["a-1"]);
    let record = &written(&file)["desktops"][0];
    assert_eq!(record["apps"].as_array().unwrap().len(), 2);
    assert_eq!(record["apps"][1], bad);
    assert!(record.get("rejectedApps").is_none());
}

/// records keep the client's projectPath spelling beside the realpath
#[test]
fn records_keep_the_clients_project_path_spelling() {
    let file = read(json!([desktop(json!({ "projectRealPath": "/real/acme/game" }))]));
    assert_eq!(file.desktops[0].project_path, "/ws/acme/game");
    assert_eq!(file.desktops[0].project_real_path.as_deref(), Some("/real/acme/game"));
    assert_eq!(read(json!([desktop(json!({}))])).desktops[0].project_real_path, None);
}
