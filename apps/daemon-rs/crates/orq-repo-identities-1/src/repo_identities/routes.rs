//! Port of apps/daemon/src/repo-identities/routes.ts
use super::favicon::{FaviconError, FetchFaviconOptions, fetch_favicon};
use super::safe_fetch::LookupAll;
use super::service::{RepoIdentitiesService, RepoIdentityError, RepoIdentityServiceErrorCode, icon_too_large};
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    REPO_FAVICON_DOMAIN_MAX, REPO_ICON_MAX_BYTES, RepoFaviconSource, RepoIdentitiesResponse, RepoIdentity, RepoIdentityResponse,
    is_repo_icon_upload_type, repo_identity_routes, repo_key_problem,
};
use orq_root_5::upload_stream::{accept_raw_body, refuse_upload};
use rt::abort::AbortController;
use rt::http::IncomingMessage;
use rt::json::Value;
use rt::{Error, Result, str16};
use serde_json::json;
use std::rc::Rc;

/// What [`register_repo_identity_routes`] takes.
#[derive(Clone)]
pub struct RepoIdentityRoutesDeps {
    pub service: Rc<RepoIdentitiesService>,
    /// TEST ONLY: the DNS answers of the favicon route's fetches, where the TS tests mock `dns.lookup` itself (its HTTP side is mocked
    /// with `rt::undici::override_agent_dispatch`). The daemon passes `None`: the system's resolver.
    pub lookup: Option<LookupAll>,
}
impl RepoIdentityRoutesDeps {
    /// The daemon's own: every seam at its default.
    pub fn new(service: Rc<RepoIdentitiesService>) -> Self {
        Self { service, lookup: None }
    }
}

/// Served with every icon: the stored type, never sniffed, and an SVG that can run nothing.
const ICON_HEADERS: [(&str, &str); 2] =
    [("x-content-type-options", "nosniff"), ("content-security-policy", "sandbox; default-src 'none'; style-src 'unsafe-inline'")];
/// When `?v=` names the current version, the bytes behind that URL never change.
const ICON_CACHE_IMMUTABLE: &str = "private, max-age=31536000, immutable";
/// Any other `?v=` (or none) gets the current bytes, which a later version may replace.
const ICON_CACHE_NONE: &str = "no-store";

/// `/api/repo-identities` (spec 2026-10-18 §2, contracts in `api_pkg::repo_identities`). Both transports, like saved prompts: the bearer
/// hook gates every `/api` route on HTTP, with no `?token=` exemption (the client fetches icons with auth and shows them from a blob
/// URL). Refusals are `{ code, message }` with the contract's statuses; every mutation answers `{ identity }` (null once the repo has
/// neither label nor icon).
pub fn register_repo_identity_routes(app: &Fastify, deps: RepoIdentityRoutesDeps) {
    let RepoIdentityRoutesDeps { service, lookup } = deps;

    let listed = service.clone();
    app.get(repo_identity_routes::LIST, move |_, _| {
        let identities = listed.list();
        async move { Ok(Payload::json(&RepoIdentitiesResponse { identities })) }
    });

    let labels = service.clone();
    app.put(repo_identity_routes::LABEL, move |request, reply| {
        let service = labels.clone();
        async move { answer(&reply, service.set_label(&body_field(&request, "repoKey"), &body_field(&request, "label")).await) }
    });

    let emojis = service.clone();
    app.put(repo_identity_routes::EMOJI, move |request, reply| {
        let service = emojis.clone();
        async move { answer(&reply, service.set_emoji(&body_field(&request, "repoKey"), &body_field(&request, "emoji")).await) }
    });

    let icons = service.clone();
    app.get(repo_identity_routes::ICON, move |request, reply| {
        let service = icons.clone();
        async move {
            // Whatever `?v=` says, the current icon is served; only a matching one may be cached for good.
            let icon = match service.read_icon(&query_field(&request, "repoKey")).await {
                Ok(Some(icon)) => icon,
                Ok(None) => {
                    let error = RepoIdentityError::new(RepoIdentityServiceErrorCode::IconNotFound, "This repo has no image icon.");
                    return send_error(&reply, &error.into());
                }
                Err(error) => return send_error(&reply, &error),
            };
            let current = query_field(&request, "v") == icon.version.as_str();
            reply
                .code(200)
                .headers(ICON_HEADERS)
                .header("cache-control", if current { ICON_CACHE_IMMUTABLE } else { ICON_CACHE_NONE })
                .header("content-type", icon.content_type.as_str())
                .send(icon.bytes)
        }
    });

    let cleared = service.clone();
    app.delete(repo_identity_routes::ICON, move |request, reply| {
        let service = cleared.clone();
        async move { answer(&reply, service.clear_icon(&query_field(&request, "repoKey")).await) }
    });

    // The upload: a raw application/octet-stream body (AGENTS.md: binary streams, not JSON), the repo key and declared type in the
    // query. The icon cap is far below the shared upload cap, so the body is counted here, into memory, and refused the moment it passes
    // the icon cap.
    let uploads = service.clone();
    app.register(move |scope| async move {
        accept_raw_body(&scope);
        scope.post(repo_identity_routes::ICON, move |request, reply| {
            let service = uploads.clone();
            async move { upload_icon(&service, &request, &reply).await }
        });
        Ok(())
    });

    app.post(repo_identity_routes::FAVICON, move |request, reply| {
        let (service, lookup) = (service.clone(), lookup.clone());
        async move {
            let (repo_key, domain) = match favicon_target(&service, &request) {
                Ok(target) => target,
                Err(error) => return send_error(&reply, &error),
            };

            service.favicon_fetches.borrow_mut().insert(repo_key.clone());
            // A client that goes away stops the fetch; a reply that went out normally aborts nothing.
            let abort = AbortController::new();
            let signal = abort.signal();
            let raw = reply.raw().downgrade();
            let on_close = reply.raw().once_close(move || {
                if raw.upgrade().is_some_and(|raw| !raw.writable_finished()) {
                    abort.abort();
                }
            });
            let stored =
                store_favicon(&service, &repo_key, &domain, FetchFaviconOptions { signal: Some(signal), lookup, ..Default::default() }).await;
            let answered = answer(&reply, stored);
            service.favicon_fetches.borrow_mut().shift_remove(&repo_key);
            on_close.off();
            answered
        }
    });
}

async fn upload_icon(service: &Rc<RepoIdentitiesService>, request: &Request, reply: &Reply) -> Result<Payload> {
    let refuse = |error: RepoIdentityError| refuse_upload(reply, error.status, error.code.as_str(), &error.message);
    let invalid = |message: &str| refuse(RepoIdentityError::new(RepoIdentityServiceErrorCode::InvalidIcon, message));
    let (repo_key, content_type) = (query_field(request, "repoKey"), query_field(request, "contentType"));
    if let Some(problem) = repo_key_problem(repo_key.as_str().unwrap_or("")) {
        return refuse(RepoIdentityError::new(RepoIdentityServiceErrorCode::InvalidRepoKey, problem));
    }
    if !is_repo_icon_upload_type(&content_type) {
        return invalid("The icon must be a PNG, JPEG, WebP or SVG image.");
    }
    let declared = request.headers().get("content-length").map_or(f64::NAN, rt::num::number);
    if declared.is_finite() && declared > REPO_ICON_MAX_BYTES as f64 {
        return refuse(icon_too_large());
    }
    match read_capped_body(request.raw(), REPO_ICON_MAX_BYTES).await {
        Ok(Some(bytes)) => answer(reply, service.set_image(&repo_key, &bytes, &content_type, None).await),
        Ok(None) => refuse(icon_too_large()),
        Err(_) => invalid("The upload did not complete."),
    }
}

/// The checked repo key and domain of a favicon request.
fn favicon_target(service: &RepoIdentitiesService, request: &Request) -> Result<(String, String)> {
    let refuse = |code, message: String| Err(RepoIdentityError::new(code, message).into());
    let (repo_key, domain) = (body_field(request, "repoKey"), body_field(request, "domain"));
    let repo_key = repo_key.as_str().unwrap_or("");
    if let Some(problem) = repo_key_problem(repo_key) {
        return refuse(RepoIdentityServiceErrorCode::InvalidRepoKey, problem);
    }
    let domain = domain.as_str().unwrap_or("");
    let trimmed = str16::trim(domain);
    if trimmed.is_empty() || str16::len(domain) > REPO_FAVICON_DOMAIN_MAX {
        return refuse(RepoIdentityServiceErrorCode::FaviconBadDomain, "Enter a website domain, like example.com.".to_owned());
    }
    // One fetch per repo (spec §3b "Rate"), held on the service so the socket and HTTP share it.
    if service.favicon_fetches.borrow().contains(repo_key) {
        return refuse(RepoIdentityServiceErrorCode::FaviconBusy, "This repo's website icon is already being fetched.".to_owned());
    }
    Ok((repo_key.to_owned(), trimmed.to_owned()))
}

async fn store_favicon(
    service: &Rc<RepoIdentitiesService>,
    repo_key: &str,
    domain: &str,
    options: FetchFaviconOptions,
) -> Result<Option<RepoIdentity>> {
    use RepoIdentityServiceErrorCode::{FaviconNotFound, FaviconUnreachable, IconTooLarge, InvalidIcon};
    let fetched = fetch_favicon(domain, options).await.map_err(|error| match error.downcast_ref::<FaviconError>() {
        Some(error) => RepoIdentityError::new(error.code.into(), error.message.as_str()),
        None => RepoIdentityError::new(FaviconUnreachable, format!("Could not fetch the website icon of {domain}.")),
    })?;
    let source = RepoFaviconSource { domain: fetched.domain.clone() };
    let stored = service.set_image(&repo_key.into(), &fetched.bytes, &fetched.content_type.as_str().into(), Some(source)).await;
    stored.map_err(|error| match error.downcast_ref::<RepoIdentityError>() {
        // An image the store refuses is no usable icon; the current one stays.
        Some(RepoIdentityError { code: InvalidIcon | IconTooLarge, .. }) => {
            RepoIdentityError::new(FaviconNotFound, format!("{} has no usable icon.", fetched.domain)).into()
        }
        _ => error,
    })
}

/// The raw body, or `None` the moment it passes `cap` (the rest is left unread: the caller answers with `refuse_upload`'s `Connection:
/// close`, so it is not drained). Never destroys `source`.
async fn read_capped_body(source: &IncomingMessage, cap: usize) -> Result<Option<Vec<u8>>> {
    let mut body = Vec::new();
    let mut chunks = source.iter_keep();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > cap {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// A field of the JSON body; `Null` when it, or an object body, is missing (each field is checked).
fn body_field(request: &Request, name: &str) -> Value {
    request.body().get(name).cloned().unwrap_or_default()
}

/// A query value: a string, a list when repeated, `Null` when missing.
fn query_field(request: &Request, name: &str) -> Value {
    request.query().to_value().get(name).cloned().unwrap_or_default()
}

/// `{ identity }`, or the refusal.
fn answer(reply: &Reply, outcome: Result<Option<RepoIdentity>>) -> Result<Payload> {
    match outcome {
        Ok(identity) => Ok(Payload::json(&RepoIdentityResponse { identity })),
        Err(error) => send_error(reply, &error),
    }
}

fn send_error(reply: &Reply, error: &Error) -> Result<Payload> {
    if let Some(error) = error.downcast_ref::<RepoIdentityError>() {
        return reply.code(error.status).send(json!({ "code": error.code, "message": error.message }));
    }
    reply.code(500).send(json!({ "code": RepoIdentityServiceErrorCode::RepoIdentitiesError, "message": error.message() }))
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
