//! Port of apps/daemon/src/devices/http-routes.ts: the devices HTTP routes (`device_routes`, devices spec §8, §10): state, hosts, leases,
//! the controller, the action log, kept screenshots, settings and setup jobs, and (phase 2) host drain, cache warms, the pool summary and
//! lease thumbnails, a lease's port forwards (tailnet machines spec §4.6), and the hub proxy, on both transports (the bearer hook gates
//! remote HTTP like every other route; the desktop app reaches the proxy on the unix socket through its loopback relay,
//! `apps/desktop/src/device-relay.ts`).
//!
//! While the plugin is off there is no service: `GET /api/devices` answers `enabled: false` with the default settings, everything else 409
//! `DEVICES_DISABLED`.
use super::hub_proxy::{HubProxy, HubProxyTarget};
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    AddDevicePortForwardRequest, DEVICE_HUB_ROUTE_PATTERN, DEVICE_PROFILES, DEVICE_SCREENSHOT_ROUTE_PATTERN, DEVICE_THUMBNAIL_ROUTE_PATTERN,
    DEVICE_THUMBNAIL_WIDTH, DeviceActionsResponse, DeviceHostResponse, DeviceHostsResponse, DeviceLeaseCloseReason, DeviceLeaseResponse,
    DeviceLeasesResponse, DevicePlatform, DevicePoolResponse, DevicePortForwardsResponse, DeviceSetupResponse, DeviceStreamClient,
    DevicesListResponse, DevicesSettingsResponse, DevicesStateResponse, device_routes, parse_device_cache_warm_request,
    parse_device_controller_request, parse_device_host_drain_request, parse_device_open_request, parse_device_setup_request,
    parse_device_stream_ticket_request, parse_device_user_action_request, parse_devices_settings_patch,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_config_3::config_pkg::DEFAULT_DEVICES_SETTINGS;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric as Code, devices_disabled, is_device_error};
use orq_devices_3::devices::service::{DeviceService, OpenLeaseRequest, ReleaseLeaseOptions, StreamTicketContext};
use rt::abort::AbortController;
use rt::console::{Logger, console};
use rt::json::Value;
use rt::url::UrlSearchParams;
use rt::{Error, LocalBoxFuture, Result, json, num, str16};
use serde_json::json;
use std::future::Future;
use std::rc::Rc;

/// What [`register_device_http_routes`] needs.
#[derive(Clone)]
pub struct DeviceHttpRoutesDeps {
    /// The running service, or `None` while the plugin is off (read per request).
    pub devices: Rc<dyn Fn() -> Option<Rc<DeviceService>>>,
    pub hub_proxy: Rc<dyn Fn() -> Rc<dyn HubProxy>>,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

fn send_error(reply: &Reply, error: &Error, logger: &dyn Logger) -> Result<Payload> {
    if let Some(error) = error.downcast_ref::<DeviceError>() {
        return reply.code(i64::from(error.status())).send(json!({ "code": error.code, "message": error.message }));
    }
    logger.error(&format!("[devices] a route failed {}", error.message()));
    reply.code(500).send(json!({ "code": "INTERNAL", "message": "The device operation failed." }))
}

/// The query string without `token` (the bearer never reaches a hub), with its `?`, or "".
pub fn hub_search(url: &str) -> String {
    let Some((_, query)) = url.split_once('?') else { return String::new() };
    let mut params = UrlSearchParams::parse(query);
    params.delete("token");
    let rest = params.to_string();
    if rest.is_empty() { rest } else { format!("?{rest}") }
}

/// A page's `Origin` header when it is one (`https://host[:port]`, `http://…`, or a file page's `null`).
fn page_origin(value: Option<String>) -> Option<String> {
    value.filter(|value| str16::len(value) <= 300 && (value == "null" || rt::re!(r"^https?:\/\/[^/\s?#]+$", "i").test(value)))
}

fn refusal(code: impl Into<Code>, message: impl Into<String>) -> Error {
    DeviceError::new(code, message).into()
}

fn invalid(message: impl Into<String>) -> Error {
    refusal(Code::InvalidArgument, message)
}

/// Refuses an agent's (or an external client's) principal with `message`.
fn refuse_agents(request: &Request, message: &str) -> Result<()> {
    match request.get::<CallerPrincipal>("principal") {
        None | Some(CallerPrincipal::User) => Ok(()),
        Some(_) => Err(refusal(Code::PermissionDenied, message)),
    }
}

/// The panel's own changes: agents change forwards with `device_forward_port`, for their own chat only.
const FORWARDS_ARE_A_PERSONS: &str = "Only a person changes port forwards here; agents use device_forward_port.";

/// The body of POST `device_routes::forwards`: ports as whole numbers (the service checks their ranges).
fn parse_add_forward_request(value: &Value) -> std::result::Result<AddDevicePortForwardRequest, String> {
    let Some(value) = json::record(Some(value)) else { return Err("The body must be a JSON object.".into()) };
    let whole = |key: &str| value.get(key).and_then(Value::as_f64).filter(|port| num::is_integer(*port)).map(|port| port as i64);
    let Some(device_port) = whole("devicePort") else { return Err("`devicePort` must be a whole number.".into()) };
    let target_port = whole("targetPort");
    if target_port.is_none() && value.contains_key("targetPort") {
        return Err("`targetPort` must be a whole number.".into());
    }
    Ok(AddDevicePortForwardRequest { device_port, target_port })
}

fn body(request: &Request) -> Value {
    request.body_value().unwrap_or_default()
}

fn no_such_lease() -> Error {
    refusal(Code::DeviceNotLeased, "There is no such lease.")
}

fn platform_of(request: &Request) -> Result<DevicePlatform> {
    DevicePlatform::from_name(request.param("platform")).ok_or_else(|| invalid("`platform` must be ios or android."))
}

type Handled = LocalBoxFuture<'static, Result<Payload>>;

/// Runs `handle` with the service, answering the plugin's refusal while it is off and any `DeviceError`.
fn with_service<F, Fut>(deps: &Rc<DeviceHttpRoutesDeps>, handle: F) -> impl Fn(Request, Reply) -> Handled + 'static
where
    F: Fn(Rc<DeviceService>, Request, Reply) -> Fut + 'static,
    Fut: Future<Output = Result<Payload>> + 'static,
{
    let deps = deps.clone();
    move |request, reply| {
        let logger = deps.logger.clone().unwrap_or_else(console);
        let answer = (deps.devices)().map(|service| handle(service, request, reply.clone()));
        Box::pin(async move {
            let answered = match answer {
                Some(answer) => answer.await,
                None => Err(devices_disabled().into()),
            };
            answered.or_else(|error| send_error(&reply, &error, &*logger))
        })
    }
}

/// Registers the routes. The caller is `request.get::<CallerPrincipal>("principal")`, the user when absent.
pub fn register_device_http_routes(app: &Fastify, deps: DeviceHttpRoutesDeps) {
    let deps = Rc::new(deps);

    let state = deps.clone();
    app.get(device_routes::STATE, move |_, _| {
        let answer = match (state.devices)() {
            Some(service) => service.snapshot(),
            None => DevicesStateResponse {
                enabled: false,
                hosts: Vec::new(),
                leases: Vec::new(),
                profiles: DEVICE_PROFILES.clone(),
                settings: DEFAULT_DEVICES_SETTINGS.clone(),
                setup_jobs: Vec::new(),
                pool: None,
                local_streams: None,
            },
        };
        async move { Ok(Payload::json(&answer)) }
    });

    app.get(
        device_routes::HOSTS,
        with_service(&deps, |service, _, reply| async move { reply.send_json(&DeviceHostsResponse { hosts: service.host_summaries() }) }),
    );

    let host = format!("{}/:hostId", device_routes::HOSTS);
    app.get(
        &host,
        with_service(&deps, |service, request, reply| async move {
            let id = request.param("hostId");
            let host = service.host_summaries().into_iter().find(|entry| entry.id == id);
            let host = host.ok_or_else(|| refusal(Code::HostNotFound, format!("There is no device host {id}.")))?;
            reply.send_json(&DeviceHostResponse { host })
        }),
    );

    app.delete(
        &host,
        with_service(&deps, |service, request, reply| async move {
            service.destroy_host(request.param("hostId")).await?;
            reply.code(204).send(())
        }),
    );

    // The viewer's stream routes and a ticket for the direct ones (tailnet machines spec §4.5): a person's only (agents and external clients
    // use screenshots and actions through the daemon). The ticket is bound to the asking page's origin, so the machine's gate answers CORS
    // for it alone.
    app.post(
        &format!("{host}/stream-ticket"),
        with_service(&deps, |service, request, reply| async move {
            refuse_agents(&request, "Only a person's device viewer streams directly; agents use device_action.")?;
            let parsed = parse_device_stream_ticket_request(&body(&request)).map_err(invalid)?;
            let context =
                StreamTicketContext { client: parsed.client.unwrap_or(DeviceStreamClient::Browser), origin: page_origin(request.header("origin")) };
            reply.send_json(&service.stream_ticket(request.param("hostId"), &parsed, context)?)
        }),
    );

    // Phase 2: the fleet view's Drain / Undrain, "Warm caches", and the pool summary.
    app.put(
        &format!("{host}/drain"),
        with_service(&deps, |service, request, reply| async move {
            let parsed = parse_device_host_drain_request(&body(&request)).map_err(invalid)?;
            reply.send_json(&DeviceHostResponse { host: service.set_host_draining(request.param("hostId"), parsed.draining)? })
        }),
    );

    app.post(
        device_routes::CACHE_WARM,
        with_service(&deps, |service, request, reply| async move {
            let parsed = parse_device_cache_warm_request(&body(&request)).map_err(invalid)?;
            reply.send_json(&service.warm_caches(parsed.platform).await?)
        }),
    );

    app.get(
        device_routes::POOL,
        with_service(&deps, |service, _, reply| async move { reply.send_json(&DevicePoolResponse { pool: service.pool_summary() }) }),
    );

    app.get(
        device_routes::DEVICES,
        with_service(&deps, |service, _, reply| async move {
            reply.send_json(&DevicesListResponse { devices: service.list_devices(None).await })
        }),
    );

    app.get(
        device_routes::LEASES,
        with_service(&deps, |service, request, reply| async move {
            let thread_id = request.query_str("threadId").filter(|id| !id.is_empty());
            reply.send_json(&DeviceLeasesResponse { leases: service.lease_summaries(thread_id.as_deref()) })
        }),
    );

    // The panel's picker: answers with the lease `starting`: placed, or still waiting for a host (`hostId: "pool"`, never blocking on the
    // pool's queue); the wait, the boot and their outcome arrive as `devices.lease` / `devices.lease.closed` events.
    app.post(
        device_routes::LEASES,
        with_service(&deps, |service, request, reply| async move {
            let parsed = parse_device_open_request(&body(&request)).map_err(invalid)?;
            let lease = service.open_queued(OpenLeaseRequest::from_panel(parsed)).await?;
            reply.code(201).send_json(&DeviceLeaseResponse { lease })
        }),
    );

    let lease = format!("{}/:leaseId", device_routes::LEASES);
    app.get(
        &lease,
        with_service(&deps, |service, request, reply| async move {
            let lease = service.lease(request.param("leaseId")).ok_or_else(no_such_lease)?;
            reply.send_json(&DeviceLeaseResponse { lease })
        }),
    );

    app.delete(
        &lease,
        with_service(&deps, |service, request, reply| async move {
            let shutdown = matches!(request.query_str("shutdown").as_deref(), Some("1" | "true"));
            let released = service.release_lease(request.param("leaseId"), DeviceLeaseCloseReason::User, ReleaseLeaseOptions { shutdown }).await;
            reply.send_json(&DeviceLeaseResponse { lease: released.ok_or_else(no_such_lease)? })
        }),
    );

    app.put(
        &format!("{lease}/controller"),
        with_service(&deps, |service, request, reply| async move {
            let parsed = parse_device_controller_request(&body(&request)).map_err(invalid)?;
            reply.send_json(&DeviceLeaseResponse { lease: service.set_controller(request.param("leaseId"), parsed.controller)? })
        }),
    );

    // The panel's buttons that are not hub input: the user's own (an agent's or external client's principal is refused: agents drive devices
    // through their tools, under the controller rules).
    app.post(
        &format!("{lease}/user-action"),
        with_service(&deps, |service, request, reply| async move {
            refuse_agents(&request, "Only a person uses the Device panel's buttons; agents use device_action.")?;
            let parsed = parse_device_user_action_request(&body(&request)).map_err(invalid)?;
            let abort = AbortController::new();
            let signal = abort.signal().clone();
            // The panel went away before the answer: stop what is still running on the device's behalf.
            let raw = reply.raw().clone();
            reply.raw().once_close(move || {
                if !raw.writable_finished() {
                    abort.abort();
                }
            });
            reply.send_json(&service.user_action(request.param("leaseId"), &parsed, &signal).await?)
        }),
    );

    // A lease's port forwards to its chat's project (Metro is added by itself when it runs).
    let forwards = format!("{lease}/forwards");
    app.get(
        &forwards,
        with_service(&deps, |service, request, reply| async move {
            reply.send_json(&DevicePortForwardsResponse { forwards: service.lease_forwards(request.param("leaseId"))? })
        }),
    );

    app.post(
        &forwards,
        with_service(&deps, |service, request, reply| async move {
            refuse_agents(&request, FORWARDS_ARE_A_PERSONS)?;
            let parsed = parse_add_forward_request(&body(&request)).map_err(invalid)?;
            reply.send_json(&DevicePortForwardsResponse { forwards: service.add_lease_forward(request.param("leaseId"), parsed).await? })
        }),
    );

    app.delete(
        &format!("{forwards}/:port"),
        with_service(&deps, |service, request, reply| async move {
            refuse_agents(&request, FORWARDS_ARE_A_PERSONS)?;
            let port = num::number(request.param("port"));
            if !num::is_integer(port) || !(1.0..=65_535.0).contains(&port) {
                return Err(invalid("The port must be a whole number from 1 to 65535."));
            }
            reply.send_json(&DevicePortForwardsResponse { forwards: service.remove_lease_forward(request.param("leaseId"), port as i64).await? })
        }),
    );

    app.get(
        &format!("{lease}/actions"),
        with_service(&deps, |service, request, reply| async move {
            let id = request.param("leaseId");
            service.lease(id).ok_or_else(no_such_lease)?;
            reply.send_json(&DeviceActionsResponse { lease_id: id.to_owned(), actions: service.actions(id) })
        }),
    );

    // A kept screenshot outlives its lease (a chat row's thumbnail), until the chat closes.
    app.get(
        DEVICE_SCREENSHOT_ROUTE_PATTERN,
        with_service(&deps, |service, request, reply| async move {
            let shot = service.screenshot(request.param("leaseId"), request.param("screenshotId")).await;
            let shot = shot.ok_or_else(|| refusal(Code::DeviceNotFound, "There is no such screenshot."))?;
            reply.header("content-type", shot.mime_type.as_str()).header("cache-control", "private, max-age=86400, immutable").send(shot.data)
        }),
    );

    // The fleet view's card image (`?token=` accepted on GET: `device_query_token_allowed`).
    app.get(
        DEVICE_THUMBNAIL_ROUTE_PATTERN,
        with_service(&deps, |service, request, reply| async move {
            let range = &DEVICE_THUMBNAIL_WIDTH;
            let asked = match request.query().0.get("w") {
                None => range.default as f64,
                // A repeated `w` is a list, which is no number.
                Some(raw) => match raw.as_str() {
                    Some("") => range.default as f64,
                    Some(raw) => num::number(raw),
                    None => f64::NAN,
                },
            };
            if !num::is_integer(asked) || asked < range.min as f64 || asked > range.max as f64 {
                return Err(invalid(format!("`w` must be a whole number from {} to {}.", range.min, range.max)));
            }
            let jpeg = service.thumbnail(request.param("leaseId"), asked as i64).await?;
            reply.header("content-type", "image/jpeg").header("cache-control", "no-store").send(jpeg)
        }),
    );

    app.get(
        device_routes::SETTINGS,
        with_service(&deps, |service, _, reply| async move { reply.send_json(&DevicesSettingsResponse { settings: service.settings() }) }),
    );

    app.put(
        device_routes::SETTINGS,
        with_service(&deps, |service, request, reply| async move {
            let parsed = parse_devices_settings_patch(&body(&request)).map_err(invalid)?;
            let settings = service.update_settings(&parsed).await.map_err(|error| match is_device_error(&error) {
                true => error,
                false => refusal(Code::Unavailable, error.message()),
            })?;
            reply.send_json(&DevicesSettingsResponse { settings })
        }),
    );

    app.get(
        "/api/devices/setup/:platform",
        with_service(&deps, |service, request, reply| async move {
            reply.send_json(&DeviceSetupResponse { job: service.setup_job(platform_of(&request)?) })
        }),
    );

    app.post(
        "/api/devices/setup/:platform",
        with_service(&deps, |service, request, reply| async move {
            let platform = platform_of(&request)?;
            let parsed = parse_device_setup_request(&body(&request)).map_err(invalid)?;
            let job = service.start_setup(platform, parsed.actions.as_deref(), parsed.host_id.as_deref())?;
            reply.code(202).send_json(&DeviceSetupResponse { job: Some(job) })
        }),
    );

    // The hub proxy (spec §8): the bearer hook already authenticated a remote request (the `Authorization` header only: no `?token=` here,
    // `device_query_token_allowed`); viewing a host's hub needs a live lease on it. Its own scope hands every body through raw, so the proxy
    // can stream it upstream; the proxy owns the allowlists and header rewriting.
    let _ = app.register(move |scope| async move {
        scope.remove_all_content_type_parsers();
        scope.add_content_type_parser("*", |_, payload| async move { Ok(payload) });
        let hub_proxy = deps.hub_proxy.clone();
        scope.all(
            DEVICE_HUB_ROUTE_PATTERN,
            with_service(&deps, move |service, request, reply| {
                let hub_proxy = hub_proxy.clone();
                async move {
                    let host_id = request.param("hostId").to_owned();
                    if service.hosts.get(&host_id).is_none() {
                        return Err(refusal(Code::HostNotFound, format!("There is no device host {host_id}.")));
                    }
                    if !service.host_has_lease(&host_id) {
                        return Err(refusal(Code::DeviceNotLeased, "No device on this host is leased."));
                    }
                    let origin = service.hub_origin(&host_id).filter(|origin| !origin.is_empty());
                    let origin = origin.ok_or_else(|| refusal(Code::Unavailable, "The device hub is not running."))?;
                    let target = HubProxyTarget {
                        origin,
                        hub_path: format!("/{}", request.param("*")),
                        search: hub_search(&request.url()),
                        token: service.hub_token(&host_id),
                        host_id,
                    };
                    hub_proxy().handle_http(&request, &reply, target).await
                }
            }),
        );
        Ok(())
    });
}

#[cfg(test)]
#[path = "http_routes_test.rs"]
mod http_routes_test;
