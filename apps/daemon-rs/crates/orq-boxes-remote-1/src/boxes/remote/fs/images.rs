//! Port of apps/daemon/src/boxes/remote/fs/images.ts
//!
//! Local image inlining for `html_render` / `html_preview` when the thread's project lives in a box: the agent's page
//! names images by the paths it sees in the box, so they are realpath'd, checked and read there, with the guarantees of the host
//! reader (`html_render_publish.rs`): only a regular file whose realpath is inside the project, at most limit + 1 bytes, and proven
//! afterwards to still be that file inside the project (the box reads by path, so a swap is caught after the read instead of by
//! O_NOFOLLOW).
use super::errors::BoxFsUnavailableError;
use super::project_fs::{
    BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsLocation, ProjectFsStat, ProjectFsStatOptions, locate_project_fs,
};
use async_trait::async_trait;
use orq_agent_chat_1::agent_chat::html_render_publish::{LocalImageReader, LocalImageStat};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use rt::Result;
use rt::path::posix;
use rt::stream::Bytes;
use std::rc::Rc;

fn is_inside(root: &str, child: &str) -> bool {
    let relative = posix::relative(root, child);
    relative.is_empty() || (relative != ".." && !relative.starts_with("../") && !posix::is_absolute(&relative))
}

fn same_file(a: Option<&ProjectFsStat>, b: &ProjectFsStat) -> bool {
    let Some(a) = a.filter(|a| a.kind == ProjectFsEntryKind::File) else { return false };
    match (&a.identity, &b.identity) {
        (Some(a), Some(b)) => a == b,
        _ => a.size == b.size && a.mtime_ms == b.mtime_ms,
    }
}

/// A box can't be reached: no image resolves (the page reports them as unreadable).
struct Unreachable;
#[async_trait(?Send)]
impl LocalImageReader for Unreachable {
    async fn realpath(&self, _path: &str) -> Result<Option<String>> {
        Ok(None)
    }
    async fn stat(&self, _real: &str) -> Result<Option<LocalImageStat>> {
        Ok(None)
    }
    async fn read_inside(&self, _real: &str, _root: &str, _limit: i64) -> Result<Option<Bytes>> {
        Ok(None)
    }
}

struct BoxImageReader(BoxProjectFs);
impl BoxImageReader {
    /// A Windows box's agent writes `C:\orq\…` paths; everything else is already a host path.
    fn host_path_of(&self, path: &str) -> Option<String> {
        if let [drive, b':', b'\\' | b'/', ..] = path.as_bytes()
            && drive.is_ascii_alphabetic()
        {
            return self.0.paths.to_host(path);
        }
        Some(path.to_owned())
    }
    async fn read_checked(&self, real: &str, root: &str, limit: i64) -> Result<Option<Bytes>> {
        let fs = &self.0;
        let Some(before) = fs.stat(real, ProjectFsStatOptions::LSTAT).await?.filter(|before| before.kind == ProjectFsEntryKind::File) else {
            return Ok(None);
        };
        let bytes = fs.read(real, ProjectFsBoundedReadOptions::new(limit + 1)).await?;
        let again = fs.realpath(real).await?;
        let after = fs.stat(real, ProjectFsStatOptions::LSTAT).await?;
        Ok((again == real && is_inside(root, &again) && same_file(after.as_ref(), &before)).then_some(bytes))
    }
}
#[async_trait(?Send)]
impl LocalImageReader for BoxImageReader {
    async fn realpath(&self, path: &str) -> Result<Option<String>> {
        match self.host_path_of(path) {
            Some(host) => Ok(self.0.realpath(&host).await.ok()),
            None => Ok(None),
        }
    }
    async fn stat(&self, real: &str) -> Result<Option<LocalImageStat>> {
        let found = self.0.stat(real, ProjectFsStatOptions::default()).await.ok().flatten();
        Ok(found.map(|found| LocalImageStat { is_file: found.kind == ProjectFsEntryKind::File, size: found.size }))
    }
    async fn read_inside(&self, real: &str, root: &str, limit: i64) -> Result<Option<Bytes>> {
        Ok(self.read_checked(real, root, limit).await.unwrap_or(None))
    }
}

/// The reader over one box project's files.
pub fn box_local_image_reader(fs: BoxProjectFs) -> Rc<dyn LocalImageReader> {
    Rc::new(BoxImageReader(fs))
}

/// The reader for a project dir in a box, or `None` for a host project (the host's own reader applies). A box that can't be reached
/// gets a reader no image resolves in.
pub fn box_image_reader(registry: Option<&dyn BoxRegistry>, project_dir: &str) -> Result<Option<Rc<dyn LocalImageReader>>> {
    match locate_project_fs(registry, project_dir) {
        Ok(ProjectFsLocation::Box { fs, .. }) => Ok(Some(box_local_image_reader(fs))),
        Ok(ProjectFsLocation::Host) => Ok(None),
        Err(error) if error.is::<BoxFsUnavailableError>() => Ok(Some(Rc::new(Unreachable))),
        Err(error) => Err(error),
    }
}
