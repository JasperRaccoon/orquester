//! Port of apps/daemon/src/agent-chat/visual-urls.ts
//!
//! Signed URLs for agent-published pages (spec 2026-10-14 §2.2).
//!
//! A page is framed by an `<iframe>`, which cannot send the bearer every other chat route needs, so the client first mints a short-lived URL
//! over its authenticated transport and the frame loads that. The signature is an HMAC-SHA256 under a key the daemon generates at start and
//! never persists or sends anywhere: it binds the chat session, the attachment and the expiry, so a URL opens exactly one page of one thread
//! until it expires (≤ 15 min), and a daemon restart retires every URL it minted. A frame keeps its first URL for its life; a new mount
//! re-mints when less than five minutes remain (`HTML_RENDER_URL_MIN_REMAINING_MS`, the client's rule).
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentVisualUrlResponse, HTML_RENDER_CONTENT_SECURITY_POLICY};
use std::rc::Rc;

/// The response headers every served page carries (spec §2.2). The sandbox CSP gives the document an opaque origin whatever embeds it:
/// scripts and forms run, but the app's cookies, storage and API are out of reach. `frame-ancestors` is deliberately not here: the web's
/// Caddy adds `'self'`, and the desktop serves the page through its own scheme, whose parent is a `file://` document no `'self'` would match.
pub const VISUAL_PAGE_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "text/html; charset=utf-8"),
    ("Content-Security-Policy", HTML_RENDER_CONTENT_SECURITY_POLICY),
    ("X-Content-Type-Options", "nosniff"),
    ("Cache-Control", "private, no-store"),
    ("Referrer-Policy", "no-referrer"),
];

/// Mints and checks signed page URLs, used as `Rc<dyn VisualUrlSigner>`.
pub trait VisualUrlSigner {
    /// A signed path for the page, valid for `HTML_RENDER_URL_MAX_LIFETIME_MS`.
    fn mint(&self, session_id: &str, attachment_id: &str) -> AgentVisualUrlResponse;
    /// Whether `exp`/`sig` (as the query carried them) authorise this page now. `None`: absent, or not one string (`Query::get`).
    fn verify(&self, session_id: &str, attachment_id: &str, exp: Option<&str>, sig: Option<&str>) -> bool;
}

/// The one [`VisualUrlSigner`].
struct HmacVisualUrlSigner {
    key: Vec<u8>,
}
impl VisualUrlSigner for HmacVisualUrlSigner {
    fn mint(&self, session_id: &str, attachment_id: &str) -> AgentVisualUrlResponse {
        todo!()
    }
    fn verify(&self, session_id: &str, attachment_id: &str, exp: Option<&str>, sig: Option<&str>) -> bool {
        todo!()
    }
}

/// A signer under a fresh random 32-byte key held only by this daemon.
pub fn create_visual_url_signer() -> Rc<dyn VisualUrlSigner> {
    todo!()
}
