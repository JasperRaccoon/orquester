//! Port of apps/daemon/src/mcp/gate/scope.test.ts
use super::{gate_facts, is_workflow_owned};
use crate::mcp::gate::policy::{GateWorkspaceTarget, TargetClass};
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeMode, ThreadLineage, ThreadLineageRelation};
use orq_api_workflows_2::api_pkg::workflows::types::WorkflowSessionOwner;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_2::mcp::addressing::{CanonicalProject, PathClass, canonical_project, classify_path, classify_target};
use orq_mcp_3::mcp::fixtures::chat_summary;
use orq_mcp_3::mcp::testing::FakeDaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{PendingProject, ScopeClaim, ThreadCaller};
use rt::fs::MkdirOptions;
use rt::fs::sync::{mkdir, realpath, symlink, write_file};
use rt::path::join;
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

struct Tree {
    root: String,
    ws: String,
    api: Rc<FakeDaemonApi>,
    _dir: TempDir,
}

fn tree() -> Tree {
    let dir = temp_dir("umcp-scope-");
    let root = realpath(&dir).unwrap();
    let ws = join(&[&root, "workspaces"]);
    for sub in ["acme/api/src", "acme/web", "beta/app", "outside"] {
        mkdir(&join(&[&ws, sub]), MkdirOptions::RECURSIVE).unwrap();
    }
    mkdir(&join(&[&root, "elsewhere"]), MkdirOptions::RECURSIVE).unwrap();
    // A link inside a project that points into another workspace's project, and one out of the workspaces.
    symlink(&join(&[&ws, "beta/app"]), &join(&[&ws, "acme/api/link-to-beta"])).unwrap();
    symlink(&join(&[&root, "elsewhere"]), &join(&[&ws, "acme/api/link-out"])).unwrap();
    let api = FakeDaemonApi::new();
    api.fs_root.replace(root.clone());
    api.workspaces_dir.replace(ws.clone());
    Tree { root, ws, api, _dir: dir }
}

impl Tree {
    /// `join(ws, relative)`.
    fn at(&self, relative: &str) -> String {
        join(&[&self.ws, relative])
    }
    async fn classify(&self, path: &str) -> PathClass {
        classify_path(&*self.api, path, &self.at("acme/api")).await
    }
    /// The project `path` lies in; it must lie in one.
    async fn project_at(&self, path: &str) -> CanonicalProject {
        match self.classify(path).await {
            PathClass::Project { project, .. } => project,
            outside => panic!("{path}: {outside:?}"),
        }
    }
    async fn assert_outside(&self, path: &str) {
        let class = self.classify(path).await;
        assert!(matches!(class, PathClass::Outside { .. }), "{path}: {class:?}");
    }
    async fn canonical(&self, relative: &str) -> Option<CanonicalProject> {
        canonical_project(&*self.api, &self.at(relative)).await
    }
}

fn named(project: &CanonicalProject) -> String {
    format!("{}/{}", project.workspace, project.name)
}

fn caller() -> ThreadCaller {
    ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: String::new(),
        workspace: String::new(),
        cwd: String::new(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c".into(),
        runtime_mode: RuntimeMode::Auto,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    }
}

fn target(workspace: &str, class: TargetClass) -> GateWorkspaceTarget {
    GateWorkspaceTarget { workspace: workspace.into(), class }
}

/// "paths: inside a project (symlinks resolved) → that project; the root, a workspace, outside the sandbox → outside"
#[rt::test]
async fn paths_inside_a_project_are_that_project_and_anything_else_is_outside() {
    let t = tree();
    assert_eq!(named(&t.project_at("src/missing-file.ts").await), "acme/api");
    assert_eq!(t.project_at(&t.at("acme/web")).await.name, "web");
    assert_eq!(named(&t.project_at(&t.at("acme/api/link-to-beta/x")).await), "beta/app", "a link classifies by its target");
    let elsewhere = join(&[&t.root, "elsewhere"]);
    for path in [t.ws.clone(), t.at("acme"), elsewhere, "/etc/passwd".into(), t.at("acme/api/link-out/x"), t.at("acme/../../elsewhere")] {
        t.assert_outside(&path).await;
    }
    assert_eq!(t.canonical("acme").await, None, "a workspace is no project");
    assert_eq!(t.canonical("acme/api/src").await, None, "nor is a directory inside one");
    assert_eq!(t.canonical("acme/removed").await, None, "a removed project is none (PROJECT_NOT_FOUND)");
}

/// "paths: a file beside the projects is no project — workspace level, root level, or linked to; a real project's files are"
#[rt::test]
async fn a_file_beside_the_projects_is_no_project() {
    let t = tree();
    let cwd = t.at("acme/api");
    let notes = t.at("acme/notes.txt");
    let linked = join(&[&t.root, "elsewhere/link-to-notes"]);
    write_file(&notes, "workspace-level file").unwrap();
    write_file(&t.at("root-notes.txt"), "root-level file").unwrap();
    write_file(&t.at("acme/api/README.md"), "a project's file").unwrap();
    symlink(&notes, &t.at("acme/api/link-to-notes")).unwrap();
    symlink(&notes, &linked).unwrap();
    for path in
        [notes.clone(), "../notes.txt".into(), t.at("root-notes.txt"), t.at("acme/api/link-to-notes"), linked, t.at("acme/not-a-project/x.txt")]
    {
        t.assert_outside(&path).await;
    }
    assert_eq!(t.project_at(&cwd).await.canonical, cwd);
    assert_eq!(named(&t.project_at("README.md").await), "acme/api");
    // The gate denies the workspace-level file for a chat caller (S6).
    let me = ThreadCaller { project_path: cwd.clone(), workspace: "acme".into(), cwd, ..caller() };
    let claim = ScopeClaim { paths: Some(vec![notes.clone()]), ..Default::default() };
    assert_eq!(gate_facts(&*t.api, &me, &claim).await.unwrap().denied_paths, [notes]);
}

/// "workspace-level targets: the caller's own workspace is own, any other (and every one for a caller with no project) is
/// other-workspace"
#[rt::test]
async fn workspace_level_targets_are_own_only_in_the_callers_workspace() {
    let t = tree();
    let in_acme = ThreadCaller { project_path: t.at("acme/api"), workspace: "acme".into(), ..caller() };
    let claim = |names: &[&str]| ScopeClaim { workspaces: Some(names.iter().map(|name| (*name).to_owned()).collect()), ..Default::default() };
    let facts = gate_facts(&*t.api, &in_acme, &claim(&["acme", "beta", "beta"])).await.unwrap();
    assert_eq!(facts.workspace_targets, [target("acme", TargetClass::Own), target("beta", TargetClass::OtherWorkspace)]);
    let homeless = gate_facts(&*t.api, &caller(), &claim(&["acme"])).await.unwrap();
    assert_eq!(homeless.workspace_targets, [target("acme", TargetClass::OtherWorkspace)], "no project of its own: fail closed");
    assert_eq!(gate_facts(&*t.api, &in_acme, &ScopeClaim::default()).await.unwrap().workspace_targets, []);
}

/// "target classes, and a caller bound to no project: every target is other"
#[rt::test]
async fn target_classes() {
    let t = tree();
    let own = t.canonical("acme/api").await;
    for (own, path, class) in [
        (own.as_ref(), "acme/api", TargetClass::Own),
        (own.as_ref(), "acme/web", TargetClass::SameWorkspace),
        (own.as_ref(), "beta/app", TargetClass::OtherWorkspace),
        (None, "acme/api", TargetClass::OtherWorkspace),
    ] {
        assert_eq!(classify_target(own, &t.canonical(path).await.unwrap()), class, "{path}");
    }

    let me = ThreadCaller { project_path: t.at("acme/api"), workspace: "acme".into(), cwd: t.at("acme/api"), ..caller() };
    let claim = ScopeClaim {
        projects: vec![t.at("acme/web"), t.at("acme/web")],
        paths: Some(vec!["src/a.ts".into(), "/etc/hosts".into(), t.at("beta/app/README.md")]),
        pending_projects: Some(vec![PendingProject { workspace: "acme".into() }, PendingProject { workspace: "zeta".into() }]),
        ..Default::default()
    };
    let facts = gate_facts(&*t.api, &me, &claim).await.unwrap();
    assert_eq!(
        facts.targets.iter().map(|target| (target.workspace.as_str(), target.class)).collect::<Vec<_>>(),
        [("acme", TargetClass::SameWorkspace), ("acme", TargetClass::Own), ("beta", TargetClass::OtherWorkspace)]
    );
    assert_eq!(facts.denied_paths, ["/etc/hosts"]);
    assert_eq!(facts.pending_targets, [target("acme", TargetClass::SameWorkspace), target("zeta", TargetClass::OtherWorkspace)]);
    let no_project = ScopeClaim { projects: vec![t.at("acme")], ..Default::default() };
    assert_eq!(gate_facts(&*t.api, &me, &no_project).await.unwrap_err().code(), Some("PROJECT_NOT_FOUND"));
}

/// `chatSummary({ id, lineage })`.
fn tab(id: &str, lineage: Option<ThreadLineage>) -> SessionSummary {
    SessionSummary { id: id.into(), lineage, ..chat_summary() }
}

fn link(parent: &str, relation: ThreadLineageRelation, agent_created: bool) -> Option<ThreadLineage> {
    Some(ThreadLineage { agent_created, ..ThreadLineage::new(parent, relation, "x") })
}

/// "own children: lineage parent = the caller AND agentCreated; a GUI fork is never the agent's"
#[rt::test]
async fn own_children_are_the_ones_the_caller_agent_created() {
    use ThreadLineageRelation::{Delegate, Fork, Opened};
    let sessions = [tab("kid", link("me", Delegate, true)), tab("gui-fork", link("me", Fork, false)), tab("cousin", link("other", Opened, true))];
    let body = serde_json::to_value(sessions).unwrap();
    let api = FakeDaemonApi::new().on(DaemonMethod::Get, "/api/sessions", DaemonResponse { status: 200, body });
    let claim = ScopeClaim {
        sessions: ["me", "kid", "gui-fork", "cousin", "ghost"].map(String::from).into(),
        own_children_only: Some("only yours".into()),
        ..Default::default()
    };
    let facts = gate_facts(&*api, &caller(), &claim).await.unwrap();
    assert_eq!(facts.not_own_children, ["gui-fork", "cousin", "ghost"], "self is judged by scope.self, not as a child");
    let none = FakeDaemonApi::new();
    let claim = ScopeClaim { sessions: vec!["kid".into()], ..Default::default() };
    let facts = gate_facts(&*none, &caller(), &claim).await.unwrap();
    assert!(facts.not_own_children.is_empty(), "no ownChildrenOnly: nothing read");
}

/// "workflow-owned: owner on the tab or any ancestor; a closed ancestor fails closed only behind an agent-made link"
#[test]
fn workflow_owned_by_the_tab_or_any_ancestor() {
    use ThreadLineageRelation::{Delegate, Fork, Opened};
    let owner = WorkflowSessionOwner { workflow_id: "wf".into(), run_id: "r".into(), node_id: "n".into() };
    let sessions = [
        SessionSummary { owner: Some(SessionOwner::Workflow(owner)), ..tab("root", None) },
        tab("child", link("root", Delegate, true)),
        tab("grandchild", link("child", Fork, false)),
        tab("user", None),
        tab("user-kid", link("user", Delegate, true)),
        tab("orphan-agent", link("closed", Delegate, true)),
        tab("orphan-gui", link("closed", Fork, false)),
        tab("orphan-legacy-delegate", link("closed", Delegate, false)),
        tab("orphan-opened", link("closed", Opened, false)),
        tab("loop-a", link("loop-b", Delegate, true)),
        tab("loop-b", link("loop-a", Delegate, true)),
    ];
    for (id, owned, why) in [
        ("root", true, ""),
        ("child", true, ""),
        ("grandchild", true, "a fork of a workflow-owned chat is workflow-owned"),
        ("user", false, ""),
        ("user-kid", false, ""),
        ("orphan-agent", true, "an agent made it and its parent is gone: fail closed"),
        ("orphan-gui", false, "a person forked it: not owned"),
        ("orphan-legacy-delegate", true, "an unflagged (legacy) delegate behind a closed parent fails closed"),
        ("orphan-opened", true, "an unflagged opened chat behind a closed parent fails closed"),
        ("loop-a", true, "a lineage cycle fails closed"),
        ("unknown", true, "a thread with no tab fails closed"),
    ] {
        assert_eq!(is_workflow_owned(&sessions, id), owned, "{id}: {why}");
    }
}

/// "workflow-owned: the inheritable lineage marker is proof on its own — even behind a GUI fork of a closed parent"
#[test]
fn the_inheritable_marker_is_proof_of_workflow_ownership_on_its_own() {
    let fork = |parent: &str| ThreadLineage::new(parent, ThreadLineageRelation::Fork, "x");
    let sessions = [
        tab("marked-fork", Some(ThreadLineage { workflow_owned: true, ..fork("closed") })),
        tab("kid", Some(fork("marked-fork"))),
        tab("plain-fork", Some(fork("closed"))),
    ];
    assert!(is_workflow_owned(&sessions, "marked-fork"), "without the marker this GUI fork of a closed parent would read as not owned");
    assert!(is_workflow_owned(&sessions, "kid"), "a descendant of a marked thread is owned through the walk");
    assert!(!is_workflow_owned(&sessions, "plain-fork"));
}
