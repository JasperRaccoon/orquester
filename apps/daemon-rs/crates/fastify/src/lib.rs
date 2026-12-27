//! fastify 4 as the daemon uses it, over `rt::http`: routes, scopes, hooks, body parsers, `inject`, and the websocket
//! and static plugins. `app.get("/x", |request, reply| async move { reply.code(201).send(json!({ … })) })`: a handler
//! ends with the reply's `send`, or with the value to send.
#[cfg(test)]
mod golden_test;
#[cfg(test)]
mod lifecycle_test;
#[cfg(test)]
mod static_test;
#[cfg(test)]
mod units_test;

mod boot;
mod content_type;
mod context;
mod errors;
mod find_my_way;
mod hooks;
mod inject;
mod instance;
mod lifecycle;
mod logger;
mod payload;
mod proxy_addr;
mod query;
mod reply;
mod request;
mod route;
mod static_files;
mod websocket;

pub use boot::{RegisterOptions, Registration};
pub use content_type::{ContentType, ParseAs, Pattern, RawBody, parse_content_type, secure_json_parse};
pub use errors::*;
pub use find_my_way::{Found, HTTP_METHODS, Router, RouterOptions};
pub use hooks::{
    AbortHook, AppHook, ErrorHandlerFn, ErrorHook, Handler, Hook, LifecycleHooks, PayloadHook, PreParsingHook, RouteHook, WsHandler, error_handler,
    handler, ws_handler,
};
pub use inject::{Inject, InjectPayload, InjectResponse, Injection, inject};
pub use instance::{Changed, Fastify, FastifyOptions, ParserOptions, RegisterHook, ReplySerializer};
pub use logger::{Fields, Level, LogStream, LogValue, Logger, LoggerOptions, ReqSerializer, ResSerializer, error_value};
pub use payload::Payload;
pub use proxy_addr::{TrustFn, TrustProxy};
pub use query::{Params, Query};
pub use reply::{Reply, Serializer};
pub use request::{Body, Request, RouteInfo};
pub use route::{PrefixTrailingSlash, Route, RouteOptions};
pub use static_files::{AllowedPath, Dotfiles, SendOptions, SetHeaders, StaticOptions};
