//! Port of apps/daemon/src/agent-chat/box-host-routes.ts
//!
//! Ephemeral AI VMs: the daemon's socket-only route the agent host calls around a box CLI's life
//! (`daemon_routes_for_host::BOX_SYNC`, spec 2026-10-19 §8.3, §8.5): the config sync before every CLI start, the transcript push
//! before a resume, the transcript mirror and the config-change set after every turn, and the mark of every turn's start. The
//! implementations are the sync track's (`BoxConfigSync`, `BoxTranscriptSync`); this only carries the agent host's calls.
//!
//! Registered ONLY on the unix-socket app, never on remote HTTP, and it requires the agent host's own bearer besides. Every path
//! in a body is a HOST path. A failure answers `{code, message}`.
use fastify::{Fastify, Payload};
use orq_agent_host_support_1::agent_host::host_protocol::{BoxSyncRequest, BoxTranscriptRef, daemon_routes_for_host};
use orq_boxes_1::boxes::contracts::{BoxConfigSync, BoxEnsureSyncedOptions, BoxSyncAgent, BoxSyncScope, BoxTranscriptSync};
use rt::abort::AbortController;
use rt::console::Logger;
use rt::str16;
use serde_json::{Value, json};
use std::rc::Rc;

/// What [`register_box_host_routes`] needs.
#[derive(Clone)]
pub struct BoxHostRoutesDeps {
    /// The request's `authorization` header: true only for the agent host's own bearer.
    pub authorize_host: Rc<dyn Fn(Option<&str>) -> bool>,
    pub sync: Rc<dyn BoxConfigSync>,
    pub transcripts: Rc<dyn BoxTranscriptSync>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The body, field-wise; `None` for anything that is not one.
pub fn parse_box_sync_request(body: &Value) -> Option<BoxSyncRequest> {
    let body = body.as_object()?;
    let box_id = body.get("boxId")?.as_str().filter(|id| rt::re!("^[A-Za-z0-9._-]{1,128}$").test(id))?.to_owned();
    match body.get("op")?.as_str()? {
        "ensureSynced" => {
            let scope = body.get("scope")?.as_object()?;
            let agent = agent_of(scope.get("agent"))?;
            let config_roots = scope.get("configRoots")?.as_array().filter(|roots| roots.len() <= 16)?;
            let config_roots = config_roots.iter().map(|root| absolute_host_path(Some(root))).collect::<Option<Vec<_>>>()?;
            let thread_id = nullable_id(scope.get("threadId"))?;
            Some(BoxSyncRequest::EnsureSynced { box_id, scope: BoxSyncScope { agent, config_roots, thread_id } })
        }
        op @ ("pushForResume" | "pullAfterTurn") => {
            let transcript = parse_transcript(body.get("transcript"))?;
            Some(match op {
                "pushForResume" => BoxSyncRequest::PushForResume { box_id, transcript },
                _ => BoxSyncRequest::PullAfterTurn { box_id, transcript },
            })
        }
        op @ ("turnEnded" | "turnStarted") => {
            let thread_id = nullable_id(body.get("threadId"))??;
            Some(match op {
                "turnEnded" => BoxSyncRequest::TurnEnded { box_id, thread_id },
                _ => BoxSyncRequest::TurnStarted { box_id, thread_id },
            })
        }
        _ => None,
    }
}

fn agent_of(value: Option<&Value>) -> Option<BoxSyncAgent> {
    BoxSyncAgent::from_name(value?.as_str()?)
}

fn absolute_host_path(value: Option<&Value>) -> Option<String> {
    let path = value?.as_str()?;
    (path.starts_with('/') && str16::len(path) < 4096 && !path.contains('\0')).then(|| path.to_owned())
}

/// `Some(None)` for `null`, `Some(Some(_))` for a string of 1 to 256 characters, `None` for anything else.
fn nullable_id(value: Option<&Value>) -> Option<Option<String>> {
    match value? {
        Value::Null => Some(None),
        Value::String(id) if !id.is_empty() && str16::len(id) <= 256 => Some(Some(id.clone())),
        _ => None,
    }
}

fn parse_transcript(value: Option<&Value>) -> Option<BoxTranscriptRef> {
    let value = value?.as_object()?;
    Some(BoxTranscriptRef {
        agent: agent_of(value.get("agent"))?,
        config_root: absolute_host_path(value.get("configRoot"))?,
        cwd: absolute_host_path(value.get("cwd"))?,
        session_ref: nullable_id(value.get("sessionRef"))?,
    })
}

/// `POST daemon_routes_for_host::BOX_SYNC` on the unix-socket app.
pub fn register_box_host_routes(app: &Fastify, deps: BoxHostRoutesDeps) {
    let deps = Rc::new(deps);
    app.post(daemon_routes_for_host::BOX_SYNC, move |request, reply| {
        let deps = deps.clone();
        async move {
            let refuse = |status: i64, code: &str, message: &str| {
                reply.code(status).send_json(&json!({ "code": code, "message": message }))
            };
            if !(deps.authorize_host)(request.header("authorization").as_deref()) {
                return refuse(401, "UNAUTHORIZED", "Only the agent host may sync a box launch.");
            }
            let Some(body) = request.body_value().as_ref().and_then(parse_box_sync_request) else {
                return refuse(400, "INVALID_ARGUMENT", "Not a box sync request.");
            };
            // The agent host going away ends the wait. `close` on the response, not the request: a request's `close` fires as
            // soon as its body has been read.
            let gone = AbortController::new();
            let on_close = {
                let (gone, reply) = (gone.clone(), reply.clone());
                reply.clone().raw().once_close(move || {
                    if !reply.raw().writable_ended() {
                        gone.abort();
                    }
                })
            };
            let result = match &body {
                BoxSyncRequest::EnsureSynced { box_id, scope } => {
                    deps.sync.ensure_synced(box_id, scope, gone.signal(), BoxEnsureSyncedOptions::default()).await
                }
                BoxSyncRequest::PushForResume { box_id, transcript } => {
                    deps.transcripts.push_for_resume(box_id, transcript, gone.signal()).await
                }
                BoxSyncRequest::PullAfterTurn { box_id, transcript } => {
                    deps.transcripts.pull_after_turn(box_id, transcript, gone.signal()).await
                }
                BoxSyncRequest::TurnEnded { box_id, thread_id } => deps.sync.turn_ended(box_id, thread_id).await,
                // In memory only, so it needs no box link. A sync without the hook groups by the debounce.
                BoxSyncRequest::TurnStarted { box_id, thread_id } => deps.sync.turn_started(box_id, thread_id),
            };
            on_close.off();
            let Err(error) = result else { return reply.code(204).send(Payload::Undefined) };
            if let Some(logger) = &deps.logger {
                logger.warn(&format!("boxes: the agent host's {} for {} failed {}", body.op(), body.box_id(), error.message()));
            }
            let code = error.code();
            refuse(if code == Some("BOX_NOT_READY") { 409 } else { 500 }, code.unwrap_or("BOX_SYNC_FAILED"), error.message())
        }
    });
}

#[cfg(test)]
#[path = "box_host_routes_test.rs"]
mod box_host_routes_test;
