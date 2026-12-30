//! The static web client, its fallback build and the single-page fallback.
use super::{end, refuse};
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::web_assets::{EMBED_UNHASHED_FILES, fallback_asset_allowed, is_embed_path, safe_decode_path};
use fastify::{Payload, StaticOptions};
use orq_api_3::api_pkg::devices::DEVICE_WS_PREFIXES;
use orq_api_4::api_pkg::desktops::DESKTOP_WS_PREFIXES;
use orq_api_5::api_pkg::STREAM_SOCKET;
use orq_api_5::api_pkg::speech::SPEECH_SOCKET;
use rt::path::relative;
use std::rc::Rc;

/// The request's path without its query, percent-decoded: `None` when it does not decode.
fn decoded_path(url: &str) -> Option<String> {
    safe_decode_path(url.split('?').next().unwrap_or(""))
}

/// Serve the web build, when this app has one: everything outside the API, with a single-page fallback to index.html. Reserved prefixes stay
/// JSON 404s.
///
/// With the wildcard a single `GET /*` resolves files from disk per request, so a rebuilt dist (new content-hash filenames) is served
/// immediately. On a miss the static plugin calls the not-found handler below; the more specific /api, /health, /events and /ws routes are
/// never shadowed by `/*`.
///
/// `/embed/` holds the embeddable chat's build: public, data-free files that foreign origins load as cross-origin module scripts and fonts.
/// Every response under it (hit, miss or preflight) is open to any origin, and a miss is a JSON 404, never index.html.
///
/// `web_fallback` is the previous release's build: a page loaded before the switch still asks for its own lazy chunks, which the new build
/// does not have. A hashed asset the live build lacks is served from there, with the live headers; everything else (index.html, the service
/// worker, the manifest, any unhashed file) only ever comes from the live build. An `/assets/` miss in both is a JSON 404 too: index.html
/// under an asset URL is a module error in the page, and the service worker would cache it there for good.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    let Some(live_root) = ctx.options.serve_web.clone().filter(|root| !root.is_empty()) else { return };
    let fallback_root = ctx.options.web_fallback.clone().filter(|root| !root.is_empty());

    app.on_request(|request, reply| async move {
        if !decoded_path(&request.url()).is_some_and(|path| is_embed_path(&path)) {
            return Ok(Payload::Undefined);
        }
        reply.header("access-control-allow-origin", "*");
        reply.header("cross-origin-resource-policy", "cross-origin");
        if request.method() == "OPTIONS" {
            reply.header("access-control-allow-methods", "GET, HEAD");
            return end(&reply, 204);
        }
        Ok(Payload::Undefined)
    });

    let (allowed_fallback, headers_fallback) = (fallback_root.clone(), fallback_root.clone());
    let _ = app.register_static(StaticOptions {
        // Tried in order: a file missing from the live build is looked up in the fallback next.
        root: [live_root.clone()].into_iter().chain(fallback_root).collect(),
        allowed_path: Some(Rc::new(move |pathname, root, _| match &allowed_fallback {
            Some(fallback) if root == fallback => fallback_asset_allowed(fallback, pathname),
            _ => true,
        })),
        // Called only for a file that exists (so a 404 never carries `immutable`), before the plugin fills in its default `public,
        // max-age=0`, which it skips when Cache-Control is already set.
        set_headers: Some(Rc::new(move |reply, file_path, _| {
            let from_fallback = headers_fallback.as_deref().filter(|fallback| file_path.starts_with(&format!("{fallback}/")));
            let rel = relative(from_fallback.unwrap_or(&live_root), file_path);
            // Named by their content (Vite's build output): never revalidated.
            if rel.starts_with("assets/") {
                reply.header("cache-control", "public, max-age=31536000, immutable");
            }
            let Some(name) = rel.strip_prefix("embed/") else { return };
            reply.header("cache-control", if EMBED_UNHASHED_FILES.contains(&name) { "no-cache" } else { "public, max-age=31536000, immutable" });
        })),
    });

    app.set_not_found_handler(|request, reply| async move {
        let url = request.url();
        let path = decoded_path(&url).unwrap_or_default();
        let is_api = is_embed_path(&path)
            || path.starts_with("/assets/")
            || ["/api", "/health", "/events", "/mcp", "/devtools-frontend", "/ws-devtools"].iter().any(|prefix| url.starts_with(prefix))
            || path == SPEECH_SOCKET
            || path == STREAM_SOCKET
            || DESKTOP_WS_PREFIXES.iter().chain(DEVICE_WS_PREFIXES).any(|prefix| url.starts_with(prefix));
        if request.method() != "GET" || is_api {
            return refuse(&reply, 404, "NOT_FOUND", "Route not found.");
        }
        reply.send_file("index.html")
    });
}
