//! Port of apps/daemon/src/boxes/remote/fs/archive.ts
//!
//! Archive listing (`/api/fs/archive`) and folder zips (`/api/fs/download` of a directory) for box projects: the same tools,
//! arguments and parsers as the host (`archive.rs`, `zip.rs`), run in the box. The archive or folder never crosses the link whole: a
//! listing returns text, a zip streams out of the tool's stdout.
use orq_api_5::api_pkg::FsArchiveResponse;
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxProcess};
use orq_boxes_remote_1::boxes::remote::fs::exec::{BoxCommandOptions, BoxTools, box_tools, run_box_command};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_root_2::archive::{MAX_ENTRIES, TOOL_TIMEOUT_MS, parse_bsdtar, parse7z};
use orq_root_2::zip::{ZipTool, ZipToolKind, zip_argv};
use rt::path::posix;
use rt::{Result, buffer, str16};
use std::rc::Rc;

rt::string_enum! {
    /// Which archive tool: its arguments and output format.
    pub enum BoxArchiveToolKind { SevenZ = "7z", Bsdtar = "bsdtar" }
}

/// An archive tool of a box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxArchiveTool {
    pub bin: String,
    pub kind: BoxArchiveToolKind,
}

/// The archive tool a box has, in the host's order of preference (7-Zip, then bsdtar).
pub fn archive_tool_of(tools: &BoxTools) -> Option<BoxArchiveTool> {
    let of = |bin: &Option<String>, kind| bin.clone().filter(|bin| !bin.is_empty()).map(|bin| BoxArchiveTool { bin, kind });
    of(&tools.seven_zip, BoxArchiveToolKind::SevenZ).or_else(|| of(&tools.bsdtar, BoxArchiveToolKind::Bsdtar))
}

/// The zip-writing tool a box has, in the host's order of preference (bsdtar, zip, 7-Zip).
pub fn zip_tool_of(tools: &BoxTools) -> Option<ZipTool> {
    let of = |bin: &Option<String>, kind| bin.clone().filter(|bin| !bin.is_empty()).map(|bin| ZipTool { bin, kind });
    of(&tools.bsdtar, ZipToolKind::Bsdtar)
        .or_else(|| tools.zip.then(|| ZipTool { bin: "zip".into(), kind: ZipToolKind::Zip }))
        .or_else(|| of(&tools.seven_zip, ZipToolKind::SevenZ))
}

/// `list_archive_entries` for a file in a box project (`path`: its contained host path). Fails when the box's tools cannot be probed;
/// a tool that fails is a `supported: false` answer.
pub async fn list_box_archive_entries(fs: &BoxProjectFs, path: &str) -> Result<FsArchiveResponse> {
    let unsupported = |tool: Option<&str>, reason: String| FsArchiveResponse { tool: tool.map(str::to_owned), reason: Some(reason), ..Default::default() };
    let Some(BoxArchiveTool { bin, kind }) = archive_tool_of(&box_tools(fs).await?) else {
        return Ok(unsupported(None, "No archive tool (7z/bsdtar) in the project's box.".to_owned()));
    };
    let box_path = fs.to_box(path)?;
    let args = match kind {
        BoxArchiveToolKind::SevenZ => vec!["l", "-slt", "-p", "--", &box_path],
        BoxArchiveToolKind::Bsdtar => vec!["-tvf", &box_path],
    };
    let options = BoxCommandOptions {
        command: bin.clone(),
        args: args.into_iter().map(str::to_owned).collect(),
        timeout_ms: Some(TOOL_TIMEOUT_MS),
        max_stdout_bytes: Some(32 * 1024 * 1024),
        ..Default::default()
    };
    let run = match run_box_command(fs, options).await {
        Ok(run) => run,
        Err(error) => return Ok(unsupported(Some(&bin), error.message().split('\n').next().unwrap_or_default().to_owned())),
    };
    if run.code != Some(0) {
        let said = rt::re!(r"\r?\n").split(str16::trim(&run.stderr)).first().map(|line| (*line).to_owned()).filter(|line| !line.is_empty());
        let reason = match said {
            _ if run.timed_out => format!("{bin} timed out."),
            _ if run.overflow => format!("{bin} listed more than 32 MB."),
            Some(said) => said,
            None => format!("{bin} exited with code {}.", run.code.map_or_else(|| "null".to_owned(), |code| code.to_string())),
        };
        return Ok(unsupported(Some(&bin), reason));
    }
    let stdout = buffer::to_utf8(&run.stdout);
    let mut entries = match kind {
        BoxArchiveToolKind::SevenZ => parse7z(&stdout),
        BoxArchiveToolKind::Bsdtar => parse_bsdtar(&stdout),
    };
    let truncated = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    Ok(FsArchiveResponse { supported: true, entries, truncated, tool: Some(bin), reason: None })
}

/// Start the box's zip tool writing a zip of `dir` (a contained host path) to stdout, from the folder's parent so in-zip paths start
/// at the folder. `None` when the box has no zip tool. Symlinks are stored as links, never followed (the flags of `zip.rs`), so
/// nothing outside the folder is read into the zip.
pub async fn spawn_box_dir_zip(fs: &BoxProjectFs, dir: &str) -> Result<Option<Rc<dyn BoxProcess>>> {
    let Some(tool) = zip_tool_of(&box_tools(fs).await?) else { return Ok(None) };
    let args = zip_argv(tool.kind, &posix::basename(dir));
    let proc = fs.exec(BoxExecOptions { command: tool.bin, args, cwd: Some(posix::dirname(dir)), ..Default::default() })?;
    proc.stdin().end();
    Ok(Some(proc))
}
