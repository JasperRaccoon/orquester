import "./styles/globals.css";

// Root
export { OrquesterApp } from "./OrquesterApp";

// Context
export type { WindowControls } from "./context/orquester-context";
export type {
  DesktopHost,
  DesktopNotificationRequest,
  DesktopNotificationTarget
} from "./lib/desktop-host";

// Connection layer
export {
  type Transporter,
  type TransportRequest,
  type TransportResponse,
  type BinaryBody,
  type StreamHandle,
  type StreamHandlers,
  buildQueryString
} from "./lib/transporter";
export type {
  HttpClient,
  HttpClientRequest,
  HttpClientResponse,
  HttpClientBytesResponse,
  HttpClientStreamHandlers,
  HttpClientStreamHandle
} from "./lib/http-client";
export { createLocalStorageAppConfigAdapter } from "./lib/app-config";

// Automated workflows — a notification's run (the web host hands its link / message here)
export {
  parseWorkflowDeepLink,
  parseWorkflowRunMessage,
  requestWorkflowDeepLink,
  stripWorkflowDeepLink
} from "./lib/workflows/deep-link";
// A session's notification (the web host hands its link / message here)
export {
  parseSessionDeepLink,
  parseSessionOpenMessage,
  requestSessionDeepLink,
  stripSessionDeepLink
} from "./lib/session-deep-link";

// Types
export type { UiConnection } from "./types";
