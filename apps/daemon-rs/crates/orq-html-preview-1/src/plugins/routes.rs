//! Port of apps/daemon/src/plugins/routes.ts
use super::plugins_service::PluginsService;
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse, SetPluginEnabledRequest};
use rt::Result;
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
    todo!()
}
