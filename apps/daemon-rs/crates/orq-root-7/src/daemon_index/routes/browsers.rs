//! Browser tabs, desktops and, on the remote app, the DevTools frontend's assets.
use super::{answer, body, end, on, refuse, text};
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::{BrowserTabs, present};
use fastify::{Payload, Reply, Request};
use orq_api_5::api_pkg::BrowserSuggestionsResponse;
use orq_desktops_1::desktops::http_routes::{DesktopRoutesDeps, register_desktop_http_routes};
use orq_root_2::browsers::BrowserError;
use orq_root_2::devtools::sanitize_devtools_path;
use rt::http::{self, IncomingMessage, RequestOptions};
use rt::json::truthy_opt;
use rt::{Error, Result, json};
use std::rc::Rc;

/// Browser tabs (server-side Chromium): CRUD only here, the live stream and input ride /ws-browser. Desktop tabs likewise.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get("/api/browsers", on(ctx, |ctx, request, _| async move {
        answer(&browsers(&ctx, "list")?.list(super::query(&request).get("projectPath").map(json::string).as_deref()))
    }));
    app.get("/api/browsers/suggestions", on(ctx, suggestions));
    app.post("/api/browsers", on(ctx, create));
    app.delete("/api/browsers/:id", on(ctx, |ctx, request, reply| async move {
        browsers(&ctx, "close")?.close(request.param("id")).await?;
        end(&reply, 204)
    }));

    // Desktop tabs: CRUD, apps and window actions. Launch bodies may carry credentials in `env`: the request logger logs only method + URL.
    if let Some(desktops) = ctx.services.desktops.clone() {
        let (resolved, boxes) = (ctx.resolved.clone(), ctx.services.box_registry.clone());
        register_desktop_http_routes(
            app,
            DesktopRoutesDeps {
                desktops,
                fs_root: Rc::new(move || resolved.fs_root()),
                // A box project's paths are checked in its VM, where its desktops run.
                boxes: Some(Rc::new(move || boxes.clone())),
            },
        );
    }

    if ctx.options.mode == ServerMode::Remote {
        app.get("/devtools-frontend/:browserId/*", on(ctx, devtools_frontend));
    }
}

fn browsers(ctx: &ServerContext, method: &str) -> Result<Rc<dyn BrowserTabs>> {
    present(&ctx.services.browsers, method)
}

async fn suggestions(ctx: Rc<ServerContext>, request: Request, _reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(project_path) = json::non_empty(query.get("projectPath")) else {
        return answer(&BrowserSuggestionsResponse { urls: Vec::new() });
    };
    let sniffed = present(&ctx.services.url_watcher, "suggestions")?.suggestions(project_path);
    // A box project's dev servers are offered at their host-side forwards.
    let urls = match &ctx.services.box_wiring {
        Some(boxes) => boxes.browser_suggestions(project_path, sniffed).await,
        None => sniffed,
    };
    answer(&BrowserSuggestionsResponse { urls })
}

async fn create(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let Some(project_path) = body.get("projectPath").filter(|path| truthy_opt(Some(path))).map(json::string) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "projectPath is required.");
    };
    match async { browsers(&ctx, "create")?.create(&project_path, text(&body, "url")).await }.await {
        Ok(browser) => answer(&browser),
        Err(error) => refuse(&reply, browser_status(&error), "BROWSER_UNAVAILABLE", error.message()),
    }
}

fn browser_status(error: &Error) -> i64 {
    error.downcast_ref::<BrowserError>().map_or(500, |error| error.status_code)
}

/// The embedded DevTools frontend's assets, reverse-proxied from the tab's own Chromium, which serves a prebuilt, version-matched bundle at
/// /devtools/*. Remote only. Unauthenticated within remote by design: these are generic Chrome files at the same trust level as the SPA
/// bundle, behind an unguessable tab UUID; the sensitive channel is the authenticated /ws-devtools proxy. Chromium's /json/* discovery
/// endpoints are deliberately NOT reachable here (the sanitizer pins the path under /devtools/).
async fn devtools_frontend(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(rest) = sanitize_devtools_path(request.param("*")).filter(|rest| !rest.is_empty()) else {
        return refuse(&reply, 404, "NOT_FOUND", "Route not found.");
    };
    let port = match async { browsers(&ctx, "devtoolsPort")?.devtools_port(request.param("browserId")).await }.await {
        Ok(port) => port,
        Err(error) => return refuse(&reply, browser_status(&error), "BROWSER_UNAVAILABLE", "Browser tab is not running."),
    };
    let Ok(upstream) = fetch_devtools(&request, port, &rest).await else {
        return refuse(&reply, 502, "BROWSER_UNAVAILABLE", "DevTools upstream unreachable.");
    };
    // If the client already left, drop the upstream response too.
    let abandoned = upstream.clone();
    let _ = request.raw().on_close(move || abandoned.destroy());
    reply.header("cache-control", "no-store");
    if let Some(content_type) = json::non_empty(upstream.header("content-type").as_deref()) {
        reply.header("content-type", content_type);
    }
    reply.code(upstream.status_code().into()).send(upstream)
}

async fn fetch_devtools(request: &Request, port: i64, rest: &str) -> Result<IncomingMessage> {
    let upstream = http::request(RequestOptions {
        host: Some("127.0.0.1".to_owned()),
        port: Some(u16::try_from(port).map_err(|_| Error::range_error("Port should be >= 0 and < 65536."))?),
        path: Some(format!("/devtools/{rest}")),
        method: Some("GET".to_owned()),
        // Chrome 403s any non-localhost Host (DNS-rebinding guard); the public hostname from the Caddy hop must never reach it.
        headers: [("host", format!("127.0.0.1:{port}"))].into(),
        // Unauthenticated route: never let a request pin a daemon→Chromium connection open indefinitely.
        timeout: Some(10_000),
        ..RequestOptions::default()
    })?;
    let timed_out = upstream.clone();
    let _ = upstream.on_timeout(move || timed_out.destroy_with(Error::new("devtools upstream timeout")));
    // The client (or the proxy) went away: tear the upstream down so it can't accumulate.
    let abandoned = upstream.clone();
    let _ = request.raw().on_close(move || abandoned.destroy());
    let response = upstream.response();
    upstream.end();
    response.await
}
