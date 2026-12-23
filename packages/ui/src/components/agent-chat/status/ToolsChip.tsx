/**
 * The chat's Tools chip (unified MCP §7.6): every Orquester tool is available in every chat, so
 * the chip shows the grants that apply to this chat — one click away, each revocable — and, for a
 * chat a workflow runs, that it has no Admin tools.
 *
 * Renders nothing until the daemon answered, and nothing at all for a daemon without the route.
 * A click opens the panel (a dialog of plain controls, like the goal chip); it never opens by
 * itself and never takes focus unless opened.
 */

import React from "react";
import { Wrench } from "lucide-react";
import type { ThreadAgentToolsResponse } from "@orquester/api";

import { dismissWhenChatTabLeaves } from "../../../lib/agent-chat-active-tab";
import { useThreadAgentTools } from "../../../lib/agent-tools/hooks";
import { failureMessage, revokeAgentToolGrant, revokeAgentToolGrants } from "../../../lib/agent-tools/store";
import { useAppStore } from "../../../store/app";
import { Dropdown } from "../../ui/dropdown";
import { describeGrant } from "../../settings/agent-tools-settings.logic";
import { deriveToolsChip } from "./tools-chip";

const TRIGGER_CLASS = "min-w-0 shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent";

const LINK =
  "shrink-0 rounded-md px-1.5 py-0.5 text-xs text-neutral-400 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100 coarse:px-3 coarse:py-2.5 " +
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent disabled:opacity-40";

export function ToolsChip({ sessionId }: { sessionId: string }): React.ReactElement | null {
  const entry = useThreadAgentTools(sessionId);
  const dismissOn = React.useMemo(() => dismissWhenChatTabLeaves(sessionId), [sessionId]);
  if (entry.unsupported || entry.data === null) return null;
  return <ToolsChipView sessionId={sessionId} data={entry.data} dismissOn={dismissOn} />;
}

/** The chip for loaded data. */
function ToolsChipView({
  sessionId,
  data,
  dismissOn
}: {
  sessionId: string;
  data: ThreadAgentToolsResponse;
  dismissOn?: (dismiss: () => void) => () => void;
}): React.ReactElement {
  const model = deriveToolsChip(data);
  return (
    <Dropdown
      align="right"
      width="w-80"
      className="p-0"
      triggerClassName={TRIGGER_CLASS}
      role="dialog"
      ariaLabel="Tools in this chat"
      focusOnOpen
      dismissOn={dismissOn}
      trigger={
        <span
          title={model.title}
          data-tools-chip={sessionId}
          className="ac-press inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-neutral-500 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-200 coarse:h-9 coarse:min-w-9 coarse:justify-center coarse:px-2"
        >
          <Wrench size={12} aria-hidden className="shrink-0" />
          {/* With nothing granted there is nothing to count: the icon opens the panel. */}
          {model.grantCount > 0 ? <span aria-hidden className="tabular-nums">{model.grantCount}</span> : null}
          <span className="sr-only">{model.ariaLabel}</span>
        </span>
      }
    >
      <ToolsPanel sessionId={sessionId} data={data} />
    </Dropdown>
  );
}

function ToolsPanel({ sessionId, data }: { sessionId: string; data: ThreadAgentToolsResponse }): React.ReactElement {
  const api = useAppStore((state) => state.api);
  const sessions = useAppStore((state) => state.sessions);
  const [busy, setBusy] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const model = deriveToolsChip(data);

  const run = (action: () => Promise<unknown>): void => {
    if (busy) return;
    setBusy(true);
    setError(null);
    action()
      .catch((failure: unknown) => setError(failureMessage(failure) ?? "The change did not go through. Try again."))
      .finally(() => setBusy(false));
  };

  const titleOf = (threadId: string): string | null => sessions.find((session) => session.id === threadId)?.title ?? null;
  const grants = data.grants.map((grant) => describeGrant(grant, titleOf, sessionId));
  const chatGrants = data.grants.filter((grant) => grant.scope === "chat" && grant.threadId === sessionId).length;

  return (
    <div className="flex max-h-[70dvh] flex-col gap-2 overflow-y-auto overscroll-contain p-3 text-xs" data-tools-panel={sessionId}>
      <p className="text-xs text-neutral-400">
        Every Orquester tool is available in this chat. Admin tools ask for your approval with a card.
      </p>
      {model.note ? <p className="text-xs text-warn">{model.note}</p> : null}

      <div className="border-t border-neutral-800 pt-2.5">
        <div className="mb-1 flex items-center justify-between gap-2">
          <span className="font-medium text-neutral-400">Grants</span>
          {chatGrants > 0 ? (
            <button type="button" className={LINK} disabled={busy || !api} onClick={() => api && run(() => revokeAgentToolGrants(api, sessionId))}>
              Revoke this chat's
            </button>
          ) : null}
        </div>
        {grants.length === 0 ? (
          <p className="text-xs text-neutral-400">None: every approval-gated call asks.</p>
        ) : (
          <ul className="flex flex-col gap-1.5" aria-label="Grants">
            {grants.map((grant) => (
              <li key={grant.id} className="flex min-w-0 items-center justify-between gap-2" data-grant-id={grant.id}>
                <span className="min-w-0">
                  <span className="block truncate text-ui text-neutral-100">{grant.what}</span>
                  <span className="block truncate text-xs text-neutral-400">
                    {grant.where}
                    {grant.detail ? ` · ${grant.detail}` : ""}
                  </span>
                </span>
                <button
                  type="button"
                  className={LINK}
                  disabled={busy || !api}
                  onClick={() => api && run(() => revokeAgentToolGrant(api, grant.id))}
                >
                  Revoke
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>

      {error ? (
        <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      ) : null}
    </div>
  );
}
