//! Port of apps/daemon/src/mcp/addressing.test.ts
use super::{CanonicalProject, FixedRoots, PathClass, ProjectRef, caller_host_path, canonical_project, classify_path, project_names_for, resolve_project};
use orq_api_5::api_pkg::{BoxOs, box_path_map_for, host_to_box_path};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_catalog_1::mcp::catalog::approval_double::test_caller;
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

/// A chat in `project` whose CLI runs on the host.
fn host_caller(project: &str) -> ThreadCaller {
    ThreadCaller {
        project_path: project.into(),
        workspace: "acme".into(),
        cwd: project.into(),
        call_id: "c1".into(),
        runtime_mode: RuntimeMode::Auto,
        ..test_caller()
    }
}

/// The same chat in a Windows box.
fn windows_caller(project: &str) -> ThreadCaller {
    ThreadCaller { box_paths: Some(box_path_map_for(BoxOs::Win32)), ..host_caller(project) }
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

/// "a Windows box chat's C:\\orq\\… or /c/orq/… project path resolves as its host path; ws/project and host paths as for everyone; a host
/// chat's C:\\… is no project"
#[rt::test]
async fn a_windows_box_chats_project_path_resolves_as_its_host_path() {
    let s = sandbox();
    let project = s.project();
    let host = host_caller(&project.path);
    let windows = windows_caller(&project.path);
    let boxed = host_to_box_path(&box_path_map_for(BoxOs::Win32), &project.path).unwrap();
    let slashed = str16::slice_from(&boxed, 2).replace('\\', "/");
    let drive = format!("c:{slashed}\\");
    let (git_bash, cygwin, trailing) = (format!("/c{slashed}"), format!("/cygdrive/c{slashed}/"), format!("{}/", project.path));
    for input in [boxed.as_str(), &drive, &git_bash, &cygwin, "acme/api", &project.path, &trailing] {
        assert_eq!(resolve_project(&s.api, input, Some(&windows)).await.unwrap(), project, "{input}");
    }
    assert_eq!(s.refusal("D:\\acme\\api", Some(&windows)).await.code, "PERMISSION_DENIED");
    assert_eq!(s.refusal(&boxed, Some(&host)).await.code, "PROJECT_NOT_FOUND");
}

/// "a directory under the root whose name begins with two dots is inside it; the root's parent is not"
#[test]
fn a_directory_whose_name_begins_with_two_dots_is_inside_the_root() {
    for (path, workspace, name) in [("/w/..cache/api", Some("..cache"), Some("api")), ("/w/../x/y", None, None), ("/x", None, None)] {
        let names = project_names_for(path, "/w");
        assert_eq!((names.workspace.as_deref(), names.name.as_deref()), (workspace, name), "{path}");
    }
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

/// Beyond the TS suite: every spelling a Windows box's path argument may have, each with what `callerHostPath` answers in Node.
#[test]
fn a_windows_box_chats_path_spellings_are_mapped_or_refused() {
    let base = "/w/acme/api";
    let windows = windows_caller(base);
    for (path, host) in [
        ("C:\\orq\\w\\a", "/w/a"),
        ("c:/ORQ/w//a/../b/", "/w/b"),
        ("build\\out.zip", "/w/acme/api/build/out.zip"),
        ("build/out.zip", "/w/acme/api/build/out.zip"),
        ("..\\..\\x", "/w/x"),
        ("\\orq\\w\\a", "/w/a"),
        ("C:x", "/w/acme/api/x"),
        ("", "/w/acme/api"),
        ("/c/orq/w/a", "/w/a"),
        ("/cygdrive/C/orq/w", "/w"),
        ("/c/orq", "/"),
        // No drive: a host path, as given.
        ("/cc/x", "/cc/x"),
        ("/etc/x/../y", "/etc/x/../y"),
        ("/c/orq/a\nb", "/c/orq/a\nb"),
    ] {
        assert_eq!(caller_host_path(Some(&windows), path, base).unwrap(), host, "{path}");
    }
    let long = format!("\\\\srv\\{}", "é".repeat(150));
    let clipped = format!("\\\\srv\\{}…", "é".repeat(93));
    for (path, shown) in [
        ("/c", "/c"),
        ("\\w\\a", "\\w\\a"),
        ("D:x", "D:x"),
        ("D:\\acme", "D:\\acme"),
        ("C:\\orq\\..\\x", "C:\\orq\\..\\x"),
        ("\\\\srv\\share\\x", "\\\\srv\\share\\x"),
        (&long, &clipped),
    ] {
        let error = caller_host_path(Some(&windows), path, base).expect_err(path);
        let error = error.downcast_ref::<ToolError>().unwrap();
        let message = format!("\"{shown}\" is outside C:\\orq, where this box sees the host's files: paths must lie inside a project.");
        assert_eq!((error.code.as_str(), &error.message), ("PERMISSION_DENIED", &message));
    }
    for caller in [None, Some(&host_caller(base))] {
        assert_eq!(caller_host_path(caller, "a\\b", base).unwrap(), "/w/acme/api/a\\b");
        assert_eq!(caller_host_path(caller, "/x/../y", base).unwrap(), "/x/../y");
    }
}

/// Beyond the TS suite: the workspaces root reached through a symlink, and each kind of place that is no project, with what
/// `classifyPath`, `canonicalProject` and `resolveProject` answer in Node.
#[rt::test]
async fn paths_are_classified_by_their_real_place() {
    let root = temp_dir("mcp-addr-");
    let real = rt::fs::sync::realpath(root.path()).unwrap();
    let at = |relative: &str| join(&[&real, relative]);
    for dir in ["real/acme/api/src", "real/.hid/p", "real/..odd/p", "out"] {
        mkdir(&at(dir), MkdirOptions::RECURSIVE).unwrap();
    }
    rt::fs::sync::write_file(&at("real/acme/notes.txt"), "").unwrap();
    symlink(&at("out"), &at("real/acme/escape")).unwrap();
    symlink(&at("real/acme/api"), &at("real/acme/alias")).unwrap();
    symlink(&at("real"), &at("ws")).unwrap();
    let project = CanonicalProject { canonical: at("real/acme/api"), workspace: "acme".into(), name: "api".into() };
    let ws = at("ws");
    let narrow = FixedRoots { fs_root: ws.clone(), workspaces_dir: ws.clone() };

    for (path, place) in [("acme/api/", ""), ("acme/api/src/new.txt", "/src/new.txt"), ("acme/alias/f", "/f"), (&at("real/acme/api"), "")] {
        let expected = PathClass::Project { project: project.clone(), path: format!("{}{place}", project.canonical) };
        assert_eq!(classify_path(&narrow, path, &ws).await, expected, "{path}");
    }
    for (path, place) in [
        ("", "real"),
        ("acme", "real/acme"),
        ("acme/notes.txt", "real/acme/notes.txt"),
        ("acme/gone/x", "real/acme/gone/x"),
        (".hid/p", "real/.hid/p"),
        ("..odd/p", "real/..odd/p"),
        // Outside the sandbox nothing is followed: the path as resolved.
        ("acme/escape/f", "ws/acme/escape/f"),
    ] {
        assert_eq!(classify_path(&narrow, path, &ws).await, PathClass::Outside { path: at(place) }, "{path}");
    }
    let wide = FixedRoots { fs_root: real.clone(), workspaces_dir: ws.clone() };
    assert_eq!(classify_path(&wide, "acme/escape/f", &ws).await, PathClass::Outside { path: at("out/f") });
    assert_eq!(classify_path(&narrow, "etc", "").await, PathClass::Outside { path: "/etc".into() });

    for path in ["ws/acme/api", "ws/acme/alias", "real/acme/api"] {
        assert_eq!(canonical_project(&wide, &at(path)).await.as_ref(), Some(&project), "{path}");
    }
    for path in ["ws", "ws/acme", "ws/acme/api/src", "ws/acme/notes.txt", "ws/acme/escape", "ws/acme/gone", "ws/.hid/p", "ws/..odd/p"] {
        assert_eq!(canonical_project(&wide, &at(path)).await, None, "{path}");
    }

    for (path, why) in [
        ("ws", "is the workspaces root, not a project. Pass \"<workspace>/<project>\" (list_projects names them)."),
        ("ws/acme", "is a workspace, not a project. Pass \"<workspace>/<project>\" (list_projects names them)."),
        ("out", "is not inside a workspace. Pass \"<workspace>/<project>\" (list_projects names them)."),
        ("ws/acme/api/src", "is inside project acme/api; pass the project itself."),
    ] {
        assert_eq!(refusal(&wide, &at(path), None).await.message, format!("\"{}\" {why}", at(path)));
    }
}
