//! Port of apps/daemon/src/mcp/addressing.test.ts
use super::{FixedRoots, ProjectRef, resolve_project};
use orq_api_5::api_pkg::{BoxOs, box_path_map_for, host_to_box_path};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_config_3::config_pkg::AgentAdapterId;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use rt::fs::sync::{mkdir, symlink};
use rt::fs::MkdirOptions;
use rt::path::join;
use rt::str16;
use rt::testing::{TempDir, temp_dir};

struct Sandbox {
    root: TempDir,
    api: FixedRoots,
}

fn sandbox() -> Sandbox {
    let root = temp_dir("mcp-addr-");
    let workspaces_dir = root.join("workspaces");
    mkdir(&join(&[&workspaces_dir, "acme", "api"]), MkdirOptions::RECURSIVE).unwrap();
    mkdir(&root.join("outside"), MkdirOptions::RECURSIVE).unwrap();
    symlink(&root.join("outside"), &join(&[&workspaces_dir, "acme", "escape"])).unwrap();
    Sandbox { root, api: FixedRoots { fs_root: workspaces_dir.clone(), workspaces_dir } }
}

impl Sandbox {
    fn at(&self, relative: &str) -> String {
        join(&[&self.api.workspaces_dir, relative])
    }
    /// `acme/api`, resolved.
    fn project(&self) -> ProjectRef {
        ProjectRef { workspace: Some("acme".into()), name: Some("api".into()), path: self.at("acme/api") }
    }
    /// What refuses `input`.
    async fn refusal(&self, input: &str, caller: Option<&ThreadCaller>) -> ToolError {
        refusal(&self.api, input, caller).await
    }
}

async fn refusal(api: &FixedRoots, input: &str, caller: Option<&ThreadCaller>) -> ToolError {
    let error = resolve_project(api, input, caller).await.expect_err(input);
    error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("{input}: {error:?}")).clone()
}

/// "workspace/name resolves to the joined path"
#[rt::test]
async fn workspace_name_resolves_to_the_joined_path() {
    let s = sandbox();
    assert_eq!(resolve_project(&s.api, "acme/api", None).await.unwrap(), s.project());
}

/// "an absolute path inside the sandbox resolves and is normalised; names are derived"
#[rt::test]
async fn an_absolute_path_inside_the_sandbox_resolves_and_is_normalised() {
    let s = sandbox();
    assert_eq!(resolve_project(&s.api, &format!("{}/", s.at("acme/api")), None).await.unwrap(), s.project());
}

/// "a Windows box chat's C:\\orq\\… project path resolves as its host path; ws/project and host paths as for everyone; a host
/// chat's C:\\… is no project"
#[rt::test]
async fn a_windows_box_chats_project_path_resolves_as_its_host_path() {
    let s = sandbox();
    let project = s.project();
    let host = ThreadCaller {
        thread_id: "me".into(),
        title: "Me".into(),
        project_path: project.path.clone(),
        workspace: "acme".into(),
        cwd: project.path.clone(),
        box_paths: None,
        project_box_id: None,
        agent_id: AgentAdapterId::Claude,
        call_id: "c1".into(),
        runtime_mode: RuntimeMode::Auto,
        planning: false,
        workflow_owned: false,
        exchange: None,
        delivered: None,
    };
    let windows = ThreadCaller { box_paths: Some(box_path_map_for(BoxOs::Win32)), ..host.clone() };
    let boxed = host_to_box_path(&box_path_map_for(BoxOs::Win32), &project.path).unwrap();
    let respelled = format!("c:{}\\", str16::slice_from(&boxed, 2).replace('\\', "/"));
    for input in [boxed.as_str(), &respelled, "acme/api", &project.path] {
        assert_eq!(resolve_project(&s.api, input, Some(&windows)).await.unwrap(), project, "{input}");
    }
    assert_eq!(s.refusal("D:\\acme\\api", Some(&windows)).await.code, "PERMISSION_DENIED");
    assert_eq!(s.refusal(&boxed, Some(&host)).await.code, "PROJECT_NOT_FOUND");
}

/// "missing project, bad names and escapes are refused with codes"
#[rt::test]
async fn missing_project_bad_names_and_escapes_are_refused_with_codes() {
    let s = sandbox();
    for (input, code) in [
        ("acme/nope", "PROJECT_NOT_FOUND"),
        ("../x/y", "PROJECT_NOT_FOUND"),
        ("acme/escape", "PATH_NOT_ALLOWED"),
        ("/etc", "PATH_NOT_ALLOWED"),
        ("acme", "PROJECT_NOT_FOUND"),
    ] {
        assert_eq!(s.refusal(input, None).await.code, code, "{input}");
    }
}

/// "a directory inside a project is refused and names the project"
#[rt::test]
async fn a_directory_inside_a_project_is_refused_and_names_the_project() {
    let s = sandbox();
    let src = s.at("acme/api/src");
    mkdir(&src, MkdirOptions::default()).unwrap();
    let error = s.refusal(&src, None).await;
    assert_eq!(error.code, "PROJECT_NOT_FOUND");
    assert!(error.message.contains("inside project acme/api"), "{}", error.message);
}

/// "directories above or outside a project are refused with PROJECT_NOT_FOUND"
#[rt::test]
async fn directories_above_or_outside_a_project_are_refused() {
    let s = sandbox();
    let root = s.api.workspaces_dir.clone();
    for input in [root.clone(), format!("{root}/"), s.at("acme")] {
        assert_eq!(s.refusal(&input, None).await.code, "PROJECT_NOT_FOUND", "{input}");
    }
    let wider = FixedRoots { fs_root: s.root.path().to_owned(), workspaces_dir: root };
    assert_eq!(refusal(&wider, &s.root.join("outside"), None).await.code, "PROJECT_NOT_FOUND");
}
