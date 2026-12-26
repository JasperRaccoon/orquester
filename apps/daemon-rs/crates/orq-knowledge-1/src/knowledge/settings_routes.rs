//! Port of apps/daemon/src/knowledge/settings-routes.ts
use super::settings::KnowledgeSettingsService;
use fastify::Fastify;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use std::rc::Rc;

/// What the settings routes need.
#[derive(Clone)]
pub struct KnowledgeSettingsRoutesDeps {
    pub settings: Rc<KnowledgeSettingsService>,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// `GET` / `PUT` `knowledge_routes::SETTINGS` on both transports (the bearer hook gates the remote one; nothing here is secret). Answered whether or not the
/// plugin is on, so Settings can prepare it before turning it on. `PUT` takes a partial `KnowledgeSettings` and answers the settings as stored. Refusals are
/// `{ code, message }`: 400 `KNOWLEDGE_INVALID` or `KNOWLEDGE_UNKNOWN_ACCOUNT`, or the plugins service's own (500 `PLUGINS_UNREADABLE` when plugins.json does
/// not read; 500 `PLUGINS_ERROR` otherwise, as the plugin routes answer). Fastify's own refusals (bad JSON, a body over the limit, a media type with no
/// parser) answer 400 `KNOWLEDGE_INVALID` or 413 `KNOWLEDGE_TOO_LARGE` from this module's own encapsulated scope.
pub fn register_knowledge_settings_routes(app: &Fastify, deps: KnowledgeSettingsRoutesDeps) {
    let _ = (app, deps);
    todo!()
}
