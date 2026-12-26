//! Port of apps/daemon/src/agent-chat/visual-urls.ts
//!
//! Signed URLs for agent-published pages (spec 2026-10-14 §2.2).
//!
//! A page is framed by an `<iframe>`, which cannot send the bearer every other chat route needs, so the client first mints a short-lived URL
//! over its authenticated transport and the frame loads that. The signature is an HMAC-SHA256 under a key the daemon generates at start and
//! never persists or sends anywhere: it binds the chat session, the attachment and the expiry, so a URL opens exactly one page of one thread
//! until it expires (≤ 15 min), and a daemon restart retires every URL it minted. A frame keeps its first URL for its life; a new mount
//! re-mints when less than five minutes remain (`HTML_RENDER_URL_MIN_REMAINING_MS`, the client's rule).
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentVisualUrlResponse, HTML_RENDER_CONTENT_SECURITY_POLICY, HTML_RENDER_URL_MAX_LIFETIME_MS, agent_chat_routes,
};
use rt::url::UrlSearchParams;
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

fn signature(key: &[u8], session_id: &str, attachment_id: &str, exp: i64) -> String {
    rt::crypto::hmac_sha256(key).update(format!("orq-visual:v1\n{session_id}\n{attachment_id}\n{exp}")).digest_base64url()
}

/// The one [`VisualUrlSigner`].
struct HmacVisualUrlSigner {
    key: Vec<u8>,
}
impl VisualUrlSigner for HmacVisualUrlSigner {
    fn mint(&self, session_id: &str, attachment_id: &str) -> AgentVisualUrlResponse {
        let exp = rt::time::now_ms() + HTML_RENDER_URL_MAX_LIFETIME_MS;
        let query = UrlSearchParams::from_pairs([("exp", exp.to_string()), ("sig", signature(&self.key, session_id, attachment_id, exp))]);
        AgentVisualUrlResponse { path: format!("{}?{query}", agent_chat_routes::visual(session_id, attachment_id)), expires_at: exp }
    }
    fn verify(&self, session_id: &str, attachment_id: &str, exp: Option<&str>, sig: Option<&str>) -> bool {
        let (Some(exp), Some(sig)) = (exp, sig) else { return false };
        if exp.is_empty() || exp.len() > 16 || !exp.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        // Past 2^53 a number is not exact any more: `None`.
        let Some(expires_at) = rt::num::safe_int(rt::num::number(exp)) else { return false };
        let now_ms = rt::time::now_ms();
        // Expired, or claiming more life than any minted URL ever has.
        if expires_at < now_ms || expires_at > now_ms + HTML_RENDER_URL_MAX_LIFETIME_MS {
            return false;
        }
        let expected = signature(&self.key, session_id, attachment_id, expires_at);
        sig.len() == expected.len() && rt::crypto::timing_safe_equal(sig.as_bytes(), expected.as_bytes()).unwrap_or(false)
    }
}

/// A signer under a fresh random 32-byte key held only by this daemon.
pub fn create_visual_url_signer() -> Rc<dyn VisualUrlSigner> {
    Rc::new(HmacVisualUrlSigner { key: rt::crypto::random_bytes(32) })
}

#[cfg(test)]
#[path = "visual_urls_test.rs"]
mod visual_urls_test;
