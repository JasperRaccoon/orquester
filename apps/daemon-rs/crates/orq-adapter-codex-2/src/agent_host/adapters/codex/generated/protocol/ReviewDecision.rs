//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ReviewDecision.ts
use serde::{Deserialize, Serialize};
use ::serde_json::Value;
use crate::agent_host::adapters::codex::generated::protocol::{ExecPolicyAmendment, NetworkPolicyAmendment};

/// User's decision in response to an ExecApprovalRequest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ReviewDecision {
    #[serde(rename = "approved")]
    Approved,
    #[serde(rename = "approved_execpolicy_amendment")]
    ApprovedExecpolicyAmendment {
        proposed_execpolicy_amendment: ExecPolicyAmendment,
    },
    #[serde(rename = "approved_for_session")]
    ApprovedForSession,
    #[serde(rename = "approved_mcp_policy_amendment")]
    ApprovedMcpPolicyAmendment,
    #[serde(rename = "network_policy_amendment")]
    NetworkPolicyAmendment {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        network_policy_amendment: NetworkPolicyAmendment,
    },
    #[serde(rename = "denied")]
    Denied {
        #[serde(default, deserialize_with = "orq_adapter_codex_1::lenient::field")]
        rejection: String,
    },
    #[serde(rename = "timed_out")]
    TimedOut,
    #[serde(rename = "abort")]
    Abort,
    /// A value this build does not know, as it came.
    #[serde(untagged)]
    Unrecognized(Value),
}
impl Default for ReviewDecision {
    fn default() -> Self {
        Self::Unrecognized(Value::Null)
    }
}
