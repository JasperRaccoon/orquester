//! fastify's own errors (`lib/errors.js`, `@fastify/error`): `code`, `statusCode`, `name: "FastifyError"`.
use rt::Error;

/// `createError(code, message, statusCode)`: `String(error)` is `FastifyError [CODE]: message`.
pub fn fastify_error(code: &str, status_code: i64, message: impl Into<String>) -> Error {
    Error::named("FastifyError", message).with_code(code).code_in_string().with_prop("name", "FastifyError").with_prop("statusCode", status_code)
}

macro_rules! errors {
    ($($(#[$doc:meta])* $name:ident($($arg:ident),*) = $status:literal, $code:literal, $format:literal;)*) => {$(
        $(#[$doc])*
        pub fn $name($($arg: impl std::fmt::Display),*) -> Error {
            fastify_error($code, $status, format!($format))
        }
    )*};
}
errors! {
    /// The router found nothing, not even a 404 handler.
    fst_err_not_found() = 404, "FST_ERR_NOT_FOUND", "Not Found";
    /// `addContentTypeParser` for a type that has one.
    fst_err_ctp_already_present(kind) = 500, "FST_ERR_CTP_ALREADY_PRESENT", "Content type parser '{kind}' already present.";
    /// `addContentTypeParser("")`.
    fst_err_ctp_empty_type() = 500, "FST_ERR_CTP_EMPTY_TYPE", "The content type cannot be an empty string";
    /// 413: the body is longer than `bodyLimit`.
    fst_err_ctp_body_too_large() = 413, "FST_ERR_CTP_BODY_TOO_LARGE", "Request body is too large";
    /// 415: no parser takes this `content-type`.
    fst_err_ctp_invalid_media_type(kind) = 415, "FST_ERR_CTP_INVALID_MEDIA_TYPE", "Unsupported Media Type: {kind}";
    /// 400: another number of bytes came than `content-length` said.
    fst_err_ctp_invalid_content_length() = 400, "FST_ERR_CTP_INVALID_CONTENT_LENGTH", "Request body size did not match Content-Length";
    /// 400: a JSON request without a body.
    fst_err_ctp_empty_json_body() =
        400, "FST_ERR_CTP_EMPTY_JSON_BODY", "Body cannot be empty when content-type is set to 'application/json'";
    /// A content type parser changed after start.
    fst_err_ctp_instance_already_started(what) =
        400, "FST_ERR_CTP_INSTANCE_ALREADY_STARTED", "Cannot call \"{what}\" when fastify instance is already started!";
    /// The same decoration twice.
    fst_err_dec_already_present(name) = 500, "FST_ERR_DEC_ALREADY_PRESENT", "The decorator '{name}' has already been added!";
    /// A decoration after start.
    fst_err_dec_after_start(name) = 500, "FST_ERR_DEC_AFTER_START", "The decorator '{name}' has been added after start!";
    /// An `onReady` or `preClose` hook that never ended.
    fst_err_hook_timeout(hook) = 500, "FST_ERR_HOOK_TIMEOUT",
        "A callback for '{hook}' hook timed out. You may have forgotten to call 'done' function or to resolve a Promise";
    /// A second `send` of the same reply (only logged).
    fst_err_rep_already_sent(url, method) =
        500, "FST_ERR_REP_ALREADY_SENT", "Reply was already sent, did you forget to \"return reply\" in \"{url}\" ({method})?";
    /// `reply.send` in an `onError` hook.
    fst_err_send_inside_onerr() = 500, "FST_ERR_SEND_INSIDE_ONERR", "You cannot use `send` inside the `onError` hook";
    /// `reply.code` with something that is no status.
    fst_err_bad_status_code(code) = 500, "FST_ERR_BAD_STATUS_CODE", "Called reply with an invalid status code: {code}";
    /// An object sent with a content type that is not JSON, or an error serializer that failed.
    fst_err_rep_invalid_payload_type(kind) =
        500, "FST_ERR_REP_INVALID_PAYLOAD_TYPE", "Attempted to send payload of invalid type '{kind}'. Expected a string or Buffer.";
    /// The same method and path twice.
    fst_err_duplicated_route(method, url) = 500, "FST_ERR_DUPLICATED_ROUTE", "Method '{method}' already declared for route '{url}'";
    /// 400: a path that is not valid percent-encoding.
    fst_err_bad_url(url) = 400, "FST_ERR_BAD_URL", "'{url}' is not a valid url component";
    /// A method fastify does not route.
    fst_err_route_method_not_supported(method) = 500, "FST_ERR_ROUTE_METHOD_NOT_SUPPORTED", "{method} method is not supported.";
    /// A route without a handler.
    fst_err_route_missing_handler(method, url) = 500, "FST_ERR_ROUTE_MISSING_HANDLER", "Missing handler function for \"{method}:{url}\" route.";
    /// `bodyLimit` of 0 or less.
    fst_err_route_body_limit_option_not_int(got) =
        500, "FST_ERR_ROUTE_BODY_LIMIT_OPTION_NOT_INT", "'bodyLimit' option must be an integer > 0. Got '{got}'";
    /// `listen` or `inject` after `close`.
    fst_err_reopened_close_server() = 500, "FST_ERR_REOPENED_CLOSE_SERVER", "Fastify has already been closed and cannot be reopened";
    /// `listen` twice.
    fst_err_reopened_server() = 500, "FST_ERR_REOPENED_SERVER", "Fastify is already listening";
    /// A route, hook or handler added after start.
    fst_err_instance_already_listening(what) = 500, "FST_ERR_INSTANCE_ALREADY_LISTENING", "Fastify instance is already listening. {what}";
    /// A plugin that took longer than `pluginTimeout`.
    fst_err_plugin_timeout(what) = 500, "FST_ERR_PLUGIN_TIMEOUT", "fastify-plugin: {what}";
}
/// avvio's timeout, as `ready()` answers it: the plugin's name in the text, avvio's own error as `cause`.
pub(crate) fn plugin_timeout(name: &str) -> Error {
    let text = format!("Plugin did not start in time: '{name}'. You may have forgotten to call 'done' function or to resolve a Promise");
    fst_err_plugin_timeout(&text).with_cause(fastify_error("AVV_ERR_PLUGIN_EXEC_TIMEOUT", 500, text))
}
/// `error.statusCode`, when it is a number.
pub(crate) fn number_prop(error: &Error, key: &str) -> Option<f64> {
    error.prop(key).and_then(rt::json::num)
}
/// `error.statusCode = status`.
pub(crate) fn with_status(error: Error, status: i64) -> Error {
    error.with_prop("statusCode", status)
}
