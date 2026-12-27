//! Port of apps/daemon/src/mcp/fs-tools.test.ts
use super::{FsDirectoryError, FsTools, FsToolsOptions, ListFilesEntry, ListFilesEntryKind as Kind, ReadFileWindowOptions, ReadFileWindowResult};
use orq_config_3::config_pkg::fs::FsSandboxError;
use orq_mcp_1::mcp::errors::ToolError;
use rt::fs::MkdirOptions;
use rt::fs::sync::{mkdir, symlink};
use rt::intl::locale_compare;
use rt::testing::{TempDir, temp_dir};

fn make_root() -> TempDir {
    temp_dir("orq-fs-tools-")
}
fn tools(root: &TempDir) -> FsTools {
    FsTools::new(FsToolsOptions { fs_root: root.path().into(), boxes: None })
}
fn window(offset: i64, max_bytes: i64) -> ReadFileWindowOptions {
    ReadFileWindowOptions { offset: Some(offset), max_bytes: Some(max_bytes) }
}
/// The `ToolError` that failed the call.
#[track_caller]
fn tool_error<T: std::fmt::Debug>(result: rt::Result<T>) -> ToolError {
    let error = result.expect_err("a refusal");
    error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("{error:?}")).clone()
}
/// The call failed on a sandbox escape; its message.
#[track_caller]
fn escape<T: std::fmt::Debug>(result: rt::Result<T>) -> String {
    let error = result.expect_err("a refusal");
    assert!(error.is::<FsSandboxError>(), "{error:?}");
    error.message().to_string()
}

/// "listFiles accepts relative and absolute paths and returns sorted file, dir, and symlink entries"
#[rt::test]
async fn list_files_accepts_relative_and_absolute_paths() {
    let root = make_root();
    let nested = root.join("nested");
    mkdir(&root.join("nested/subdir"), MkdirOptions::RECURSIVE).unwrap();
    root.write("nested/b.txt", "hello");
    root.write("nested/a.txt", "abc");
    symlink(&root.join("nested/a.txt"), &root.join("nested/link-to-a")).unwrap();

    let tools = tools(&root);
    let relative = tools.list_files("nested").await.unwrap();
    let absolute = tools.list_files(&nested).await.unwrap();

    assert_eq!(relative.path, nested);
    assert_eq!(absolute, relative);
    assert!(!relative.truncated);
    let entry = |name: &str, kind: Kind, size: i64| ListFilesEntry { name: name.into(), kind, size };
    assert_eq!(relative.entries, [entry("a.txt", Kind::File, 3), entry("b.txt", Kind::File, 5), entry("link-to-a", Kind::Symlink, 0), entry("subdir", Kind::Dir, 0)]);
}

/// "listFiles rejects sandbox escapes and missing directories with safe errors"
#[rt::test]
async fn list_files_rejects_escapes_and_missing_directories() {
    let root = make_root();
    let outside = temp_dir("orq-fs-tools-outside-list-");
    symlink(&outside, &root.join("outside-link")).unwrap();
    let tools = tools(&root);

    let message = escape(tools.list_files("/etc/shadow").await);
    assert!(!message.contains("/etc/shadow"), "{message}");
    let message = escape(tools.list_files("outside-link").await);
    assert!(!message.contains(outside.path()), "{message}");
    let message = tool_error(tools.list_files("missing").await).message;
    assert!(!message.contains(root.path()), "{message}");
    assert!(message.to_lowercase().contains("not found"), "{message}");
}

/// "listFiles caps entries and marks truncated after 500"
#[rt::test]
async fn list_files_caps_entries() {
    let root = make_root();
    for i in 0..501 {
        root.write(&format!("many/f{i:04}.txt"), "x");
    }
    let result = tools(&root).list_files("many").await.unwrap();
    assert_eq!(result.entries.len(), 500);
    assert!(result.truncated);
    let names: Vec<&str> = result.entries.iter().map(|entry| entry.name.as_str()).collect();
    let mut sorted = names.clone();
    sorted.sort_by(|a, b| locale_compare(a, b));
    assert_eq!(names, sorted);
}

/// "readFileWindow reads the default window and supports byte-offset paging"
#[rt::test]
async fn read_file_window_reads_the_default_window_and_pages() {
    let root = make_root();
    root.write("large.txt", format!("{}tail", "a".repeat(65_536)));
    let tools = tools(&root);

    let first = tools.read_file_window("large.txt", ReadFileWindowOptions::default()).await.unwrap();
    let second = tools.read_file_window("large.txt", window(65_536, 10)).await.unwrap();

    assert!(first.text == "a".repeat(65_536), "{} characters", first.text.len());
    assert_eq!((first.size, first.offset, first.truncated), (65_536 + 4, 0, true));
    assert_eq!((second.text.as_str(), second.offset, second.truncated), ("tail", 65_536, false));
}

/// "readFileWindow refuses binary files, directories, and missing files with safe ToolErrors"
#[rt::test]
async fn read_file_window_refuses_what_it_cannot_read() {
    let root = make_root();
    root.write("binary.bin", [65, 0, 66]);
    mkdir(&root.join("dir"), MkdirOptions::RECURSIVE).unwrap();
    let tools = tools(&root);
    let read = |path: &'static str| tools.read_file_window(path, ReadFileWindowOptions::default());

    let message = tool_error(read("binary.bin").await).message;
    assert!(message.to_lowercase().contains("binary"), "{message}");
    let directory = read("dir").await;
    assert!(directory.as_ref().unwrap_err().is::<FsDirectoryError>(), "read_file lists a directory instead");
    assert_eq!(tool_error(directory), ToolError::new("INVALID_ARGUMENT", "Path is a directory."), "a ToolError too, never an internal error");
    let message = tool_error(read("missing.txt").await).message;
    assert!(message.to_lowercase().contains("not found"), "{message}");
    assert!(!message.contains(root.path()), "{message}");
}

/// "readFileWindow blocks symlinks that resolve outside the sandbox"
#[rt::test]
async fn read_file_window_blocks_symlinks_out_of_the_sandbox() {
    let root = make_root();
    let outside = temp_dir("orq-fs-tools-outside-");
    symlink(&outside.write("secret.txt", "secret"), &root.join("secret-link")).unwrap();
    escape(tools(&root).read_file_window("secret-link", ReadFileWindowOptions::default()).await);
}

/// "readFileWindow ends a window on a UTF-8 character boundary and says how many bytes it consumed"
#[rt::test]
async fn read_file_window_ends_on_a_character_boundary() {
    let root = make_root();
    // 1-, 2-, 3- and 4-byte characters, so window ends land inside each kind.
    let content = "a語bé語d😀e".repeat(8);
    root.write("cjk.txt", &content);
    let tools = tools(&root);
    let (total, mut offset, mut text, mut short, mut pages) = (content.len() as i64, 0, String::new(), 0, 0);
    while offset < total {
        assert!(pages < 10_000, "paging advances");
        let page = tools.read_file_window("cjk.txt", window(offset, 10)).await.unwrap();
        assert!(!page.text.contains('\u{fffd}'), "page at {offset} splits no character");
        assert_eq!(page.consumed, page.text.len() as i64, "consumed is exactly the bytes the text covers");
        assert!(page.consumed > 0 && page.consumed <= 10);
        if page.consumed < 10 && page.truncated {
            short += 1;
        }
        text += &page.text;
        offset += page.consumed;
        pages += 1;
        assert_eq!(page.truncated, offset < total);
    }
    assert_eq!(text, content, "the pages concatenate to the file");
    assert!(short > 0, "some windows ended early, on a boundary");
}

/// "readFileWindow: a window narrower than its first character takes that character whole, so paging never stalls"
#[rt::test]
async fn a_window_narrower_than_its_first_character_takes_it_whole() {
    let root = make_root();
    let path = root.write("wide.txt", "語😀x");
    let tools = tools(&root);
    for (offset, max_bytes, text, truncated, consumed) in [(0, 1, "語", true, 3), (3, 2, "😀", true, 4), (7, 1, "x", false, 1)] {
        let expected = ReadFileWindowResult { path: path.clone(), text: text.into(), size: 8, offset, truncated, consumed };
        assert_eq!(tools.read_file_window("wide.txt", window(offset, max_bytes)).await.unwrap(), expected);
    }
}
