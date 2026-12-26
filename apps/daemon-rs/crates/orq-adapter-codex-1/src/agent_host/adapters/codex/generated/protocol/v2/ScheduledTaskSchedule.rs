//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ScheduledTaskSchedule.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::v2::ScheduledTaskWeekday;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum ScheduledTaskSchedule {
    #[serde(rename = "hourly")]
    Hourly {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        interval_hours: i64,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        days: Option<Vec<ScheduledTaskWeekday>>,
    },
    #[serde(rename = "daily")]
    Daily {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        time: String,
    },
    #[serde(rename = "weekdays")]
    Weekdays {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        time: String,
    },
    #[serde(rename = "weekly")]
    Weekly {
        #[serde(default, deserialize_with = "crate::lenient::field")]
        days: Vec<ScheduledTaskWeekday>,
        #[serde(default, deserialize_with = "crate::lenient::field")]
        time: String,
    },
    /// A `type` this build does not know, or a member that does not read as its own: the object as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ScheduledTaskSchedule {
    fn default() -> Self {
        Self::Unrecognized(Value::Object(Default::default()))
    }
}
