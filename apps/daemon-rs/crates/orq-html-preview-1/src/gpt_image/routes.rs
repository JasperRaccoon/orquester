//! Port of apps/daemon/src/gpt-image/routes.ts
use super::service::GptImageService;
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::GptImageSettingsResponse;
use rt::Result;
use rt::console::Logger;
use serde_json::Value;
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
    todo!()
}
