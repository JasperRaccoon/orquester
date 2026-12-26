//! Port of apps/daemon/src/mcp/tools/files.ts
//!
//! Catalog family module `files` (read_file) (unified MCP design 2026-10-15 §4 row 20, §5.1 ruling S6, D-19): a file
//! (paged) or a directory listing, through `DaemonApi::read_file_range` / `list_directory`.
use super::{object, object_of, set, tool_error};
use orq_api_5::api_pkg::ToolsetId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonApiOptional, ListFilesResult, ReadFileWindowOptions, ReadFileWindowResult};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, result_bytes};
use orq_mcp_2::mcp::addressing::caller_host_path;
use orq_mcp_3::mcp::fs_tools::{DEFAULT_READ_BYTES, FsDirectoryError, MAX_FS_ENTRIES, MAX_READ_BYTES};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolCaller, ToolResultKind, ToolSpec,
    define_tool,
};
use rt::json::{Map, Value};
use rt::{LocalBoxFuture, Result};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::z;

/// A listing that fits one result (`ok()` cuts anything over `MAX_RESULT_BYTES` and loses its fields): over budget, the entries after
/// the last one that fits are dropped and `truncated` is set.
fn fit_listing(mut listing: ListFilesResult) -> ListFilesResult {
    if result_bytes(&listing) <= MAX_RESULT_BYTES {
        return listing;
    }
    let entries = std::mem::take(&mut listing.entries);
    listing.truncated = true;
    let mut used = result_bytes(&listing);
    for entry in entries {
        let cost = result_bytes(&entry) + i64::from(!listing.entries.is_empty()); // the separating comma
        if used + cost > MAX_RESULT_BYTES {
            break;
        }
        used += cost;
        listing.entries.push(entry);
    }
    listing
}

/// The path a call reads: a chat caller's relative path is taken from its working directory (the one the gate classified, §5.1), an
/// external caller's from the sandbox root (as `read_file` always took it).
fn target_path(path: &str, caller: &ToolCaller) -> Result<String> {
    match caller.thread() {
        Some(caller) => caller_host_path(Some(caller), path, if caller.cwd.is_empty() { "/" } else { &caller.cwd }),
        None => Ok(path.to_owned()),
    }
}

type ListDirectory = Rc<dyn Fn(String) -> LocalBoxFuture<'static, Result<ListFilesResult>>>;
type ReadFileRange = Rc<dyn Fn(String, ReadFileWindowOptions) -> LocalBoxFuture<'static, Result<ReadFileWindowResult>>>;

/// The two `DaemonApi` file reads, or UNAVAILABLE where the seam has none (a test double).
fn file_api(api: &dyn DaemonApi) -> Result<(ListDirectory, ReadFileRange)> {
    match api.optional() {
        DaemonApiOptional { list_directory: Some(list_directory), read_file_range: Some(read_file_range), .. } => Ok((list_directory, read_file_range)),
        _ => Err(tool_error("UNAVAILABLE", "File reads are not available here.")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadFileArgs {
    path: String,
    #[serde(with = "rt::serde_ext::int")]
    offset: i64,
    #[serde(with = "rt::serde_ext::int")]
    max_bytes: i64,
}

async fn run_read_file(args: ReadFileArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let (list_directory, read_file_range) = file_api(&*ctx.api)?;
    let path = target_path(&args.path, &ctx.caller)?;
    // FsTools reads byte windows, so the window is what shrinks until the result fits: each pass scales it by the room left for the
    // text, and always by at least one byte.
    let mut window = args.max_bytes;
    loop {
        let read = match read_file_range(path.clone(), ReadFileWindowOptions { offset: Some(args.offset), max_bytes: Some(window) }).await {
            Ok(read) => read,
            Err(error) if error.is::<FsDirectoryError>() => {
                let mut result = object(json!({ "kind": "directory" }));
                super::spread(&mut result, object_of(&fit_listing(list_directory(path).await?)));
                return Ok(result);
            }
            Err(error) => return Err(error),
        };
        // A window ends on a character boundary, so it can cover fewer bytes than asked: the next one starts right after the bytes it
        // consumed, never at offset + window. nextOffset says so; `consumed` is not repeated.
        let ReadFileWindowResult { path: read_path, text, size: file_size, offset, truncated, consumed } = read;
        let mut result =
            object(json!({ "kind": "file", "path": read_path, "text": text, "size": file_size, "offset": offset, "truncated": truncated }));
        if truncated {
            set(&mut result, "nextOffset", offset + consumed);
        }
        let size = result_bytes(&result);
        if size <= MAX_RESULT_BYTES || window == 1 {
            return Ok(result);
        }
        set(&mut result, "text", "");
        let overhead = result_bytes(&result);
        let scaled = (window as f64 * (MAX_RESULT_BYTES - overhead) as f64 / (size - overhead) as f64).floor() as i64;
        window = scaled.min(window - 1).max(1);
    }
}

fn read_file() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "read_file".into(),
        title: "Read a file or directory".into(),
        // A window never splits a character (fs_tools.rs): one narrower than the character at `offset` takes that character whole
        // (up to 4 bytes, past a maxBytes under 4), so paging always advances.
        description: format!("A text file as a byte window from `offset` (≤ maxBytes, whole characters; truncated: more at nextOffset), or a directory's entries (name, kind, size; ≤ {MAX_FS_ENTRIES}). Binary files are refused."),
        input: z::shape([
            ("path", z::string().min(1)),
            ("offset", z::number().int().min(0).default(0)),
            ("maxBytes", z::number().int().min(1).max(MAX_READ_BYTES).default(DEFAULT_READ_BYTES)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::FilesGit,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    // The gate classifies the path (inside a project DIRECTORY, else PERMISSION_DENIED: a file beside the projects, `<ws>/notes.txt`,
    // included, `classify_path`) and judges its project's content read.
    let scope = async |args: ReadFileArgs, ctx: ScopeContext| {
        let paths = Some(vec![target_path(&args.path, &ctx.caller)?]);
        Ok(ScopeClaim { reads: ScopeReads::Content, paths, ..Default::default() })
    };
    define_tool(
        OrquesterTool::new(spec, scope, run_read_file)
            .with_chat_note("Only inside a project; relative to this chat's directory.")
            .with_external_note("In the sandbox; relative to its root."),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([read_file()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn files_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
