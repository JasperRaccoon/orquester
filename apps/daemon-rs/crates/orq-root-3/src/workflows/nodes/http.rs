//! Port of apps/daemon/src/workflows/nodes/http.ts
//!
//! Automated workflows, the HTTP block. Global `fetch`; method, URL, query, headers and body are templates (secrets
//! allowed). The response body is read as a stream and refused past `maxHttpBodyBytes`; JSON responses are parsed. A status outside
//! `successStatuses` fails the block with `http_status` and the response still attached (the failure edge can read it). After a
//! restart a GET/HEAD is re-issued; any other method fails `interrupted` (retryable by policy).
use super::process::describe_duration;
use crate::workflows::sandbox::redact::create_redactor;
use async_trait::async_trait;
use orq_api_5::api_pkg::{WORKFLOW_LIMITS, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowNodeType, single_expression};
use orq_config_3::config_pkg::{HttpBlockConfig, HttpBody, HttpMethod, HttpSuccessStatuses, WorkflowKeyValue};
use orq_workflows_1::workflows::contracts::{HttpWait, NodeExecutionContext, NodeExecutor, NodeResult, WaitingOn};
use rt::abort::AbortController;
use rt::fetch::{Headers, Redirect, RequestInit, Response};
use rt::json::{self, Map, Value};
use rt::url::{Url, UrlSearchParams};
use rt::{Error, ErrorClass, Result, buffer, num, str16};
use std::cell::Cell;
use std::rc::Rc;

fn is_json_content_type(value: Option<&str>) -> bool {
    let media = str16::trim(value.unwrap_or_default().split(';').next().unwrap_or_default()).to_lowercase();
    media == "application/json" || media.ends_with("+json")
}

fn parses_as_json(text: &str) -> bool {
    json::parse(text).is_ok()
}

fn status_accepted(status: i64, accepted: &HttpSuccessStatuses) -> bool {
    match accepted {
        HttpSuccessStatuses::Any2xx => (200..300).contains(&status),
        HttpSuccessStatuses::List(accepted) => accepted.contains(&status),
        // Another version's, as `includes` reads it.
        HttpSuccessStatuses::Other(Value::String(accepted)) => accepted.contains(&status.to_string()),
        HttpSuccessStatuses::Other(accepted) => accepted.as_array().is_some_and(|accepted| accepted.iter().any(|one| *one == status)),
    }
}

#[derive(Clone, Copy, Debug)]
struct BodyTooLargeError;
impl ErrorClass for BodyTooLargeError {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        String::new()
    }
    fn class_name(&self) -> std::borrow::Cow<'static, str> {
        "BodyTooLargeError".into()
    }
}

async fn read_body(response: &Response, max_bytes: i64, abort: impl Fn()) -> Result<Vec<u8>> {
    let Some(body) = response.body() else { return Ok(Vec::new()) };
    let declared = num::number(response.header("content-length").unwrap_or("0"));
    if declared.is_finite() && declared > max_bytes as f64 {
        abort();
        return Err(BodyTooLargeError.into());
    }
    let reader = body.get_reader()?;
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(value) = reader.read().await? {
        if (bytes.len() + value.len()) as i64 > max_bytes {
            abort();
            // The stream may have failed by the abort.
            let _ = reader.cancel(None).await;
            return Err(BodyTooLargeError.into());
        }
        bytes.extend_from_slice(&value);
    }
    Ok(bytes)
}

fn failed(kind: WorkflowBlockErrorKind, message: impl Into<String>) -> NodeResult {
    NodeResult::failed(WorkflowBlockError::new(kind, message))
}

struct BuiltRequest {
    url: String,
    init: RequestInit,
}

/// The inner `Err` is the block's result.
fn build_request(ctx: &NodeExecutionContext) -> Result<std::result::Result<BuiltRequest, NodeResult>> {
    use WorkflowBlockErrorKind::{Expression, Validation};
    let config = ctx.config::<HttpBlockConfig>()?;
    let fail = |kind, message: String| Ok(Err(failed(kind, message)));
    let rendered_url = ctx.render(&config.url).text;
    let raw_url = str16::trim(&rendered_url);
    let Ok(mut url) = Url::parse(raw_url) else {
        // Redacted BEFORE the cut: a cut secret no longer matches the engine's whole-value redactor.
        let shown = create_redactor(&ctx.redact_secrets).text(raw_url);
        return fail(Validation, format!("\"{}\" is not a valid URL.", &shown[..str16::byte_index(&shown, 200)]));
    };
    if url.protocol() != "http:" && url.protocol() != "https:" {
        return fail(Validation, "Only http:// and https:// URLs are supported.".to_owned());
    }
    for entry in &config.query {
        if entry.name.is_empty() {
            continue;
        }
        url.append_param(&entry.name, &ctx.render(&entry.value).text);
    }
    let mut headers = Headers::default();
    for entry in &config.headers {
        if entry.name.is_empty() {
            continue;
        }
        if !rt::re!(r"^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$").test(&entry.name) {
            return fail(Validation, format!("\"{}\" is not a valid header name.", entry.name));
        }
        let value = ctx.render(&entry.value).text;
        if value.contains(['\r', '\n', '\0']) {
            return fail(Expression, format!("The value of the {} header contains a line break.", entry.name));
        }
        headers.append(&entry.name, &value)?;
    }
    let redirect = if config.follow_redirects { Redirect::Follow } else { Redirect::Manual };
    let mut init = RequestInit { method: Some(config.method.to_string()), redirect: Some(redirect), ..RequestInit::default() };
    if let Some(body) = &config.body
        && config.method != HttpMethod::Get
        && config.method != HttpMethod::Head
    {
        let content_type = match body {
            HttpBody::Json { value: template, .. } => {
                let rendered = ctx.render_value(template).value;
                let text = if single_expression(template).is_some() {
                    // One `{{ … }}`: its value is the body, a JSON text as is, anything else encoded.
                    match rendered {
                        Some(Value::String(text)) if parses_as_json(&text) => text,
                        value => json::stringify(&value.unwrap_or(Value::Null)),
                    }
                } else {
                    let text = match rendered {
                        Some(Value::String(text)) => Some(text),
                        value => value.map(|value| json::stringify(&value)),
                    };
                    match text.filter(|text| parses_as_json(text)) {
                        Some(text) => text,
                        None => return fail(Expression, "The JSON body is not valid JSON once rendered.".to_owned()),
                    }
                };
                init.body = text.into();
                "application/json"
            }
            HttpBody::Text { value, content_type, .. } => {
                init.body = ctx.render(value).text.into();
                content_type.as_deref().unwrap_or("text/plain; charset=utf-8")
            }
            // A kind this build does not know is sent as a form, when it holds one.
            HttpBody::Form { .. } | HttpBody::Other(_) => {
                let fields = match body {
                    HttpBody::Form { fields, .. } => Some(fields.clone()),
                    HttpBody::Other(body) => body.get("fields").and_then(|fields| json::from_ref::<Vec<WorkflowKeyValue>>(fields).ok()),
                    _ => None,
                };
                let mut form = UrlSearchParams::new();
                for field in fields.ok_or_else(|| Error::type_error("body.fields is not iterable"))? {
                    if !field.name.is_empty() {
                        form.append(&field.name, ctx.render(&field.value).text);
                    }
                }
                init.body = form.to_string().into();
                "application/x-www-form-urlencoded"
            }
        };
        if !headers.has("content-type") {
            headers.set("content-type", content_type)?;
        }
    }
    init.headers = headers.into();
    Ok(Ok(BuiltRequest { url: url.href().to_owned(), init }))
}

/// The `try` block of `execute`.
async fn request(ctx: &NodeExecutionContext, built: BuiltRequest, controller: &AbortController) -> Result<NodeResult> {
    let config = ctx.config::<HttpBlockConfig>()?;
    let response = rt::fetch(built.url, RequestInit { signal: Some(controller.signal()), ..built.init }).await?;
    let mut headers = Map::new();
    for (name, value) in response.headers().iter() {
        // `headers["__proto__"] = …` sets no key in JS.
        if name != "__proto__" {
            headers.insert(name.to_owned(), value.into());
        }
    }
    let mut body = Value::String(String::new());
    let mut warnings = Vec::new();
    if config.method != HttpMethod::Head {
        let bytes = read_body(&response, WORKFLOW_LIMITS.max_http_body_bytes as i64, || controller.abort()).await?;
        let text = buffer::into_utf8(bytes);
        let parsed = is_json_content_type(response.header("content-type")) && !str16::trim(&text).is_empty();
        body = match parsed.then(|| json::parse(&text)) {
            Some(Ok(value)) => value,
            Some(Err(_)) => {
                warnings.push("The response says it is JSON but does not parse; its text is kept as is.".to_owned());
                Value::String(text)
            }
            None => Value::String(text),
        };
    }
    let status = i64::from(response.status());
    let mut output = Map::new();
    output.insert("status".to_owned(), status.into());
    json::order_keys(&mut headers);
    output.insert("headers".to_owned(), Value::Object(headers));
    output.insert("body".to_owned(), body);
    let output = Value::Object(output);
    if !status_accepted(status, &config.success_statuses) {
        let text = response.status_text();
        let message = if text.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status} {text}") };
        return Ok(NodeResult::Failed { error: WorkflowBlockError::new(WorkflowBlockErrorKind::HttpStatus, message), output: Some(output) });
    }
    Ok(NodeResult::Succeeded { output: Some(output), handle: None, warnings: (!warnings.is_empty()).then_some(warnings) })
}

/// The `catch` block of `execute`.
fn network_failure(ctx: &NodeExecutionContext, error: &Error, timed_out: bool) -> NodeResult {
    if error.is::<BodyTooLargeError>() {
        let mib = WORKFLOW_LIMITS.max_http_body_bytes / 1024 / 1024;
        return failed(WorkflowBlockErrorKind::LimitExceeded, format!("The response body is larger than {mib} MiB."));
    }
    if timed_out {
        return failed(WorkflowBlockErrorKind::Timeout, format!("The request did not finish within {}.", describe_duration(ctx.timeout_ms)));
    }
    if ctx.signal.aborted() {
        return NodeResult::Cancelled;
    }
    let detail = error.cause().map(|cause| cause.code().unwrap_or_else(|| cause.message())).filter(|detail| !detail.is_empty());
    let message = error.message();
    failed(WorkflowBlockErrorKind::Network, detail.map_or_else(|| message.to_owned(), |detail| format!("{message} ({detail})")))
}

/// `createHttpExecutor`'s object.
struct HttpExecutor;

#[async_trait(?Send)]
impl NodeExecutor for HttpExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Http
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        let method = ctx.config::<HttpBlockConfig>()?.method;
        if matches!(ctx.resume_from, Some(WaitingOn::Http(_))) && method != HttpMethod::Get && method != HttpMethod::Head {
            ctx.set_waiting_on(None).await?;
            let message = format!("The daemon restarted during the {method} request; it was not sent again.");
            return Ok(failed(WorkflowBlockErrorKind::Interrupted, message));
        }
        let built = match build_request(&ctx)? {
            Ok(built) => built,
            Err(result) => return Ok(result),
        };

        let controller = AbortController::new();
        let timed_out = Rc::new(Cell::new(false));
        let aborter = controller.clone();
        let on_abort = ctx.signal.on_abort(move |_| aborter.abort());
        if ctx.signal.aborted() {
            controller.abort();
        }
        let timer = ctx.timeout_ms.is_finite().then(|| {
            let (controller, timed_out) = (controller.clone(), timed_out.clone());
            let expire = move || {
                timed_out.set(true);
                controller.abort();
            };
            ctx.services.clock.set_timeout(Box::new(expire), ctx.timeout_ms as i64)
        });
        let started_at = ctx.services.clock.now().to_iso_string()?;
        let wait = WaitingOn::Http(HttpWait { method: method.to_string(), started_at, extra: Map::new() });
        let result = match ctx.set_waiting_on(Some(wait)).await {
            // Nothing was sent: the engine reports it.
            Err(error) => Err(error),
            Ok(()) => Ok(match request(&ctx, built, &controller).await {
                Ok(result) => result,
                Err(error) => network_failure(&ctx, &error, timed_out.get()),
            }),
        };
        if let Some(timer) = timer {
            timer.cancel();
        }
        ctx.signal.off(on_abort);
        ctx.set_waiting_on(None).await?;
        result
    }
}

/// The executor of the HTTP block.
pub fn create_http_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(HttpExecutor)
}
