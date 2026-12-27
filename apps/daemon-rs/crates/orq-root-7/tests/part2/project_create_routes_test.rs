//! Port of apps/daemon/src/project-create-routes.test.ts
//!
//! The two guards that keep a scaffold flow from landing on top of someone's work: the non-empty-dir 409 on project create, and the bounds on
//! the typed `initialCommand`. Inject only: nothing listens.
use crate::assert_matches_re;
use crate::support::{InertSessions, LOCAL, body, config, resolved_split, send, server_with, session};
use fastify::{Fastify, InjectResponse};
use orq_root_7::daemon_index::Services;
use rt::fs::{MkdirOptions, sync};
use rt::json::Value;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const PROJECTS: &str = "/api/workspaces/acme/projects";

/// The app over an inert session factory: valid input passes the HTTP validation seam.
struct Harness {
    root: TempDir,
    app: Fastify,
}
impl Harness {
    fn new() -> Self {
        let root = temp_dir("orquester-project-create-");
        sync::mkdir(&root.join("workspaces"), MkdirOptions::RECURSIVE).unwrap();
        let sessions = InertSessions::creating(session(json!({ "id": "created" })));
        let app = server_with(config(), resolved_split(&root), Services { sessions: Some(sessions), ..Default::default() }, LOCAL);
        Self { root, app }
    }
    async fn post(&self, url: &str, payload: Value) -> InjectResponse {
        send(&self.app, "POST", url, payload).await
    }
}

/// creating a project refuses an existing NON-EMPTY directory
#[rt::test]
async fn creating_a_project_refuses_an_existing_non_empty_directory() {
    let h = Harness::new();
    h.root.write("workspaces/acme/taken/README.md", "someone's work\n");
    let res = h.post(PROJECTS, json!({ "source": "empty", "name": "taken" })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(body(&res)["code"], "DIRECTORY_NOT_EMPTY");
    // The guard must not have touched the directory it refused.
    assert_eq!(sync::readdir(&h.root.join("workspaces/acme/taken")).unwrap(), ["README.md"]);
    h.app.close().await.unwrap();
}

/// creating a project still succeeds on a fresh or existing EMPTY directory
#[rt::test]
async fn creating_a_project_still_succeeds_on_a_fresh_or_existing_empty_directory() {
    let h = Harness::new();
    let fresh = h.post(PROJECTS, json!({ "name": "fresh" })).await;
    assert_eq!(fresh.status_code, 200);
    assert_eq!(body(&fresh)["path"], h.root.join("workspaces/acme/fresh"));
    // Re-creating over the empty shell it just made is the legit case (an abandoned project dir), and must not regress into a 409.
    let again = h.post(PROJECTS, json!({ "source": "empty", "name": "fresh" })).await;
    assert_eq!(again.status_code, 200);
    h.app.close().await.unwrap();
}

/// a project name that is an existing FILE is refused, not a 500
#[rt::test]
async fn a_project_name_that_is_an_existing_file_is_refused() {
    let h = Harness::new();
    h.root.write("workspaces/acme/notes", "x");
    let res = h.post(PROJECTS, json!({ "source": "empty", "name": "notes" })).await;
    assert_eq!(res.status_code, 409);
    assert_eq!(body(&res)["code"], "DIRECTORY_NOT_EMPTY");
    h.app.close().await.unwrap();
}

/// initialCommand is rejected when it is over-long or carries control bytes
#[rt::test]
async fn initial_command_is_rejected_when_it_is_over_long_or_carries_control_bytes() {
    let h = Harness::new();
    let create = |command: &str| h.post("/api/sessions", json!({ "kind": "shell", "refId": "sh", "initialCommand": command }));
    let bad = [
        &"a".repeat(4097),
        "echo hi\nrm -rf /",
        // An OSC title sequence: legitimate in a raw keystroke stream, never in a launch command a client asks the daemon to type on its
        // behalf.
        "echo \u{1b}]0;pwned\u{7}",
        "echo hi\r",
    ];
    for command in bad {
        let res = create(command).await;
        assert_eq!(res.status_code, 400, "{:?}", &command[..command.len().min(20)]);
        assert_eq!(body(&res)["code"], "INVALID_INITIAL_COMMAND");
    }
    // A valid request succeeds, so a blanket refusal cannot satisfy this test.
    let ok = create("npm create vite@latest . -- --template react-ts").await;
    assert_eq!(ok.status_code, 200, "{}", ok.body());
    h.app.close().await.unwrap();
}

/// a terminal launch naming an Agent Profile is refused, never silently Global
#[rt::test]
async fn a_terminal_launch_naming_an_agent_profile_is_refused() {
    let h = Harness::new();
    for kind in ["shell", "agent"] {
        let res = h.post("/api/sessions", json!({ "kind": kind, "refId": "sh", "profileId": "prof-1" })).await;
        assert_eq!(res.status_code, 400, "{kind}");
        let body = body(&res);
        assert_eq!(body["code"], "INVALID_PROFILE");
        assert_matches_re!(body["message"].as_str().unwrap(), "agent-chat");
    }
    // Absent or null: a plain terminal launch.
    for payload in [json!({ "kind": "shell", "refId": "sh" }), json!({ "kind": "shell", "refId": "sh", "profileId": null })] {
        let res = h.post("/api/sessions", payload.clone()).await;
        assert_eq!(res.status_code, 200, "{payload}");
    }
    h.app.close().await.unwrap();
}
