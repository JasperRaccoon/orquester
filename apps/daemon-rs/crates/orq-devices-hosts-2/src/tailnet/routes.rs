//! Port of apps/daemon/src/tailnet/routes.ts: `tailnet_routes` (the API's `tailnet.rs`), on both transports behind the bearer hook. The
//! daemon's HTTPS address and the operator grant are the owner's (any other principal: 403); an agent principal lists, shares and stops
//! only its own chat's previews, and its chat and project come from the principal, never the body. Classified failures answer 409
//! `TAILNET_PROBLEM` with the problem and its fix.
use super::service::{DisableHttpsOptions, SharePreviewInput, StopPreviewOptions, TailnetError, TailnetErrorCodeOrDenied, TailnetService};
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    TAILNET_CONFIRM_PARAM, TailnetHttpsStatus, TailnetPreviewShareResponse, TailnetPreviewSharesResponse, tailnet_routes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::CallerPrincipal;
use rt::json::{self, Value};
use rt::{Error, LocalBoxFuture, num};
use serde_json::json;
use std::future::Future;
use std::rc::Rc;

/// What [`register_tailnet_routes`] needs.
#[derive(Clone)]
pub struct TailnetRoutesDeps {
    pub service: Rc<dyn TailnetService>,
}

fn refuse(reply: &Reply, status: i64, code: TailnetErrorCodeOrDenied, message: &str) -> rt::Result<Payload> {
    reply.code(status).send_json(&json!({ "code": code, "message": message }))
}

fn not_external(reply: &Reply) -> rt::Result<Payload> {
    refuse(reply, 403, TailnetErrorCodeOrDenied::PermissionDenied, "Previews are shared by agent chats and the owner.")
}

fn send_error(reply: &Reply, error: Error) -> rt::Result<Payload> {
    let Some(refusal) = error.downcast_ref::<TailnetError>() else { return Err(error) };
    let mut body = json!({ "code": refusal.code, "message": refusal.message });
    if let Some(problem) = &refusal.problem {
        body["problem"] = json::to_value(problem);
    }
    if let Some(users) = &refusal.users {
        body["users"] = json::to_value(users);
    }
    reply.code(refusal.status.into()).send_json(&body)
}

fn principal_of(request: &Request) -> CallerPrincipal {
    request.get::<CallerPrincipal>("principal").unwrap_or_default()
}

/// A route that is the owner's: any other principal is answered 403.
fn owner<F: Future<Output = rt::Result<TailnetHttpsStatus>> + 'static>(
    service: &Rc<dyn TailnetService>,
    run: fn(Rc<dyn TailnetService>, Request) -> F,
) -> impl Fn(Request, Reply) -> LocalBoxFuture<'static, rt::Result<Payload>> + 'static {
    let service = service.clone();
    move |request, reply| {
        let service = service.clone();
        Box::pin(async move {
            if principal_of(&request) != CallerPrincipal::User {
                let message = "The tailnet address and Tailscale's operator are the owner's settings.";
                return refuse(&reply, 403, TailnetErrorCodeOrDenied::PermissionDenied, message);
            }
            match run(service, request).await {
                Ok(status) => reply.send_json(&status),
                Err(error) => send_error(&reply, error),
            }
        })
    }
}

/// Registers the routes. The caller is `request.get::<CallerPrincipal>("principal")`, the user when absent.
pub fn register_tailnet_routes(app: &Fastify, deps: TailnetRoutesDeps) {
    let TailnetRoutesDeps { service } = deps;
    app.get(tailnet_routes::HTTPS, owner(&service, |service, _| async move { service.https_status().await }));
    app.post(tailnet_routes::HTTPS, owner(&service, |service, _| async move { service.enable_https().await }));
    app.delete(
        tailnet_routes::HTTPS,
        owner(&service, |service, request| async move {
            let confirm = request.query().get(TAILNET_CONFIRM_PARAM) == Some("true");
            service.disable_https(DisableHttpsOptions { confirm }).await
        }),
    );
    app.post(tailnet_routes::OPERATOR, owner(&service, |service, _| async move { service.set_operator().await }));

    let previews = service.clone();
    app.get(tailnet_routes::PREVIEWS, move |request, reply| {
        let service = previews.clone();
        async move {
            let thread_id = match principal_of(&request) {
                CallerPrincipal::External { .. } => return not_external(&reply),
                CallerPrincipal::Agent(agent) => Some(agent.thread_id),
                CallerPrincipal::User => None,
            };
            reply.send_json(&TailnetPreviewSharesResponse { previews: service.previews(thread_id.as_deref()) })
        }
    });

    let sharing = service.clone();
    app.post(tailnet_routes::PREVIEWS, move |request, reply| {
        let service = sharing.clone();
        async move {
            let principal = principal_of(&request);
            if let CallerPrincipal::External { .. } = principal {
                return not_external(&reply);
            }
            let body = request.body_value().unwrap_or_default();
            let Some(port) = body.get("port").and_then(json::num) else {
                return refuse(&reply, 400, TailnetErrorCodeOrDenied::TailnetInvalidRequest, "`port` must be a number.");
            };
            // One that is no integer is out of range for the service, which answers so.
            let port = if num::is_integer(port) { port as i64 } else { 0 };
            let named = match body.get("threadId") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
                Some(_) => {
                    return refuse(&reply, 400, TailnetErrorCodeOrDenied::TailnetInvalidRequest, "`threadId` must be a chat id or null.");
                }
            };
            let input = match principal {
                CallerPrincipal::Agent(agent) => {
                    let project_path = Some(agent.project_path).filter(|path| !path.is_empty());
                    SharePreviewInput { port, thread_id: Some(agent.thread_id), project_path }
                }
                _ => SharePreviewInput { port, thread_id: named, project_path: None },
            };
            match service.share_preview(input).await {
                Ok(preview) => reply.send_json(&TailnetPreviewShareResponse { preview }),
                Err(error) => send_error(&reply, error),
            }
        }
    });

    app.delete(&format!("{}/:port", tailnet_routes::PREVIEWS), move |request, reply| {
        let service = service.clone();
        async move {
            let thread_id = match principal_of(&request) {
                CallerPrincipal::External { .. } => return not_external(&reply),
                CallerPrincipal::Agent(agent) => Some(agent.thread_id),
                CallerPrincipal::User => None,
            };
            let port = num::number(request.param("port"));
            if !num::is_integer(port) {
                return refuse(&reply, 400, TailnetErrorCodeOrDenied::TailnetInvalidRequest, "The port must be a number.");
            }
            match service.stop_preview(port as i64, StopPreviewOptions { thread_id }).await {
                Ok(previews) => reply.send_json(&TailnetPreviewSharesResponse { previews }),
                Err(error) => send_error(&reply, error),
            }
        }
    });
}
