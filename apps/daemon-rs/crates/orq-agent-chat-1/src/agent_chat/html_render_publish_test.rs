//! Port of apps/daemon/src/agent-chat/html-render-publish.test.ts
//!
//! Publishing an agent page. Image cases derived from T3 Code (MIT):
//! `apps/server/src/htmlRender/HtmlRender.test.ts`.
use super::*;
use rt::abort::AbortController;
use rt::testing::{TempDir, temp_dir};
use std::cell::RefCell;

const PAGE_ID: &str = "t1-0f8fad5b-d9cb-469f-a165-70867728950e-html";
const PNG: [u8; 15] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 1, 2, 3];

struct Stored {
    file_name: String,
    html: String,
}

struct Fixture {
    root: TempDir,
    project: String,
    outside: String,
    has_project: bool,
    stored: RefCell<Vec<Stored>>,
    store: rt::Result<&'static str>,
}
async fn fixture() -> Fixture {
    let root = temp_dir("orq-publish-");
    let (project, outside) = (root.join("project"), root.join("outside"));
    fs::mkdir(&project, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::mkdir(&outside, fs::MkdirOptions::RECURSIVE).await.unwrap();
    Fixture { root, project, outside, has_project: true, stored: RefCell::default(), store: Ok(PAGE_ID) }
}
#[async_trait(?Send)]
impl HtmlRenderPublishDeps for Fixture {
    async fn store_attachment(&self, _thread_id: &str, file_name: &str, bytes: Bytes) -> rt::Result<String> {
        let id = self.store.clone()?;
        self.stored.borrow_mut().push(Stored { file_name: file_name.into(), html: rt::buffer::to_utf8(&bytes) });
        Ok(id.into())
    }
    async fn sandbox_root(&self, _thread_id: &str) -> rt::Result<Option<String>> {
        Ok(self.has_project.then(|| self.project.clone()))
    }
}
impl Fixture {
    async fn publish(&self, html: impl Into<String>) -> rt::Result<HtmlRenderReference> {
        publish_html_render(self, page(html, 200.0)).await
    }
}

fn page(html: impl Into<String>, height: f64) -> PublishHtmlRenderInput {
    PublishHtmlRenderInput { thread_id: "t1".into(), html: html.into(), title: "T".into(), height, ..Default::default() }
}
#[track_caller]
fn refused(result: rt::Result<HtmlRenderReference>, code: HtmlRenderPublishErrorCode) -> String {
    let error = result.expect_err("a refusal");
    assert_eq!(error.downcast_ref::<HtmlRenderPublishError>().map(|error| error.code), Some(code), "{error}");
    error.message().to_owned()
}
async fn sized_image(path: &str, size: i64) {
    fs::write_file(path, PNG).await.unwrap();
    fs::truncate(path, size).await.unwrap();
}

/// publish stores the page with the bootstrap and answers the reference
#[rt::test]
async fn publish_stores_the_page_with_the_bootstrap_and_answers_the_reference() {
    let deps = fixture().await;
    let heights = vec![(320, 400), (728, 280)];
    let measured = heights.clone();
    let measure: HtmlRenderMeasure = Rc::new(move |_| Box::pin(std::future::ready(Ok(Some(measured.clone())))));
    let input = PublishHtmlRenderInput { title: "  Quarterly chart  ".into(), measure: Some(measure), ..page("<h1>Hi</h1>", 5000.0) };
    let reference = publish_html_render(&deps, input).await.unwrap();
    assert_eq!(
        reference,
        HtmlRenderReference { attachment_id: PAGE_ID.into(), title: "Quarterly chart".into(), height: 2000, heights: Some(heights) }
    );
    let stored = deps.stored.borrow();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].file_name, "Quarterly chart.html");
    assert!(stored[0].html.contains("<style id=\"orq-theme\">"));
    assert!(stored[0].html.ends_with("<h1>Hi</h1>"));
}

/// measure runs on the prepared page; a throw publishes without
#[rt::test]
async fn measure_runs_on_the_prepared_page_and_a_throw_publishes_without() {
    let deps = fixture().await;
    let measured = Rc::new(RefCell::new(String::new()));
    let seen = measured.clone();
    let measure: HtmlRenderMeasure = Rc::new(move |html| {
        *seen.borrow_mut() = html;
        Box::pin(async { Ok(Some(vec![(728, 222)])) })
    });
    let with_heights = publish_html_render(&deps, PublishHtmlRenderInput { measure: Some(measure), ..page("<p>x</p>", 300.0) }).await.unwrap();
    assert!(measured.borrow().contains("<style id=\"orq-theme\">"));
    assert_eq!(with_heights.heights, Some(vec![(728, 222)]));
    let measure: HtmlRenderMeasure = Rc::new(|_| Box::pin(async { Err(rt::Error::new("no browser")) }));
    let without = publish_html_render(&deps, PublishHtmlRenderInput { measure: Some(measure), ..page("<p>x</p>", 300.0) }).await.unwrap();
    assert_eq!(without.heights, None);
}

/// a call cancelled while its page was measured stores nothing
#[rt::test]
async fn a_call_cancelled_while_its_page_was_measured_stores_nothing() {
    let deps = fixture().await;
    let controller = Rc::new(AbortController::new());
    let signal = Some(controller.signal());
    let measure: HtmlRenderMeasure = Rc::new(move |_| {
        let controller = controller.clone();
        Box::pin(async move {
            controller.abort();
            Ok(None)
        })
    });
    let result = publish_html_render(&deps, PublishHtmlRenderInput { signal, measure: Some(measure), ..page("<p>x</p>", 300.0) }).await;
    refused(result, HtmlRenderPublishErrorCode::Cancelled);
    assert_eq!(deps.stored.borrow().len(), 0);
}

/// a local image inside the project is inlined as a data URI
#[rt::test]
async fn a_local_image_inside_the_project_is_inlined_as_a_data_uri() {
    let deps = fixture().await;
    let image = path::join(&[&deps.project, "chart.png"]);
    fs::write_file(&image, PNG).await.unwrap();
    deps.publish(format!("<img src=\"{image}\"><div style=\"background:url({image})\"></div>")).await.unwrap();
    let stored = deps.stored.borrow();
    let html = &stored[0].html;
    assert!(!html.contains(&image), "no local path is left in the page");
    assert_eq!(html.matches(&format!("data:image/png;base64,{}", rt::base64::encode(PNG))).count(), 2);
}

/// an entry of the project whose name starts with two dots is inside it
#[rt::test]
async fn an_entry_of_the_project_whose_name_starts_with_two_dots_is_inside_it() {
    let deps = fixture().await;
    let dir = path::join(&[&deps.project, "..assets"]);
    fs::mkdir(&dir, fs::MkdirOptions::RECURSIVE).await.unwrap();
    let image = path::join(&[&dir, "chart.png"]);
    fs::write_file(&image, PNG).await.unwrap();
    deps.publish(format!("<img src=\"{image}\">")).await.unwrap();
    assert!(deps.stored.borrow()[0].html.contains("data:image/png;base64,"));
}

/// an image outside the project is refused, symlinked in or not
#[rt::test]
async fn an_image_outside_the_project_is_refused_symlinked_in_or_not() {
    let mut deps = fixture().await;
    let secret = path::join(&[&deps.outside, "secret.png"]);
    fs::write_file(&secret, PNG).await.unwrap();
    let link = path::join(&[&deps.project, "linked.png"]);
    fs::symlink(&secret, &link).await.unwrap();
    for path in [&secret, &link] {
        refused(deps.publish(format!("<img src=\"{path}\">")).await, HtmlRenderPublishErrorCode::ImagesOutsideProject);
    }
    // And a thread with no project inlines nothing at all.
    let inside = path::join(&[&deps.project, "inside.png"]);
    fs::write_file(&inside, PNG).await.unwrap();
    deps.has_project = false;
    refused(deps.publish(format!("<img src=\"{inside}\">")).await, HtmlRenderPublishErrorCode::ImagesOutsideProject);
    assert_eq!(deps.stored.borrow().len(), 0, "a refusal stores nothing");
}

/// a missing image, or a file that is not an image whatever its name, is refused
#[rt::test]
async fn a_missing_image_or_a_file_that_is_not_an_image_is_refused() {
    let deps = fixture().await;
    let fake = path::join(&[&deps.project, "fake.png"]);
    fs::write_file(&fake, "API_KEY=hunter2\n").await.unwrap();
    for path in [path::join(&[&deps.project, "missing.png"]), fake] {
        let message = refused(deps.publish(format!("<img src='{path}'>")).await, HtmlRenderPublishErrorCode::ImagesNotFound);
        assert!(message.contains(&path), "{path}");
    }
}

/// an image over 10 MiB is refused
#[rt::test]
async fn an_image_over_10_mib_is_refused() {
    let deps = fixture().await;
    let big = path::join(&[&deps.project, "big.png"]);
    sized_image(&big, 10 * 1024 * 1024 + 1).await;
    refused(deps.publish(format!("<img src=\"{big}\">")).await, HtmlRenderPublishErrorCode::ImageTooLarge);
}

/// a page over 25 MiB once its images are inlined is refused
#[rt::test]
async fn a_page_over_25_mib_once_its_images_are_inlined_is_refused() {
    let deps = fixture().await;
    let image = path::join(&[&deps.project, "chart.png"]);
    sized_image(&image, 7 * 1024 * 1024).await;
    refused(deps.publish(format!("<img src=\"{image}\">").repeat(3)).await, HtmlRenderPublishErrorCode::PageTooLarge);
}

/// an empty or oversized page, or a store failure, is refused with a code
#[rt::test]
async fn an_empty_or_oversized_page_or_a_store_failure_is_refused_with_a_code() {
    let mut deps = fixture().await;
    refused(deps.publish("   ").await, HtmlRenderPublishErrorCode::InvalidInput);
    refused(deps.publish("x".repeat(512_001)).await, HtmlRenderPublishErrorCode::InvalidInput);
    deps.store = Err(rt::Error::new("host down"));
    assert!(refused(deps.publish("<p>x</p>").await, HtmlRenderPublishErrorCode::StoreFailed).contains("host down"));
    deps.store = Ok("t1-0f8fad5b-d9cb-469f-a165-70867728950e-bin");
    refused(deps.publish("<p>x</p>").await, HtmlRenderPublishErrorCode::StoreFailed);
}

/// image sniffing reads magic bytes and SVG roots, not names
#[rt::test]
async fn image_sniffing_reads_magic_bytes_and_svg_roots_not_names() {
    let deps = fixture().await;
    let file = path::join(&[&deps.project, "renamed.svg"]);
    let html = format!("<img src=\"{file}\">");
    for bytes in ["GIF89a", "<?xml version=\"1.0\"?><!-- c --><svg xmlns=\"x\"></svg>"] {
        fs::write_file(&file, bytes).await.unwrap();
        deps.publish(&html).await.unwrap();
    }
    assert_eq!(deps.stored.borrow().len(), 2);
    for bytes in ["<html><svg></svg></html>", "plain text"] {
        fs::write_file(&file, bytes).await.unwrap();
        refused(deps.publish(&html).await, HtmlRenderPublishErrorCode::ImagesNotFound);
    }
    assert_eq!(deps.stored.borrow().len(), 2, "renamed nonimages never reach the store");
}

/// an image path swapped for a symlink after its realpath was checked cannot be read
#[rt::test]
async fn an_image_path_swapped_for_a_symlink_after_its_realpath_was_checked_cannot_be_read() {
    // `open_inside_root` is what runs after the realpath check: hand it the paths a swap would leave behind and it must refuse
    // every one of them.
    let Fixture { project, outside, root: _root, .. } = fixture().await;
    let inside = path::join(&[&project, "ok.png"]);
    fs::write_file(&inside, PNG).await.unwrap();
    let secret = path::join(&[&outside, "secret.png"]);
    fs::write_file(&secret, PNG).await.unwrap();
    let ok = open_inside_root(&inside, &project).await.expect("a real file inside the project opens");
    ok.close().await.unwrap();
    // The last component swapped for a symlink out of the project.
    let swapped_file = path::join(&[&project, "swapped.png"]);
    fs::symlink(&secret, &swapped_file).await.unwrap();
    assert!(open_inside_root(&swapped_file, &project).await.is_none());
    // A directory on the way swapped for a symlink out of the project.
    let swapped_dir = path::join(&[&project, "assets"]);
    fs::symlink(&outside, &swapped_dir).await.unwrap();
    assert!(open_inside_root(&path::join(&[&swapped_dir, "secret.png"]), &project).await.is_none());
    // Plainly outside.
    assert!(open_inside_root(&secret, &project).await.is_none());
}

/// a FIFO in an image's place never blocks the open: refused at once, not waited on
#[rt::test]
async fn a_fifo_in_an_images_place_never_blocks_the_open() {
    let project = temp_dir("orq-html-fifo-");
    let fifo = project.join("chart.png");
    rt::process::exec_file_sync("mkfifo", &[&fifo], Default::default()).unwrap();
    // Without O_NONBLOCK the open waits for a writer forever (and holds a pool thread).
    assert!(open_inside_root(&fifo, project.path()).await.is_none(), "not a regular file");
}

// What TS leaves uncovered: which references count as local images, and how far the SVG sniffing reads.

#[test]
fn only_whole_quoted_absolute_paths_and_unquoted_urls_are_local_images() {
    let found = |html: &str| find_local_images(html).into_iter().map(|image| image.path.to_owned()).collect::<Vec<_>>();
    let table: [(&str, &[&str]); 6] = [
        ("😀<img src=\"/a/😀 b.PNG\">", &["/a/😀 b.PNG"]),
        ("'/it\"s.jpg' `/x.svg`", &["/it\"s.jpg", "/x.svg"]),
        ("\"//cdn/x.png\" \"rel/x.png\" \"https://h/x.png\"", &[]),
        ("URL( C:/a.gif ) url(/a b.png) url(/a.webp)", &["C:/a.gif", "/a.webp"]),
        (r#""C:\\a\\b.ico""#, &[r"C:\\a\\b.ico"]),
        ("\"/a\n.png\" \"/a.png?x\" \"/a.png.bmp\"", &["/a.png.bmp"]),
    ];
    for (html, paths) in table {
        assert_eq!(found(html), paths, "{html}");
    }
    assert_eq!(file_path_for(r"C:\\a\\b.ico"), r"C:\a\b.ico");
    assert_eq!(file_path_for(r"/a\\b.ico"), r"/a\\b.ico");
    // The 2048 between the root and the extension are UTF-16 units.
    let long = |emoji: usize| format!("\"/{}.png\"", "😀".repeat(emoji));
    assert_eq!((found(&long(1024)).len(), found(&long(1025)).len()), (1, 0));
}

#[test]
fn an_svg_root_is_found_past_prologs_and_never_inside_quoted_text() {
    let doctype = r#"<!DOCTYPE svg PUBLIC "a > b" 'c' [ <!-- " > --> <?p ' > ?> <!ENTITY e "]>"> ]>"#;
    for (text, svg) in [
        ("\u{feff} \n<svg>", true),
        ("<svg/>", true),
        (&*format!("<?xml version='1.0'?>{doctype}<!-- <html> --><svg\nxmlns='x'>"), true),
        (&*format!("{doctype}<html>"), false),
        ("<!DOCTYPE svg [ <svg>", false),
        ("<!DOCTYPE svg \"><svg>", false),
        ("<!-- <svg>", false),
        ("<SVG>", false),
        ("<svgx>", false),
        ("<svg", false),
        ("é<svg>", false),
        ("", false),
    ] {
        assert_eq!(has_svg_root(text), svg, "{text}");
    }
}
