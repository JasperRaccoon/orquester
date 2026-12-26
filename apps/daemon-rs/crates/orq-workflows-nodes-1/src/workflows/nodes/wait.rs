//! Port of apps/daemon/src/workflows/nodes/wait.ts
//!
//! The Wait block (spec §4): a duration, or the next HH:MM in a time zone; at most 7 days. Resumable through the `timer` `WaitingOn`:
//! a restart re-arms at the same wall-clock instant. The output is the input, passed through.
use async_trait::async_trait;
use orq_api_5::api_pkg::{WORKFLOW_LIMITS, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowNodeType, next_schedule_run};
use orq_config_3::config_pkg::WaitConfig;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult, NodeRunPatch, TimerPurpose, TimerWait, WaitingOn};
use orq_workflows_2::workflows::run_context::sleep_until;
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::{Error, Result, num};
use std::rc::Rc;

/// `createWaitExecutor`'s object.
struct WaitExecutor;

#[async_trait(?Send)]
impl NodeExecutor for WaitExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Wait
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        let clock = &ctx.services.clock;
        let now = clock.now();
        let until = if let Some(WaitingOn::Timer(wait)) = &ctx.resume_from {
            Date::parse(&wait.until)
        } else {
            let config = ctx.config::<WaitConfig>()?;
            let after = |minutes: f64| {
                let max_ms = WORKFLOW_LIMITS.wait_max_minutes as f64 * 60_000.0;
                // `Math.max` and `Math.min` keep a NaN.
                Date::new(now.get_time() + if minutes.is_nan() { minutes } else { (minutes.max(0.0) * 60_000.0).min(max_ms) })
            };
            let until = match &config {
                WaitConfig::Duration { minutes, .. } => after(*minutes),
                WaitConfig::Other(Value::Null) => return Err(Error::type_error("Cannot read properties of undefined (reading 'kind')")),
                WaitConfig::Other(config) if json::get_str(config, &["kind"]) == Some("duration") => {
                    after(config.get("minutes").map_or(f64::NAN, num::number_value))
                }
                // Every kind but `duration` reads as `until`.
                WaitConfig::Until { .. } | WaitConfig::Other(_) => {
                    let (time, timezone) = match &config {
                        WaitConfig::Until { time, timezone, .. } => (Some(time.as_str()), timezone.as_deref()),
                        WaitConfig::Other(config) => (json::get_str(config, &["time"]), json::get_str(config, &["timezone"])),
                        WaitConfig::Duration { .. } => (None, None),
                    };
                    let time = time.ok_or_else(|| Error::type_error("Cannot read properties of undefined (reading 'split')"))?;
                    let mut parts = time.split(':').map(|part| num::to_string(num::number(part)));
                    let mut part = || parts.next().unwrap_or_else(|| "undefined".to_owned());
                    let (hh, mm) = (part(), part());
                    let time_zone = timezone.unwrap_or(&ctx.workflow.settings.timezone);
                    let Some(next) = next_schedule_run(&format!("{mm} {hh} * * *"), time_zone, Some(now)) else {
                        let message = format!("Cannot compute the next {time} in {time_zone}.");
                        return Ok(NodeResult::failed(WorkflowBlockError::new(WorkflowBlockErrorKind::Validation, message)));
                    };
                    Date::parse(&next)
                }
            };
            let wait = TimerWait { until: until.to_iso_string()?, purpose: TimerPurpose::Wait, extra: Map::new() };
            ctx.set_waiting_on(Some(wait.into())).await?;
            until
        };
        ctx.update(NodeRunPatch { waiting_until: Some(Some(until.to_iso_string()?)), ..NodeRunPatch::default() });
        if !sleep_until(clock, until, &ctx.signal).await {
            return Ok(NodeResult::Cancelled);
        }
        ctx.set_waiting_on(None).await?;
        Ok(NodeResult::succeeded(ctx.expression_context().input.unwrap_or(Value::Null)))
    }
}

/// The executor of the Wait block.
pub fn create_wait_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(WaitExecutor)
}
