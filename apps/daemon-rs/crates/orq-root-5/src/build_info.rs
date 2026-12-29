//! Port of apps/daemon/src/build-info.ts
//!
//! The version and git commit the daemon runs, read once at boot for `GET /api/info`.
//!
//! The version is the repository's root package.json. The commit comes from the checkout's git metadata, read as files (HEAD, loose
//! ref, packed-refs; a linked worktree's `.git` file and `commondir` followed) without spawning git; a tree without `.git` falls back to
//! the stamp `./deploy.sh` writes at the repository root ([`VERSION_STAMP_FILE`]). Anything unreadable is `None`.
//!
//! Also the build of the web app the daemon serves ([`read_web_build`]), which can differ from the daemon's commit: a checkout committed
//! or pulled without rebuilding its web dist.
use rt::fs::{self, sync};
use rt::json::{Map, Value, non_empty};
use rt::{Regex, path, re, str16};
use serde::{Deserialize, Serialize};

/// Written by deploy/lib/remote-update.sh: `{ "commit": "<sha>", "version": "…", "deployedAt": "…" }`.
pub const VERSION_STAMP_FILE: &str = ".orquester-version.json";

/// What the daemon runs; `None`: cannot be told.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildInfo {
    pub version: Option<String>,
    pub commit: Option<String>,
}

fn sha() -> &'static Regex {
    re!(r"^[0-9a-f]{40}([0-9a-f]{24})?$")
}

fn read_text(path: &str) -> Option<String> {
    sync::read_file_to_string(path).ok()
}

fn read_json(path: &str) -> Option<Map<String, Value>> {
    match rt::json::parse(&read_text(path)?) {
        Ok(Value::Object(record)) => Some(record),
        _ => None,
    }
}

/// A non-empty string field of a record that may be missing.
fn text_of<'r>(record: &'r Option<Map<String, Value>>, key: &str) -> Option<&'r str> {
    non_empty(record.as_ref()?.get(key)?.as_str())
}

/// The nearest directory at or above `start` whose package.json is the `orquester` workspace root.
pub fn find_repo_root(start: &str) -> Option<String> {
    let mut dir = path::resolve(&[start]);
    loop {
        if text_of(&read_json(&path::join(&[&dir, "package.json"])), "name") == Some("orquester") {
            return Some(dir);
        }
        let parent = path::dirname(&dir);
        if parent == dir {
            return None;
        }
        dir = parent;
    }
}

/// The git directory of a checkout: `.git` itself, or the one a linked worktree's `.git` file names.
pub fn git_dir_of(root: &str) -> Option<String> {
    let dot_git = path::join(&[root, ".git"]);
    if sync::stat(&dot_git).ok()?.is_directory() {
        return Some(dot_git);
    }
    let text = read_text(&dot_git).unwrap_or_default();
    let found = re!(r"^gitdir:\s*(.+?)\s*$", "m").exec(&text)?;
    let pointer = found.str(1);
    Some(if path::is_absolute(pointer) { pointer.to_owned() } else { path::resolve(&[root, pointer]) })
}

/// The repository's shared git dir (branches, packed-refs, config): a linked worktree's `commondir`, else `git_dir`.
pub fn git_common_dir_of(git_dir: &str) -> String {
    let text = read_text(&path::join(&[git_dir, "commondir"])).unwrap_or_default();
    match str16::trim(&text) {
        "" => git_dir.to_owned(),
        common if path::is_absolute(common) => common.to_owned(),
        common => path::resolve(&[git_dir, common]),
    }
}

/// The commit HEAD points at, read from the git files; `None` when it cannot be told.
pub fn read_git_commit(root: &str) -> Option<String> {
    let git_dir = git_dir_of(root)?;
    let head = read_text(&path::join(&[&git_dir, "HEAD"]))?;
    let head = non_empty(Some(str16::trim(&head)))?;
    if sha().test(head) {
        return Some(head.to_owned());
    }
    let found = re!(r"^ref:\s*(\S+)$").exec(head)?;
    let name = found.str(1);
    // A checkout may be someone else's (a marketplace, an import): its HEAD never leads out of the git dir.
    if name.contains("..") {
        return None;
    }
    // A linked worktree keeps its own HEAD; branches live in the main repository's git dir.
    let common = git_common_dir_of(&git_dir);
    let dirs = if common == git_dir { vec![git_dir] } else { vec![git_dir, common] };
    for dir in dirs {
        if let Some(loose) = read_text(&path::join(&[&dir, name])) {
            let loose = str16::trim(&loose);
            if sha().test(loose) {
                return Some(loose.to_owned());
            }
        }
        for line in read_text(&path::join(&[&dir, "packed-refs"])).unwrap_or_default().split('\n') {
            let mut words = str16::trim(line).split(' ');
            if let (Some(commit), Some(packed)) = (words.next(), words.next())
                && packed == name
                && sha().test(commit)
            {
                return Some(commit.to_owned());
            }
        }
    }
    None
}

/// The version and commit of the checkout at `root` (git first, then the deploy's stamp).
pub fn read_build_info(root: Option<&str>) -> BuildInfo {
    let Some(root) = root else {
        return BuildInfo::default();
    };
    let package = read_json(&path::join(&[root, "package.json"]));
    let stamp = read_json(&path::join(&[root, VERSION_STAMP_FILE]));
    let stamp_commit = text_of(&stamp, "commit").filter(|commit| sha().test(commit));
    let version = text_of(&package, "version").or_else(|| text_of(&stamp, "version"));
    BuildInfo { version: version.map(str::to_owned), commit: read_git_commit(root).or_else(|| stamp_commit.map(str::to_owned)) }
}

/// The root of the checkout this daemon runs from (looked for upwards from its shipped `assets`, TS: from this module); `None` outside
/// one.
pub fn daemon_repo_root() -> Option<String> {
    find_repo_root(&rt::assets::path(""))
}

/// The running daemon's build info, from the checkout it runs from.
pub fn daemon_build_info() -> BuildInfo {
    read_build_info(daemon_repo_root().as_deref())
}

/// Written by the web build (`packages/ui/vite/build-id.ts`, keep the name in step): the page's own build id.
pub const WEB_BUILD_ID_FILE: &str = "build-id";

/// The build of the web app in `web_dir` (its `build-id`), or `None` when there is none or it is not a short commit. Read per call, not
/// cached: a dev checkout rebuilds its dist under a running daemon.
pub async fn read_web_build(web_dir: &str) -> Option<String> {
    let text = fs::read_file_to_string(&path::join(&[web_dir, WEB_BUILD_ID_FILE])).await.ok()?;
    let build = str16::trim(&text);
    re!(r"^[0-9a-f]{4,40}$").test(build).then(|| build.to_owned())
}

#[cfg(test)]
#[path = "build_info_test.rs"]
mod build_info_test;
