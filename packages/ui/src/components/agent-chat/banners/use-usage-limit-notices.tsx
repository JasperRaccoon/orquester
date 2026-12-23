import React from "react";
import { cn } from "../../../lib/cn";
import { ArrowLeftRight, Gauge } from "lucide-react";
import type { AgentAccount, SessionSummary } from "@orquester/api";

import { ApiError, type ApiClient } from "../../../lib/api-client";
import { limitFailoverText, usageLimitBannerModel } from "../../../lib/agent-chat/usage-limit.logic";
import { Button } from "../../ui/button";
import { CARD_DECISION } from "./card-parts";
import type { DockNotice } from "./ChatBannerDock";

/** How often the countdown is redrawn: it shows minutes, so a few redraws a minute keep it exact. */
const COUNTDOWN_TICK_MS = 10_000;

/** `Date.now()`, redrawn every {@link COUNTDOWN_TICK_MS} while `live`. */
function useCountdownNow(live: boolean): number {
  const [now, setNow] = React.useState(() => Date.now());
  React.useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), COUNTDOWN_TICK_MS);
    return () => clearInterval(id);
  }, [live]);
  return now;
}

function newCommandId(): string {
  const cryptoRef = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (cryptoRef?.randomUUID) return cryptoRef.randomUUID();
  return `id-${Math.random().toString(36).slice(2)}-${Date.now().toString(36)}`;
}

type Pending = "toggle" | "resume" | "switch" | null;

/**
 * The usage-limit notices of one chat, for the banner dock (`ChatBannerDock`'s `notices`):
 *
 * - while the chat is limited (`SessionSummary.usageLimit`): "Usage limit reached on <account>"
 *   with where the automatic resume stands and a live countdown, and its actions — cancel or
 *   re-arm the automatic resume, resume now, and switch account & continue when another account
 *   of the agent exists. It leaves by itself once the chat resumes or the user sends (the daemon
 *   clears the state);
 * - after an account switch (`SessionSummary.limitFailover`): a dismissible "Switched to <account>".
 *
 * Each action keeps its own `commandId` across a retry of the same click, so a resend after a
 * dropped answer never sends twice.
 */
export function useUsageLimitNotices(input: {
  session: Pick<SessionSummary, "id" | "refId" | "usageLimit" | "limitFailover">;
  api: Pick<ApiClient, "setUsageLimitAutoResume" | "resumeLimitedChat" | "switchLimitedChat" | "dismissLimitFailover">;
  accounts: readonly AgentAccount[] | undefined;
}): DockNotice[] {
  const { session, api, accounts } = input;
  const state = session.usageLimit ?? null;
  const failover = session.limitFailover ?? null;
  const live = state !== null && (state.autoResume === "armed" || state.autoResume === "off");
  const now = useCountdownNow(live);
  const [pending, setPending] = React.useState<Pending>(null);
  const [error, setError] = React.useState<string | null>(null);
  const commandIds = React.useRef<{ resume?: string; switch?: string }>({});

  // A new limit (or none) starts clean: no error from the last one, fresh command ids.
  const limitKey = state ? `${state.noticeId}:${state.turnId ?? ""}` : "";
  React.useEffect(() => {
    setError(null);
    setPending(null);
    commandIds.current = {};
  }, [limitKey, session.id]);

  const run = React.useCallback(
    async (kind: Exclude<Pending, null>, action: () => Promise<unknown>): Promise<void> => {
      setPending(kind);
      setError(null);
      try {
        await action();
        if (kind !== "toggle") commandIds.current = {};
      } catch (failure) {
        const message = failure instanceof ApiError ? failure.serverMessage : null;
        setError(message ?? "The action failed. Try again.");
        // A refusal is final for that command id; a transport failure keeps it for the retry.
        if (failure instanceof ApiError && failure.status !== 503) commandIds.current = {};
      } finally {
        setPending(null);
      }
    },
    []
  );

  return React.useMemo(() => {
    const notices: DockNotice[] = [];
    if (state) {
      const model = usageLimitBannerModel({ state, refId: session.refId, accounts, now });
      const disabled = model.busy || pending !== null;
      const toggle = model.toggle;
      notices.push({
        id: `usage-limit:${session.id}`,
        variant: "warning",
        priority: "urgent",
        icon: <Gauge size={15} aria-hidden />,
        title: <span title={model.tooltip}>{model.title}</span>,
        description: (
          <span className="ac-tabular" aria-live="polite">
            {/* The model joins it to the title with a dot; here it stands on its own. */}
            {model.detail.replace(/^· /, "")}
          </span>
        ),
        body: (
          <div className="flex min-w-0 flex-col gap-2">
            {/* The way on is last and the only accent; the automatic resume, a setting more than an answer, stays apart. */}
            <div className="flex flex-wrap items-center justify-end gap-2">
              {toggle ? (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={disabled}
                  className="-ml-2.5 mr-auto shrink-0 coarse:-ml-3.5"
                  onClick={() => void run("toggle", () => api.setUsageLimitAutoResume(session.id, toggle.armed))}
                >
                  {pending === "toggle" ? "Saving…" : toggle.label}
                </Button>
              ) : null}
              {model.canSwitch ? (
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  disabled={disabled}
                  className={cn(CARD_DECISION, "flex-auto whitespace-nowrap")}
                  onClick={() => {
                    const commandId = (commandIds.current.switch ??= newCommandId());
                    void run("switch", () => api.switchLimitedChat(session.id, { commandId }));
                  }}
                >
                  <ArrowLeftRight size={13} aria-hidden className="shrink-0" />
                  {pending === "switch" || (model.busy && state.action?.kind === "switch") ? "Switching…" : "Switch account & continue"}
                </Button>
              ) : null}
              <Button
                type="button"
                size="sm"
                disabled={disabled}
                className={cn(CARD_DECISION, "flex-auto whitespace-nowrap")}
                onClick={() => {
                  const commandId = (commandIds.current.resume ??= newCommandId());
                  void run("resume", () => api.resumeLimitedChat(session.id, commandId));
                }}
              >
                {pending === "resume" || (model.busy && state.action?.kind !== "switch") ? "Resuming…" : "Resume now"}
              </Button>
            </div>
            {error ? (
              <p role="alert" className="text-xs text-danger-300 [overflow-wrap:anywhere]">
                {error}
              </p>
            ) : null}
          </div>
        )
      });
    }
    if (failover) {
      const text = limitFailoverText(failover, accounts);
      notices.push({
        id: `limit-failover:${session.id}:${failover.at}`,
        variant: "info",
        icon: <ArrowLeftRight size={15} aria-hidden />,
        title: text.title,
        description: text.detail,
        onDismiss: () => {
          void api.dismissLimitFailover(session.id).catch(() => {
            /* the notice comes back with the next summary; nothing else to undo */
          });
        }
      });
    }
    return notices;
  }, [accounts, api, error, failover, now, pending, run, session.id, session.refId, state]);
}
