import "./styles/globals.css";

// Root
export { OrquesterApp, type OrquesterAppProps } from "./OrquesterApp";

// Context
export {
  OrquesterProvider,
  useOrquester,
  useApi,
  type OrquesterContextValue,
  type WindowControls
} from "./context/orquester-context";
export type {
  DesktopHost,
  DesktopMenuAction,
  DesktopNotificationRequest,
  DesktopNotificationTarget
} from "./lib/desktop-host";

// Connection layer
export {
  type Transporter,
  type TransportRequest,
  type TransportResponse,
  type TransportMethod,
  type BinaryBody,
  type StreamHandle,
  type StreamHandlers,
  buildQueryString
} from "./lib/transporter";
export {
  FetchHttpClient,
  type HttpClient,
  type HttpClientRequest,
  type HttpClientResponse,
  type HttpClientBytesResponse,
  type HttpClientStreamHandlers,
  type HttpClientStreamHandle
} from "./lib/http-client";
export {
  createLocalStorageAppConfigAdapter,
  type AppConfigAdapter
} from "./lib/app-config";

// Automated workflows — a notification's run (the web host hands its link / message here)
export {
  parseWorkflowDeepLink,
  parseWorkflowRunMessage,
  requestWorkflowDeepLink,
  stripWorkflowDeepLink,
  WORKFLOW_RUN_MESSAGE,
  type WorkflowDeepLink
} from "./lib/workflows/deep-link";
// A session's notification (the web host hands its link / message here)
export {
  parseSessionDeepLink,
  parseSessionOpenMessage,
  requestSessionDeepLink,
  stripSessionDeepLink,
  SESSION_OPEN_MESSAGE,
  type SessionDeepLink
} from "./lib/session-deep-link";

// Types
export type { UiConnection } from "./types";
