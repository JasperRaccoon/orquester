/**
 * Agent host — the server package.
 *
 * `http-server.ts` is the unix-socket HTTP API the daemon proxies;
 * `stream.ts` is the long-lived NDJSON response; `extra-routes.ts` holds
 * the two host↔daemon internals the shared route table does not carry.
 */

export {
  createAgentHostServer,
  type AgentHostServer,
  type AgentHostServerOptions
} from "./http-server.ts";
export {
  createThreadStream,
  type ThreadStream,
  type ThreadStreamOptions
} from "./stream.ts";
export {
  agentHostExtraRoutes,
  type AgentHostPendingRequest,
  type AgentHostThreadSummary,
  type AgentHostThreadUsageLimits,
  type AttachmentPathResponse
} from "./extra-routes.ts";
