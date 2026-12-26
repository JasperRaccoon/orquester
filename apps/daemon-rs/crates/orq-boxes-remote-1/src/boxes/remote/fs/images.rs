//! Port of apps/daemon/src/boxes/remote/fs/images.ts
//!
//! Local image inlining for `html_render` / `html_preview` when the thread's project lives in a box (spec §8.9): the agent's page
//! names images by the paths it sees in the box, so they are realpath'd, checked and read there, with the guarantees of the host
//! reader (`html_render_publish.rs`): only a regular file whose realpath is inside the project, at most limit + 1 bytes, and proven
//! afterwards to still be that file inside the project (the box reads by path, so a swap is caught after the read instead of by
//! O_NOFOLLOW).
use super::project_fs::BoxProjectFs;
use orq_agent_chat_1::agent_chat::html_render_publish::LocalImageReader;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use rt::Result;
use std::rc::Rc;

/// The reader over one box project's files.
pub fn box_local_image_reader(fs: BoxProjectFs) -> Rc<dyn LocalImageReader> {
    todo!()
}

/// The reader for a project dir in a box, or `None` for a host project (the host's own reader applies). A box that can't be reached
/// gets a reader no image resolves in.
pub fn box_image_reader(registry: Option<&dyn BoxRegistry>, project_dir: &str) -> Result<Option<Rc<dyn LocalImageReader>>> {
    todo!()
}
