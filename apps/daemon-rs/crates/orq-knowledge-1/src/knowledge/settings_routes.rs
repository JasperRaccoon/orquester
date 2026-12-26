//! Port of apps/daemon/src/knowledge/settings-routes.ts
use super::settings::{KnowledgeSettingsError, KnowledgeSettingsService};
use fastify::{Fastify, Payload, Reply};
use orq_agent_host_checkpoints_1::plugins::errors::PluginsError;
use orq_api_5::api_pkg::knowledge_routes;
use orq_knowledge_linking_1::knowledge::ports::KnowledgeSettingsPort;
use orq_knowledge_linking_1::knowledge::store::errors::{KnowledgeError, KnowledgeLogger, knowledge_framework_error};
use rt::console::console;
use rt::{Error, Result};
use serde_json::json;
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
    app.register(|scope| async move {
        register_settings_routes(&scope, Routes { settings: deps.settings, logger: deps.logger.unwrap_or_else(console) });
        Ok(())
    });
}

#[derive(Clone)]
struct Routes {
    settings: Rc<KnowledgeSettingsService>,
    logger: Rc<dyn KnowledgeLogger>,
}
impl Routes {
    fn fail(&self, reply: &Reply, error: &Error) -> Result<Payload> {
        if let Some(refused) = error.downcast_ref::<KnowledgeSettingsError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        if let Some(refused) = error.downcast_ref::<PluginsError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        if let Some(refused) = error.downcast_ref::<KnowledgeError>() {
            return reply.code(refused.status.into()).send(json!({ "code": refused.code, "message": refused.message }));
        }
        self.logger.error(&format!("knowledge: a settings request failed {error:?}"));
        reply.code(500).send(json!({ "code": "PLUGINS_ERROR", "message": "The knowledge settings could not be saved." }))
    }
}

fn register_settings_routes(app: &Fastify, routes: Routes) {
    let on_error = routes.clone();
    app.set_error_handler(move |error, _request, reply| {
        let routes = on_error.clone();
        async move { routes.fail(&reply, &knowledge_framework_error(&error).map_or(error, Error::from)) }
    });

    let settings = routes.settings.clone();
    app.get(knowledge_routes::SETTINGS, move |_request, _reply| {
        let settings = settings.clone();
        async move { Ok(Payload::json(&settings.get())) }
    });

    app.put(knowledge_routes::SETTINGS, move |request, reply| {
        let routes = routes.clone();
        async move {
            match routes.settings.update(&request.body_value().unwrap_or_default()).await {
                Ok(settings) => Ok(Payload::json(&settings)),
                Err(error) => routes.fail(&reply, &error),
            }
        }
    });
}
