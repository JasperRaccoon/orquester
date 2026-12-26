//! Port of apps/daemon/src/gpt-image/routes.ts
use super::service::{GptImageService, GptImageSettingsError};
use async_trait::async_trait;
use fastify::{Fastify, Payload, Reply};
use orq_agent_host_checkpoints_1::plugins::errors::PluginsError;
use orq_api_5::api_pkg::{GptImageSettingsResponse, gpt_image_routes};
use rt::console::{Logger, console};
use rt::{Error, Result};
use serde_json::{Value, json};
use std::rc::Rc;

/// `Pick<GptImageService, "settingsResponse" | "updateSettings">`, which [`GptImageService`] implements.
#[async_trait(?Send)]
pub trait GptImageSettingsApi {
    fn settings_response(&self) -> GptImageSettingsResponse;
    async fn update_settings(&self, body: &Value) -> Result<GptImageSettingsResponse>;
}
#[async_trait(?Send)]
impl GptImageSettingsApi for GptImageService {
    fn settings_response(&self) -> GptImageSettingsResponse {
        GptImageService::settings_response(self)
    }
    async fn update_settings(&self, body: &Value) -> Result<GptImageSettingsResponse> {
        GptImageService::update_settings(self, body).await
    }
}

/// What [`register_gpt_image_routes`] needs.
#[derive(Clone)]
pub struct GptImageRoutesDeps {
    pub service: Rc<dyn GptImageSettingsApi>,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `GET` / `PUT gpt_image_routes::SETTINGS` on both transports (the bearer hook gates the remote one; nothing here is secret: accounts are listed by id,
/// label, email and plan, never a token). Answered whether or not the plugin is on, so Settings can prepare it. `PUT` takes an
/// `UpdateGptImageSettingsRequest` and answers the new `GptImageSettingsResponse`. Refusals are `{ code, message }`: 400 `GPT_IMAGE_INVALID` or
/// `GPT_IMAGE_UNKNOWN_ACCOUNT`, the plugins service's own (500 `PLUGINS_UNREADABLE`), else 500 `PLUGINS_ERROR`.
pub fn register_gpt_image_routes(app: &Fastify, deps: GptImageRoutesDeps) {
    app.register(move |scope| async move {
        let logger = deps.logger.unwrap_or_else(console);
        let service = deps.service;
        // Fastify's own refusals (bad JSON, a body over the limit) answer in the same envelope.
        let log = logger.clone();
        scope.set_error_handler(move |error, _request, reply| {
            let log = log.clone();
            async move {
                let status = error.prop("statusCode").and_then(Value::as_i64).filter(|status| (400..500).contains(status));
                let Some(status) = status else { return fail(&*log, &reply, &error) };
                let code = if status == 413 { "GPT_IMAGE_TOO_LARGE" } else { "GPT_IMAGE_INVALID" };
                reply.code(status).send(json!({ "code": code, "message": "The request could not be read." }))
            }
        });
        let read = service.clone();
        scope.get(gpt_image_routes::SETTINGS, move |_request, _reply| {
            let answer = Payload::json(&read.settings_response());
            async move { Ok(answer) }
        });
        scope.put(gpt_image_routes::SETTINGS, move |request, reply| {
            let (service, logger) = (service.clone(), logger.clone());
            async move {
                match service.update_settings(&request.body_value().unwrap_or_default()).await {
                    Ok(settings) => Ok(Payload::json(&settings)),
                    Err(error) => fail(&*logger, &reply, &error),
                }
            }
        });
        Ok(())
    });
}

fn fail(logger: &dyn Logger, reply: &Reply, error: &Error) -> Result<Payload> {
    let refused = error
        .downcast_ref::<GptImageSettingsError>()
        .map(|refused| (GptImageSettingsError::STATUS, refused.code.as_str(), &refused.message))
        .or_else(|| error.downcast_ref::<PluginsError>().map(|refused| (refused.status, refused.code.as_str(), &refused.message)));
    if let Some((status, code, message)) = refused {
        return reply.code(status.into()).send(json!({ "code": code, "message": message }));
    }
    logger.error(&format!("gpt-image: a settings request failed {}", error.message()));
    reply.code(500).send(json!({ "code": "PLUGINS_ERROR", "message": "The GPT Image settings could not be saved." }))
}
