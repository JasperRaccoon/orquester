//! Port of apps/daemon/src/agent-profile/import/scan.ts
//!
//! Agent profile imports: finding the skills and commands in a cloned or extracted tree (spec §6). The walk never follows a symlink
//! (`lstat` and `Dirent` types only):
//!
//! - every directory up to [`SCAN_MAX_DEPTH`] levels below the root (skipping `.git`, `node_modules`, `__MACOSX`) that holds a
//!   `SKILL.md` is a skill; the walk does not descend into it. Its name is the frontmatter `name` when that is a valid skill name, else
//!   the directory's name made into one (the root's own name is `root_name`);
//! - every `.md` file directly in a directory named `commands`, or one folder below it (`commands/git/pr.md` → `git/pr`), is a command;
//! - a candidate holding a symlink anywhere (its `SKILL.md`, a file or a folder inside the skill, a command file) is skipped with a
//!   note, as is one whose frontmatter does not parse or whose name cannot be made valid.
use orq_api_5::api_pkg::ProfileDocumentKind;

/// Directory levels below the scan root a skill or `commands` folder may sit at.
const SCAN_MAX_DEPTH: usize = 6;
/// Largest `SKILL.md` or command file read.
const SCAN_MAX_FILE_BYTES: i64 = 1024 * 1024;
/// Most candidates one scan offers.
const SCAN_MAX_CANDIDATES: usize = 500;
/// Most "skipped symlink" notes listed one by one.
const MAX_SYMLINK_NOTES: usize = 10;

const SKIP_DIRS: &[&str] = &[".git", "node_modules", "__MACOSX"];

/// One skill or command a scan found.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ScannedImportCandidate {
    /// The path relative to the scan root (`.` for the root itself).
    pub r#ref: String,
    pub kind: ProfileDocumentKind,
    /// A valid skill name / command path (`git/pr`).
    pub name: String,
    pub description: Option<String>,
    /// Absolute: the skill's directory or the command's file.
    pub path: String,
}

/// What [`scan_import_tree`] returns.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ImportScan {
    pub candidates: Vec<ScannedImportCandidate>,
    pub notes: Vec<String>,
}

/// `raw` as a skill name: lowercase, every run of other characters one `-`, trimmed to 64; `None` when nothing is left.
pub fn to_skill_name(raw: &str) -> Option<String> {
    todo!()
}

/// The candidates under `root` (a directory the caller owns and has checked holds no link above it). `root_name` names a skill found at
/// the root itself.
pub async fn scan_import_tree(root: &str, root_name: &str) -> rt::Result<ImportScan> {
    todo!()
}
