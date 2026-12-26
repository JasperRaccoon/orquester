//! Port of apps/daemon/src/boxes/remote/fs/archive.ts
//!
//! Archive listing (`/api/fs/archive`) and folder zips (`/api/fs/download` of a directory) for box projects: the same tools,
//! arguments and parsers as the host (`archive.rs`, `zip.rs`), run in the box. The archive or folder never crosses the link whole: a
//! listing returns text, a zip streams out of the tool's stdout.
use orq_api_5::api_pkg::FsArchiveResponse;
use orq_boxes_1::boxes::contracts::BoxProcess;
use orq_boxes_remote_1::boxes::remote::fs::exec::BoxTools;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_root_2::zip::{ZipTool, ZipToolKind};
use rt::Result;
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
    todo!()
}

/// Start the box's zip tool writing a zip of `dir` (a contained host path) to stdout, from the folder's parent so in-zip paths start
/// at the folder. `None` when the box has no zip tool. Symlinks are stored as links, never followed (the flags of `zip.rs`), so
/// nothing outside the folder is read into the zip.
pub async fn spawn_box_dir_zip(fs: &BoxProjectFs, dir: &str) -> Result<Option<Rc<dyn BoxProcess>>> {
    todo!()
}
