import React, { useEffect, useState, useSyncExternalStore } from "react";
import { AlertTriangle, ChevronDown, RefreshCw, WifiOff } from "lucide-react";
import { ORQUESTER_PROTOCOL_VERSION } from "@orquester/api";
import { useAppStore } from "../../store/app";
import { useOrquester } from "../../context/orquester-context";
import { useNow } from "../../lib/boxes/hooks";
import { getConnectionLog, subscribeConnectionLog } from "../../lib/connection/connection-log";
import { presentConnectionDiagnosis, type ConnectionDiagnosisInput } from "../../lib/connection/diagnosis.logic";
import { deviceOnline } from "../../lib/connection/failure";
import { CLIENT_BUILD } from "../../lib/connection/client-info";
import { wakeReconnects } from "../../lib/connection/backoff";
import { sessionChannelUrl } from "../../lib/transporters/ws-session-channel";
import { cn } from "../../lib/cn";
import { ActivityPulse } from "../ui/activity-pulse";
import { Button } from "../ui/button";
import { Toast, useLingering } from "./Toast";
import { ConnectionDiagnosisDetails } from "./ConnectionDiagnosisDetails";

/** `navigator.onLine`, re-rendering on change. */
function useOnline(): boolean {
  const [online, setOnline] = useState(deviceOnline);
  useEffect(() => {
    const update = () => setOnline(deviceOnline());
    window.addEventListener("online", update);
    window.addEventListener("offline", update);
    return () => {
      window.removeEventListener("online", update);
      window.removeEventListener("offline", update);
    };
  }, []);
  return online;
}

/** A reconnect that takes less than this is over before it can be read. */
const RECONNECTING_AFTER_MS = 1_000;

/** `value`, but true only once it has been for `delayMs`. */
function useSettled(value: boolean, delayMs: number): boolean {
  const [settled, setSettled] = useState(false);
  useEffect(() => {
    if (!value) return undefined;
    const timer = setTimeout(() => setSettled(true), delayMs);
    return () => {
      clearTimeout(timer);
      setSettled(false);
    };
  }, [value, delayMs]);
  return value && settled;
}

const sameOrigin = (endpoint: string): boolean => {
  try {
    return typeof window !== "undefined" && new URL(endpoint).origin === window.location.origin;
  } catch {
    return false;
  }
};

/** Everything the diagnosis reads, from the store, the connection log and the page. */
export function useConnectionDiagnosisInput(): ConnectionDiagnosisInput | null {
  const { runtime } = useOrquester();
  const status = useAppStore((s) => s.connectionStatus);
  const attempt = useAppStore((s) => s.reconnectAttempt);
  const connectionError = useAppStore((s) => s.connectionError);
  const api = useAppStore((s) => s.api);
  const connection = useAppStore((s) => s.connections.find((c) => c.id === s.activeConnectionId));
  const log = useSyncExternalStore(subscribeConnectionLog, getConnectionLog);
  const online = useOnline();
  // Re-evaluated every few seconds so the restart window and lockout countdowns move on.
  const now = useNow(5_000);
  if (!connection) {
    return null;
  }
  const http = api?.transportKind === "http";
  return {
    status,
    attempt,
    connectionError,
    log,
    serverLabel: connection.kind === "local" ? "The local daemon" : connection.name,
    endpoint: connection.endpoint,
    wsUrl: http ? sessionChannelUrl(connection.endpoint) : null,
    runtime,
    sameOrigin: runtime === "web" && sameOrigin(connection.endpoint),
    online,
    clientProtocol: ORQUESTER_PROTOCOL_VERSION,
    clientBuild: CLIENT_BUILD,
    now
  };
}

/**
 * Toast for connection trouble. While the client retries it shows the activity
 * pulse, the attempt and what the last failure was; when it gives up, what failed and
 * its fix (Retry, Sign in, Reload). Connected but degraded (WebSockets
 * blocked, a protocol mismatch) shows a dismissible warning, and so does a
 * server that now runs another build than this page (it was updated). Details opens the
 * steps, live checks and Copy diagnostics. Hidden during normal startup and
 * while the auth prompt is showing.
 *
 * Positioning belongs to {@link ToastStack} — this renders only its card.
 */
export const ConnectionStatusToast: React.FC = () => {
  const authPrompt = useAppStore((s) => s.authPrompt);
  const activeConnectionId = useAppStore((s) => s.activeConnectionId);
  const connect = useAppStore((s) => s.connect);
  const input = useConnectionDiagnosisInput();
  const [open, setOpen] = useState(false);
  const [dismissed, setDismissed] = useState<ReadonlySet<string>>(new Set());

  const diagnosis = input ? presentConnectionDiagnosis(input) : null;
  const reconnecting = useSettled(input?.status === "connecting" && input.attempt > 0, RECONNECTING_AFTER_MS);
  const errored = input?.status === "error";
  // What a dismissal hides: this warning on this server and, after an update, only that build's.
  const warningKey = diagnosis
    ? [activeConnectionId, diagnosis.kind, diagnosis.kind === "app-updated" ? input?.log.serverWebBuild : ""].join("\0")
    : "";
  const warning = diagnosis?.severity === "warn" && !dismissed.has(warningKey);
  const visible = !authPrompt && input !== null && (reconnecting || errored || warning);

  // A new problem starts collapsed.
  const key = visible ? `${diagnosis?.kind ?? ""}:${input?.status ?? ""}` : null;
  useEffect(() => setOpen(false), [key]);

  // Kept for a moment after it clears, so "reconnected" reads as the card leaving.
  const { shown, leaving } = useLingering(visible && input ? { input, diagnosis, reconnecting, errored, warning, warningKey } : null);
  if (!shown) {
    return null;
  }

  const runAction = (): void => {
    switch (shown.diagnosis?.action) {
      case "sign-in":
        // The existing sign-in path: the auth prompt for this connection.
        if (activeConnectionId) useAppStore.setState({ authPrompt: { connectionId: activeConnectionId } });
        return;
      case "reload":
        window.location.reload();
        return;
      default:
        // Given up: a fresh connect. Still retrying: run the pending retries now.
        if (shown.errored) void connect();
        else wakeReconnects();
    }
  };
  const actionLabel =
    shown.diagnosis?.action === "sign-in"
      ? "Sign in"
      : shown.diagnosis?.action === "reload"
        ? "Reload"
        : shown.errored
          ? "Retry"
          : shown.reconnecting
            ? "Retry now"
            : null;
  const warned = shown.warning ? shown.diagnosis : null;

  return (
    <Toast
      icon={
        shown.reconnecting ? (
          <ActivityPulse size={12} className="w-[15px] justify-center text-warn" />
        ) : warned?.kind === "app-updated" ? (
          <RefreshCw size={15} className="text-info" aria-hidden />
        ) : warned ? (
          <AlertTriangle size={15} className="text-warn" aria-hidden />
        ) : (
          <WifiOff size={15} className="text-danger" aria-hidden />
        )
      }
      title={
        shown.reconnecting ? (
          <>
            Reconnecting…{" "}
            <span className="font-normal tabular-nums text-neutral-400">attempt {shown.input.attempt}</span>
          </>
        ) : (
          (shown.diagnosis?.headline ?? "Disconnected")
        )
      }
      message={shown.reconnecting ? shown.diagnosis?.headline : null}
      aside={
        <Button
          variant="ghost"
          size="sm"
          className="gap-1 px-2 text-neutral-400"
          onClick={() => setOpen((value) => !value)}
          aria-expanded={open}
        >
          Details
          <ChevronDown
            size={12}
            aria-hidden
            className={cn("transition-transform duration-200 motion-reduce:transition-none", open && "rotate-180")}
          />
        </Button>
      }
      action={actionLabel ? { label: actionLabel, onClick: runAction } : null}
      onDismiss={warned ? () => setDismissed((keys) => new Set(keys).add(shown.warningKey)) : undefined}
      leaving={leaving}
    >
      {open && <ConnectionDiagnosisDetails input={shown.input} diagnosis={shown.diagnosis} />}
    </Toast>
  );
};
