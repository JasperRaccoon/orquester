//! Port of apps/daemon/src/agent-chat/service.ts
//!
//! Chat attachments and agent pages: the counted upload to the host, `html_render` and `html_preview` over it, the read-back path.
use super::{AgentChatService, UploadAttachmentQuery};
use async_trait::async_trait;
use orq_agent_chat_1::agent_chat::html_render_publish::{
    HtmlRenderMeasure, HtmlRenderPublishDeps, LocalImageReader, PublishHtmlRenderInput, publish_html_render,
};
use orq_agent_chat_2::agent_chat::host_client::{HostBody, HostJsonInit, HostOpenInit};
use orq_agent_host_index_1::agent_host::server::extra_routes::agent_host_extra_routes;
use orq_api_5::api_pkg::MAX_UPLOAD_BYTES;
use orq_api_agent_chat_13::api_pkg::agent_chat::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{HtmlPreviewRequest, UploadAttachmentResponse};
use orq_html_preview_1::html_preview::browser::{HtmlPreviewError, HtmlPreviewErrorCode};
use orq_html_preview_1::html_preview::{HtmlPreview, HtmlPreviewInput, measure_html_page, preview_html_page};
use orq_root_5::upload_stream::{UploadTooLargeError, is_upload_too_large};
use rt::json::{self, Value};
use rt::stream::{Bytes, Readable, Transform, TransformOptions};
use rt::url::UrlSearchParams;
use rt::{Error, Result, str16};
use std::cell::Cell;
use std::rc::Rc;

/// Pass a body through, counting bytes, and fail the counted stream with an [`UploadTooLargeError`] past `limit`: a chunked request carries no
/// `Content-Length` for the route's declared-length check to refuse.
///
/// `pipe` carries data, never errors. A body that fails mid-read (the file stream the MCP sends for a `{path}` attachment hitting EIO, or a file truncated
/// or unlinked under it) is forwarded: it fails the counted stream, and the host client turns that into a failed upload.
///
/// The source is never destroyed: past the cap it is only unpiped and paused, and its owner ends it (the route with its 413 and `Connection: close`, the
/// MCP seam by destroying the file stream it opened). So this is `pipe` plus that one forwarded error, not a pipeline, which destroys every stream in its
/// chain on the first failure.
fn counting_limit(source: &Readable, limit: i64) -> Transform {
    let seen = Cell::new(0_i64);
    let counted = Transform::new(TransformOptions::new().transform(move |_, chunk, callback| {
        seen.set(seen.get() + chunk.len() as i64);
        if seen.get() > limit { callback.err(UploadTooLargeError::new().into()) } else { callback.push(chunk) }
    }));
    let failed = counted.clone();
    source.on_error(move |error| {
        failed.destroy_with(error.clone());
    });
    source.pipe(&counted)
}

impl AgentChatService {
    /// A chat attachment. The bytes are streamed straight through to the host, which claims the file into the thread's attachment namespace
    /// and answers the `AttachmentRef`: the host, not the daemon, mints the id and re-checks the bounds against the file it stat'd, and its
    /// thread-delete cascade is what cleans the file up. Answers the host's status and JSON body (`null` when it is not JSON).
    ///
    /// The daemon deliberately does not write into the thread directory itself: that directory is the host's, and a file the host never claimed could
    /// not be resolved by `GET …/attachments/:id` when an adapter goes looking for it.
    ///
    /// `body` is never destroyed here: the caller owns it. Fails with an `UploadTooLargeError` past `MAX_UPLOAD_BYTES`, or a `HostUnavailableError`.
    pub async fn upload_attachment(&self, session_id: &str, query: UploadAttachmentQuery, body: Readable) -> Result<UploadAttachmentResponse> {
        let mut params = UrlSearchParams::new();
        for (key, value) in [("name", query.name), ("type", query.r#type)] {
            if let Some(value) = value.filter(|value| !value.is_empty()) {
                params.set(key, &value);
            }
        }
        let suffix = params.to_string();
        let route = agent_host_extra_routes::put_attachment(session_id);
        let path = if suffix.is_empty() { route } else { format!("{route}?{suffix}") };
        // The cap is enforced TWICE: the route already refused a declared `Content-Length` above it, and this counts what actually arrives: a chunked
        // upload with no `Content-Length` would otherwise stream unbounded straight through to the host.
        let counted = counting_limit(&body, MAX_UPLOAD_BYTES);
        let init = HostOpenInit {
            body: Some(HostBody::Stream(counted.as_readable().clone())),
            headers: [("content-type".to_owned(), "application/octet-stream".to_owned())].into(),
            timeout_ms: Some(0),
            signal: None,
        };
        let stream = match self.client.open("POST", &path, init).await {
            Ok(stream) => stream,
            Err(error) => {
                // `open` can refuse before it ever listened on the body (no host token yet). Retire the counted stream, or a body that fails later (the
                // refused request aborting) is forwarded into a stream nobody listens to.
                counted.destroy();
                // The host client reports every failed request as HOST_UNAVAILABLE and keeps what failed it as `cause`. The cap is the one failure that is
                // the caller's, not the host's: hand it on typed, so the upload route and the MCP seam both answer 413 UPLOAD_TOO_LARGE, not 503.
                return Err(if is_upload_too_large(&error) { UploadTooLargeError::new().into() } else { error });
            }
        };
        let raw = stream.body.collect_text().await?;
        // The host can refuse while the body is still arriving: an empty `name`, a 401, a malformed thread id, a staging mkdir/open failure. Nothing else
        // ever ends this request then, so one daemon-host socket pair would stay open until the host restarts. Tear it down, and leave the source to its
        // owner as ever. A success, or a refusal that came after the whole body was sent, is left exactly as it was.
        if stream.status >= 400 && !counted.readable_ended() {
            stream.abort();
            counted.destroy();
        }
        let value = if str16::trim(&raw).is_empty() { Value::Null } else { json::parse(&raw).unwrap_or(Value::Null) };
        Ok(UploadAttachmentResponse { status: stream.status, value })
    }

    /// Publish an agent's HTML page into its thread: the `orquester` server's `html_render` handler calls this. The
    /// page is prepared here (bootstrap, local images inlined from inside the thread's project only), measured at every client width when a browser
    /// is there (`html_preview`; never waited for past its budget), and stored through the host's attachment upload, like any chat attachment; the
    /// answer is the reference the tool returns. Refusals are an `HtmlRenderPublishError` with an agent-facing message.
    ///
    /// `input.measure` is this service's own: what the caller sets is ignored.
    pub async fn publish_html_render(self: &Rc<Self>, input: PublishHtmlRenderInput) -> Result<HtmlRenderReference> {
        let measure = self.opts.html_preview.clone().map(|browser| -> HtmlRenderMeasure {
            let signal = input.signal.clone();
            Rc::new(move |prepared| Box::pin(measure_html_page(&*browser, &prepared, signal.clone())))
        });
        publish_html_render(&PublishOverHost(self.clone()), PublishHtmlRenderInput { measure, ..input }).await
    }

    /// Screenshot an agent's page as a reader would see it (`html_preview`), local images inlined from the thread's project
    /// only. Fails with an `HtmlPreviewError` (no browser, timeout, cancelled) or an `HtmlRenderPublishError` (an image or the page too large), both
    /// with agent-facing messages.
    pub async fn preview_html_render(&self, input: HtmlPreviewRequest) -> Result<HtmlPreview> {
        let Some(browser) = self.opts.html_preview.clone() else {
            return Err(HtmlPreviewError::new(HtmlPreviewErrorCode::BrowserUnavailable, "This Orquester cannot render pages.").into());
        };
        let HtmlPreviewRequest { thread_id, html, width, appearance, signal } = input;
        let mut sandbox_root = self.html_render_sandbox_root(&thread_id).await?;
        // boxes: a box project's images are read in its box, against the root's realpath there.
        let images = match &sandbox_root {
            Some(root) => self.images_of(root)?,
            None => None,
        };
        if let (Some(images), Some(root)) = (&images, &sandbox_root) {
            sandbox_root = images.realpath(root).await?;
        }
        preview_html_page(&*browser, HtmlPreviewInput { html, width, appearance, sandbox_root, images, signal }).await
    }

    /// The image reader of a project that lives in a box; `None` for a host project.
    fn images_of(&self, root: &str) -> Result<Option<Rc<dyn LocalImageReader>>> {
        self.opts.local_images.as_ref().map_or(Ok(None), |local_images| local_images(root))
    }

    /// The directory a thread's page may inline local images from: its project, confined to the workspaces root and realpath'd, or `None`.
    async fn html_render_sandbox_root(&self, thread_id: &str) -> Result<Option<String>> {
        match self.chat.get(thread_id).map(|tab| tab.project_path).filter(|path| !path.is_empty()) {
            Some(project_path) => (self.opts.resolve_trusted_project_dir)(project_path).await,
            None => Ok(None),
        }
    }

    /// Resolve an attachment id to its absolute host path (read-back); `None` when the host does not name one.
    ///
    /// The daemon cannot serve it through `/api/fs/download`: that route is confined to `fsRoot` (`<appdir>/workspaces`) and the thread's
    /// attachments live under `<appdir>/daemon/agent/threads/<id>/attachments`. So the host resolves the id (it owns the namespace and the traversal
    /// guard) and the daemon streams what it names.
    pub async fn attachment_path(&self, session_id: &str, attachment_id: &str) -> Result<Option<String>> {
        let path = agent_host_extra_routes::attachment(session_id, attachment_id);
        let response = self.client.json("GET", &path, None, HostJsonInit::default()).await?;
        if response.status != 200 {
            return Ok(None);
        }
        let named = response.value.as_ref().and_then(|value| json::get_str(value, &["path"]));
        Ok(named.filter(|path| !path.is_empty()).map(str::to_owned))
    }
}

/// `html_render`'s store and image seams over the service.
struct PublishOverHost(Rc<AgentChatService>);
#[async_trait(?Send)]
impl HtmlRenderPublishDeps for PublishOverHost {
    async fn store_attachment(&self, thread_id: &str, file_name: &str, bytes: Bytes) -> Result<String> {
        let query = UploadAttachmentQuery { name: Some(file_name.to_owned()), r#type: Some("text/html".to_owned()) };
        let UploadAttachmentResponse { status, value } = self.0.upload_attachment(thread_id, query, Readable::from_chunks([bytes])).await?;
        match json::get_str(&value, &["id"]).filter(|_| status == 200) {
            Some(id) => Ok(id.to_owned()),
            None => {
                let message = json::get_str(&value, &["error", "message"]).map(str::to_owned);
                Err(Error::new(message.unwrap_or_else(|| format!("the agent host answered {status}"))))
            }
        }
    }
    async fn sandbox_root(&self, thread_id: &str) -> Result<Option<String>> {
        self.0.html_render_sandbox_root(thread_id).await
    }
    fn images(&self, sandbox_root: &str) -> Result<Option<Rc<dyn LocalImageReader>>> {
        self.0.images_of(sandbox_root)
    }
}
