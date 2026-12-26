//! Port of apps/daemon/src/plugins/routes.ts
use super::plugins_service::{PluginsError, PluginsService};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse, SetPluginEnabledRequest, TsCheckerEngine, plugin_routes};
use rt::{Error, Result, str16};
use serde_json::{Value, json};
use std::rc::Rc;

/// The service surface the routes use, which [`PluginsService`] implements.
#[async_trait(?Send)]
pub trait PluginRoutesService {
    async fn list(&self) -> Result<PluginsResponse>;
    async fn update(&self, id: PluginId, change: SetPluginEnabledRequest) -> Result<PluginInfo>;
    async fn check_now(&self, id: PluginId) -> Result<()>;
    async fn rollback(&self, id: PluginId) -> Result<PluginInfo>;
    async fn remove_downloads(&self, id: PluginId) -> Result<PluginInfo>;
}
#[async_trait(?Send)]
impl PluginRoutesService for PluginsService {
    async fn list(&self) -> Result<PluginsResponse> {
        PluginsService::list(self).await
    }
    async fn update(&self, id: PluginId, change: SetPluginEnabledRequest) -> Result<PluginInfo> {
        PluginsService::update(self, id, change).await
    }
    async fn check_now(&self, id: PluginId) -> Result<()> {
        PluginsService::check_now(self, id).await
    }
    async fn rollback(&self, id: PluginId) -> Result<PluginInfo> {
        PluginsService::rollback(self, id).await
    }
    async fn remove_downloads(&self, id: PluginId) -> Result<PluginInfo> {
        PluginsService::remove_downloads(self, id).await
    }
}

/// What [`register_plugin_routes`] needs.
#[derive(Clone)]
pub struct PluginRoutesDeps {
    pub plugins: Rc<dyn PluginRoutesService>,
}

/// Settings → Plugins (spec §5.3), on both transports: the bearer hook gates the remote one, and nothing here returns a secret. `:id` must be a built-in
/// plugin (404). Every plugin is switched for the whole server by `PUT /:id`, which also chooses ts-rust's engine (`{ enabled?, engine? }`, at least
/// one); the version routes answer 409 `PLUGIN_BUNDLED` for a plugin with no updates. Refusals are `{ code, message }`. Progress of a check goes out as
/// `plugins.changed` events (a check answers 202 with no body); the other mutating routes answer the plugin's `PluginInfo` as it stands. The paths are
/// `plugin_routes`' with fastify params in place of its encoded segments.
pub fn register_plugin_routes(app: &Fastify, deps: PluginRoutesDeps) {
    let PluginRoutesDeps { plugins } = deps;
    let plugin = |suffix: &str| format!("{}/:id{suffix}", plugin_routes::LIST);

    let service = plugins.clone();
    app.get(plugin_routes::LIST, move |_request: Request, reply: Reply| {
        let service = service.clone();
        async move {
            match service.list().await {
                Ok(response) => Ok(Payload::json(&response)),
                Err(error) => send_error(&reply, &error),
            }
        }
    });

    let service = plugins.clone();
    app.put(&plugin(""), move |request: Request, reply: Reply| {
        let service = service.clone();
        async move {
            let Some(id) = PluginId::from_name(request.param("id")) else { return not_found(&reply, request.param("id")) };
            let body = request.body_value().unwrap_or_default();
            let (enabled, engine) = (body.get("enabled"), body.get("engine"));
            let invalid = |message: &str| reply.code(400).send(Payload::Json(json!({ "code": "INVALID_REQUEST", "message": message })));
            let change = SetPluginEnabledRequest {
                enabled: enabled.and_then(Value::as_bool),
                engine: engine.and_then(Value::as_str).and_then(TsCheckerEngine::from_name),
            };
            if enabled.is_some() && change.enabled.is_none() {
                return invalid("`enabled` must be a boolean.");
            }
            if engine.is_some() && change.engine.is_none() {
                return invalid("`engine` must be \"tsrs\" or \"tsc-rs\".");
            }
            if enabled.is_none() && engine.is_none() {
                return invalid("Send `enabled`, `engine` or both.");
            }
            if engine.is_some() && id != PluginId::TsRust {
                return invalid("This plugin has no engine to choose.");
            }
            answer(&reply, service.update(id, change).await)
        }
    });

    // 202 with no body: the check runs on the plugin's job queue, its progress goes out as events.
    let service = plugins.clone();
    app.post(&plugin("/check"), move |request: Request, reply: Reply| {
        let service = service.clone();
        async move {
            let Some(id) = PluginId::from_name(request.param("id")) else { return not_found(&reply, request.param("id")) };
            match service.check_now(id).await {
                Ok(()) => reply.code(202).send(Payload::Undefined),
                Err(error) => send_error(&reply, &error),
            }
        }
    });

    let service = plugins.clone();
    app.post(&plugin("/rollback"), move |request: Request, reply: Reply| {
        let service = service.clone();
        async move {
            let Some(id) = PluginId::from_name(request.param("id")) else { return not_found(&reply, request.param("id")) };
            answer(&reply, service.rollback(id).await)
        }
    });
    app.delete(&plugin("/downloads"), move |request: Request, reply: Reply| {
        let service = plugins.clone();
        async move {
            let Some(id) = PluginId::from_name(request.param("id")) else { return not_found(&reply, request.param("id")) };
            answer(&reply, service.remove_downloads(id).await)
        }
    });
}

fn answer(reply: &Reply, result: Result<PluginInfo>) -> Result<Payload> {
    match result {
        Ok(info) => Ok(Payload::json(&info)),
        Err(error) => send_error(reply, &error),
    }
}

fn not_found(reply: &Reply, id: &str) -> Result<Payload> {
    let message = format!("No built-in plugin \"{}\".", str16::slice(id, 0, 100));
    reply.code(404).send(Payload::Json(json!({ "code": "PLUGIN_NOT_FOUND", "message": message })))
}

fn send_error(reply: &Reply, error: &Error) -> Result<Payload> {
    let (status, code) = match error.downcast_ref::<PluginsError>() {
        Some(refusal) => (i64::from(refusal.status), refusal.code.as_str()),
        None => (500, "PLUGINS_ERROR"),
    };
    reply.code(status).send(Payload::Json(json!({ "code": code, "message": error.message() })))
}
