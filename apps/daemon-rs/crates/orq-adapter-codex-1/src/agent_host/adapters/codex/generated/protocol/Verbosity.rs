//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/Verbosity.ts
use serde::{Deserialize, Serialize};

crate::string_enum! {
    /// Controls output length/detail on GPT-5 models via the Responses API.
    /// Serialized with lowercase values to match the OpenAI API.
    pub enum Verbosity {
        Low = "low",
        Medium = "medium",
        High = "high",
    }
}
