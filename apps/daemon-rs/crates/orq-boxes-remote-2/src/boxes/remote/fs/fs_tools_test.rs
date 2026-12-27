//! Port of apps/daemon/src/boxes/remote/fs/fs-tools.test.ts
//!
//! The MCP `read_file` reads (FsTools) for a path in a box project: same results and errors, read in the box.
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_config_3::config_pkg::fs::FsSandboxError;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_3::mcp::fs_tools::{FsDirectoryError, FsTools, FsToolsOptions, ListFilesEntryKind, ReadFileWindowOptions, ReadFileWindowResult};
use rt::fs::MkdirOptions;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

struct Fixture {
    _dir: TempDir,
    tools: FsTools,
    project: String,
    connection: Rc<BoxDiskConnection>,
}
impl Fixture {
    fn new() -> Self {
        let dir = temp_dir("orq-box-fstools-");
        let root = sync::realpath(dir.path()).unwrap();
        let fs_root = format!("{root}/workspaces");
        let project = format!("{fs_root}/acme/engine");
        sync::mkdir(&project, MkdirOptions::RECURSIVE).unwrap(); // the host stub, left empty
        let connection = box_disk_connection(BoxDiskOptions { disk: format!("{root}/disk"), ..Default::default() });
        let local = |rel: &str| connection.local(&format!("{project}/{rel}"));
        sync::mkdir(&local("src"), MkdirOptions::RECURSIVE).unwrap();
        sync::write_file(&local("src/a.txt"), "héllo wörld\n").unwrap();
        sync::write_file(&local("src/b.bin"), [1, 0, 2]).unwrap();
        sync::mkdir(&connection.local("/etc"), MkdirOptions::RECURSIVE).unwrap();
        sync::write_file(&connection.local("/etc/shadow"), "secret").unwrap();
        sync::symlink(&connection.local("/etc"), &local("etc")).unwrap();
        let registry: Rc<dyn BoxRegistry> =
            fake_box_registry(FakeBoxRegistryOptions { project_path: project.clone(), connection: Some(connection.clone()), ..Default::default() });
        let tools = FsTools::new(FsToolsOptions { fs_root, boxes: Some(Rc::new(move || Some(registry.clone()))) });
        Self { _dir: dir, tools, project, connection }
    }
    fn at(&self, rel: &str) -> String {
        format!("{}/{rel}", self.project)
    }
    async fn read(&self, rel: &str, offset: Option<i64>, max_bytes: Option<i64>) -> rt::Result<ReadFileWindowResult> {
        self.tools.read_file_window(&self.at(rel), ReadFileWindowOptions { offset, max_bytes }).await
    }
}

/// "listFiles and readFileWindow read a box project"
#[rt::test]
async fn list_files_and_read_file_window_read_a_box_project() {
    let f = Fixture::new();
    let listing = f.tools.list_files(&f.at("src")).await.unwrap();
    assert_eq!(listing.path, f.at("src"));
    let entries: Vec<_> = listing.entries.iter().map(|entry| (entry.name.as_str(), entry.kind, entry.size)).collect();
    assert_eq!(entries, [("a.txt", ListFilesEntryKind::File, 14), ("b.bin", ListFilesEntryKind::File, 3)]);
    assert_eq!(f.tools.list_files("acme/engine/src").await.unwrap(), listing, "a relative path is taken from fsRoot");

    let whole = f.read("src/a.txt", None, None).await.unwrap();
    assert_eq!(whole, ReadFileWindowResult { path: f.at("src/a.txt"), text: "héllo wörld\n".into(), size: 14, offset: 0, truncated: false, consumed: 14 });
    // A window that would split "é" ends before it; the next starts right there.
    let first = f.read("src/a.txt", None, Some(2)).await.unwrap();
    assert_eq!((first.text.as_str(), first.consumed, first.truncated), ("h", 1, true));
    let second = f.read("src/a.txt", Some(1), Some(1)).await.unwrap();
    assert_eq!((second.text.as_str(), second.consumed), ("é", 2));
}

/// "box reads refuse binaries, directories, escapes and an unreachable box with agent-facing errors"
#[rt::test]
async fn box_reads_refuse_with_agent_facing_errors() {
    let f = Fixture::new();
    let tool_error = |error: rt::Error| error.downcast_ref::<ToolError>().unwrap().clone();
    let refused = async |rel: &str| f.read(rel, None, None).await.unwrap_err();
    assert!(tool_error(refused("src/b.bin").await).message.contains("binary"));
    assert!(refused("src").await.is::<FsDirectoryError>());
    assert_eq!(tool_error(refused("nope.txt").await).message, "File not found.");
    assert_eq!(tool_error(f.tools.list_files(&f.at("nope")).await.unwrap_err()).message, "Directory not found.");
    assert!(refused("etc/shadow").await.is::<FsSandboxError>());
    f.connection.set_connected(false);
    assert_eq!(tool_error(refused("src/a.txt").await).code, "BOX_NOT_READY");
}
