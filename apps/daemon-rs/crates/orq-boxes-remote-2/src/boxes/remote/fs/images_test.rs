//! Port of apps/daemon/src/boxes/remote/fs/images.test.ts
//!
//! html_render / html_preview image inlining for a box project: images are read in the box, only from inside the project.
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, FakeBoxRegistry, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry};
use orq_agent_chat_1::agent_chat::html_render_publish::{HtmlRenderPublishError, HtmlRenderPublishErrorCode, inline_local_images, prepare_html_render};
use orq_boxes_remote_1::boxes::remote::fs::images::box_image_reader;
use rt::fs::MkdirOptions;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

const PROJECT: &str = "/ws/acme/engine";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\npng body";

struct Fixture {
    _dir: TempDir,
    windows: bool,
    connection: Rc<BoxDiskConnection>,
    registry: Rc<FakeBoxRegistry>,
}
impl Fixture {
    fn new(windows: bool) -> Self {
        let dir = temp_dir("orq-box-images-");
        let connection = box_disk_connection(BoxDiskOptions { disk: sync::realpath(dir.path()).unwrap(), windows, ..Default::default() });
        let registry = fake_box_registry(FakeBoxRegistryOptions { project_path: PROJECT.into(), connection: Some(connection.clone()), ..Default::default() });
        let fixture = Self { _dir: dir, windows, connection, registry };
        sync::mkdir(&fixture.local(&asset("")), MkdirOptions::RECURSIVE).unwrap();
        sync::write_file(&fixture.local(&asset("logo.png")), PNG).unwrap();
        sync::mkdir(&fixture.local("/etc"), MkdirOptions::RECURSIVE).unwrap();
        sync::write_file(&fixture.local("/etc/secret.png"), PNG).unwrap();
        sync::symlink(&fixture.local("/etc/secret.png"), &fixture.local(&asset("leak.png"))).unwrap();
        sync::write_file(&fixture.local(&asset("fake.png")), "TOKEN=not an image").unwrap();
        fixture
    }
    fn box_path(&self, host: &str) -> String {
        if self.windows { format!("C:\\orq{}", host.replace('/', "\\")) } else { host.to_owned() }
    }
    fn local(&self, host: &str) -> String {
        self.connection.local(&self.box_path(host))
    }
}
fn asset(name: &str) -> String {
    format!("{PROJECT}/assets/{name}")
}

/// "box images inside the project are inlined; links out, missing files and non-images are not"
#[rt::test]
async fn box_images_inside_the_project_are_inlined() {
    let f = Fixture::new(false);
    let reader = box_image_reader(Some(&*f.registry), PROJECT).unwrap().expect("a box project gets a box reader");
    let root = reader.realpath(PROJECT).await.unwrap();
    assert_eq!(root.as_deref(), Some(PROJECT));
    let html: String = ["logo.png", "leak.png", "none.png", "fake.png"].iter().map(|name| format!("<img src=\"{}\">", asset(name))).collect();
    let mut result = inline_local_images(&html, root.as_deref(), Some(&*reader)).await.unwrap();
    assert!(result.html.contains(&format!("data:image/png;base64,{}", rt::base64::encode(PNG))));
    assert_eq!(result.outside, [asset("leak.png")]);
    result.missing.sort();
    assert_eq!(result.missing, [asset("fake.png"), asset("none.png")]);
    assert!(f.connection.calls.borrow().iter().any(|call| call.method == "fs.realpath"), "resolved in the box");

    let error = prepare_html_render(&html, root.as_deref(), Some(&*reader)).await.unwrap_err();
    assert_eq!(error.downcast_ref::<HtmlRenderPublishError>().unwrap().code, HtmlRenderPublishErrorCode::ImagesOutsideProject);
}

/// "a project entry whose name starts with two dots is inside the project"
#[rt::test]
async fn a_project_entry_whose_name_starts_with_two_dots_is_inside_the_project() {
    let f = Fixture::new(false);
    let image = format!("{PROJECT}/..assets/logo.png");
    sync::mkdir(&f.local(&format!("{PROJECT}/..assets")), MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(&f.local(&image), PNG).unwrap();
    let reader = box_image_reader(Some(&*f.registry), PROJECT).unwrap().unwrap();
    let result = inline_local_images(&format!("<img src=\"{image}\">"), Some(PROJECT), Some(&*reader)).await.unwrap();
    assert!(result.missing.is_empty() && result.outside.is_empty());
}

/// "a Windows box's agent names images by box paths; they map to the project"
#[rt::test]
async fn a_windows_boxs_agent_names_images_by_box_paths() {
    let f = Fixture::new(true);
    let reader = box_image_reader(Some(&*f.registry), PROJECT).unwrap().unwrap();
    let root = reader.realpath(PROJECT).await.unwrap();
    assert_eq!(root.as_deref(), Some(PROJECT));
    let reference = f.box_path(&asset("logo.png"));
    let result = inline_local_images(&format!("<img src=\"{reference}\">"), root.as_deref(), Some(&*reader)).await.unwrap();
    assert!(result.missing.is_empty() && result.outside.is_empty());
    assert!(result.html.contains("data:image/png;base64,"));
}

/// "host projects keep the host reader; an unreachable box resolves no image"
#[rt::test]
async fn host_projects_keep_the_host_reader() {
    let f = Fixture::new(false);
    assert!(box_image_reader(Some(&*f.registry), "/ws/acme/host-project").unwrap().is_none());
    assert!(box_image_reader(None, PROJECT).unwrap().is_none());
    f.connection.set_connected(false);
    let reader = box_image_reader(Some(&*f.registry), PROJECT).unwrap().unwrap();
    let result = inline_local_images(&format!("<img src=\"{}\">", asset("logo.png")), Some(PROJECT), Some(&*reader)).await.unwrap();
    assert_eq!(result.missing, [asset("logo.png")]);
}
