//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadRevertResponse.ts
use serde::{Deserialize, Serialize};
use orq_adapter_codex_1::agent_host::adapters::codex::generated::protocol::v2::Thread;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadRevertResponse {
    /// Updated loaded thread metadata. `turns` is always empty; hydrate retained history through
    /// `thread/turns/list`.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub thread: Thread,
    /// Opaque cursor for hydrating paginated turns backwards.
    ///
    /// Pass this as `cursor` to `thread/turns/list` with
    /// `sortDirection: "desc"`. The first page includes the turn identified by the cursor.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub turns_backwards_cursor: Option<String>,
    /// Opaque cursor for hydrating paginated items backwards.
    ///
    /// Pass this as `cursor` to `thread/items/list` with
    /// `sortDirection: "desc"`. The first page includes the item identified by the cursor.
    #[serde(deserialize_with = "orq_adapter_codex_1::lenient::field")]
    pub items_backwards_cursor: Option<String>,
}
