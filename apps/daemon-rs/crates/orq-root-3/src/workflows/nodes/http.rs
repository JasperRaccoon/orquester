//! Port of apps/daemon/src/workflows/nodes/http.ts
//!
//! Automated workflows, the HTTP block (spec §4, §5.9). Global `fetch`; method, URL, query, headers and body are templates (secrets
//! allowed). The response body is read as a stream and refused past `maxHttpBodyBytes`; JSON responses are parsed. A status outside
//! `successStatuses` fails the block with `http_status` and the response still attached (the failure edge can read it). After a
//! restart a GET/HEAD is re-issued; any other method fails `interrupted` (retryable by policy).
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createHttpExecutor`'s object.
struct HttpExecutor;

#[async_trait(?Send)]
impl NodeExecutor for HttpExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Http
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!("{}", ctx.run_id)
    }
}

/// The executor of the HTTP block.
pub fn create_http_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(HttpExecutor)
}
