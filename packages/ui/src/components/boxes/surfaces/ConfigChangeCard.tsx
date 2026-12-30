/**
 * Ephemeral AI VMs — a box → host config change set waiting for the owner:
 * every file the box changed in the agent's configuration, which of them are
 * executable, an expandable diff per file, and Approve / Deny
 * (`POST boxRoutes.configChange`). The daemon's list has no diffs: a card reads
 * its set's own when it comes on screen, and Approve waits for them. Shown in the chat whose turn made the
 * changes, or — for changes no turn made — in a dialog opened from the
 * project row ({@link ConfigChangesDialog}).
 *
 * Nothing is approved by default or by keyboard alone: Approve is a plain
 * button press, and the card never takes focus by itself.
 */

import React from "react";
import { ChevronRight, FileCog, ShieldAlert } from "lucide-react";
import type { BoxConfigChangeSet } from "@orquester/api";

import { useApi } from "../../../context/orquester-context";
import { ApiError } from "../../../lib/api-client";
import { cn } from "../../../lib/cn";
import { diffLineTones, type DiffLineTone } from "../../agent-chat/banners/approval-detail";
import { Badge, Button, Modal, ModalCloseButton } from "../../ui";
import { decideConfigChange, loadConfigChange } from "./box-data";
import {
  configChangeCard,
  configChangeDecisionFailure,
  configChangesIndicator,
  nextShownChangeIds
} from "./box-surfaces.logic";

const DIFF_TONE: Record<DiffLineTone, string> = {
  added: "text-ok-300",
  removed: "text-danger-300",
  meta: "text-neutral-500",
  context: "text-neutral-300"
};

export const ConfigChangeCard: React.FC<{
  change: BoxConfigChangeSet;
  /** Offered once the set is decided: takes the card off the list. */
  onDismiss?: () => void;
  className?: string;
}> = ({ change, onDismiss, className }) => {
  const api = useApi();
  const [submitting, setSubmitting] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);
  const [open, setOpen] = React.useState<ReadonlySet<string>>(() => new Set());
  // A double click must not send twice: this guard is synchronous.
  const inFlight = React.useRef(false);
  const model = configChangeCard(change, submitting);

  const [loadFailed, setLoadFailed] = React.useState(false);
  const [attempt, setAttempt] = React.useState(0);
  React.useEffect(() => {
    if (!model.diffsMissing) return;
    const controller = new AbortController();
    setLoadFailed(false);
    loadConfigChange(api, change.id, controller.signal).catch(() => {
      if (!controller.signal.aborted) setLoadFailed(true);
    });
    return () => controller.abort();
  }, [api, change.id, model.diffsMissing, attempt]);

  const decide = async (decision: "approve" | "deny"): Promise<void> => {
    if (inFlight.current) return;
    inFlight.current = true;
    setSubmitting(true);
    setError(null);
    try {
      await decideConfigChange(api, change.id, decision);
    } catch (failure) {
      setError(configChangeDecisionFailure(failure instanceof ApiError ? failure.status : null));
    } finally {
      inFlight.current = false;
      setSubmitting(false);
    }
  };

  const toggle = (path: string) =>
    setOpen((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });

  return (
    <div
      role="group"
      aria-label={model.title}
      data-box-config-change={change.id}
      data-state={change.state}
      className={cn("rounded-lg border border-neutral-700/70 bg-neutral-900 p-3 text-xs", className)}
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
        <FileCog size={14} aria-hidden className={cn("shrink-0", change.state === "pending" ? "text-warn" : "text-neutral-500")} />
        <span className="min-w-0 truncate text-ui font-medium text-neutral-50">{model.title}</span>
        <span className="ml-auto shrink-0 tabular-nums text-neutral-500">{model.summary}</span>
      </div>
      {change.state === "pending" ? (
        <p className="mt-1 text-pretty text-neutral-400">
          In effect in this VM until you decide. Approve writes the files to this host and every other VM; deny reverts
          the VM's copy.
        </p>
      ) : null}

      <ul className="mt-2.5 overflow-hidden rounded-md bg-neutral-950">
        {model.rows.map((row) => {
          const expanded = open.has(row.path);
          const expandable = row.diff !== null;
          const tones = expanded && row.diff !== null ? diffLineTones(row.diff) : [];
          return (
            <li key={row.path} className="min-w-0">
              <button
                type="button"
                aria-expanded={expandable ? expanded : undefined}
                disabled={!expandable && row.note === null}
                onClick={() => toggle(row.path)}
                className="flex min-h-8 w-full min-w-0 items-center gap-2 px-2.5 py-1 text-left transition-colors duration-150 can-hover:enabled:hover:bg-neutral-800/40 focus:outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
              >
                <ChevronRight
                  size={12}
                  aria-hidden
                  className={cn("shrink-0 text-neutral-500 transition-transform duration-150 motion-reduce:transition-none", !expandable && row.note === null && "invisible", expanded && "rotate-90")}
                />
                <span className="min-w-0 flex-1 font-mono text-xs text-neutral-200 [overflow-wrap:anywhere]">
                  {row.path}
                </span>
                {row.executable ? (
                  <Badge
                    tone="warn"
                    icon={<ShieldAlert size={10} aria-hidden />}
                    title="Runs code on this host once approved: a hook, an MCP server command, a plugin or skill script, or an executable file"
                  >
                    executable
                  </Badge>
                ) : null}
                <span className="shrink-0 text-neutral-500">{row.changeLabel}</span>
              </button>
              {expanded ? (
                <div className="pb-2 pl-[1.875rem] pr-2.5">
                  {row.diff !== null ? (
                    <pre
                      tabIndex={0}
                      role="region"
                      aria-label={`Changes to ${row.path}`}
                      className="max-h-72 select-text overflow-auto font-mono text-xs focus:outline-none focus-visible:ring-1 focus-visible:ring-accent"
                    >
                      {row.diff.split("\n").map((line, index) => (
                        <span key={index} className={cn("block whitespace-pre", DIFF_TONE[tones[index]!])}>
                          {line === "" ? " " : line}
                        </span>
                      ))}
                    </pre>
                  ) : null}
                  {row.note ? <p className="pt-1 text-neutral-500">{row.note}</p> : null}
                </div>
              ) : row.diff === null && row.note ? (
                <p className="pb-2 pl-[1.875rem] pr-2.5 text-neutral-500">{row.note}</p>
              ) : null}
            </li>
          );
        })}
      </ul>

      {model.diffsMissing ? (
        <div className="mt-2 flex items-center gap-2 text-neutral-400">
          <p className="min-w-0 flex-1" role="status">
            {loadFailed ? "The diffs could not be loaded." : "Loading the diffs…"}
          </p>
          {loadFailed ? (
            <Button size="sm" variant="ghost" onClick={() => setAttempt((count) => count + 1)}>
              Try again
            </Button>
          ) : null}
        </div>
      ) : null}

      {model.executableCount > 0 && change.state === "pending" ? (
        <p className="mt-2 flex items-start gap-1.5 text-warn">
          <ShieldAlert size={12} aria-hidden className="mt-0.5 shrink-0" />
          {model.executableCount === 1 ? "One file runs code" : `${model.executableCount} files run code`} on this host
          once approved. Read their diffs first.
        </p>
      ) : null}

      {model.outcome ? (
        <div className="mt-2 flex items-center gap-2">
          <p className="min-w-0 flex-1 text-neutral-400" role="status">
            {model.outcome}
          </p>
          {onDismiss ? (
            <Button size="sm" variant="ghost" onClick={onDismiss}>
              Dismiss
            </Button>
          ) : null}
        </div>
      ) : (
        <div className="mt-3 flex flex-wrap items-center justify-end gap-2">
          {error ? (
            <span role="alert" className="mr-auto min-w-0 flex-1 basis-40 text-danger">
              {error}
            </span>
          ) : null}
          <Button size="sm" variant="secondary" disabled={!model.canDecide} onClick={() => void decide("deny")}>
            Deny
          </Button>
          <Button size="sm" disabled={!model.canApprove} onClick={() => void decide("approve")}>
            Approve
          </Button>
        </div>
      )}
    </div>
  );
};

/**
 * The change sets a list shows ({@link nextShownChangeIds}): the pending ones
 * `isMine` picks, plus those decided while on screen until dismissed.
 */
export function useShownConfigChanges(
  all: readonly BoxConfigChangeSet[],
  isMine: (change: BoxConfigChangeSet) => boolean
): { shown: BoxConfigChangeSet[]; dismiss: (id: string) => void } {
  const [ids, setIds] = React.useState<readonly string[]>([]);
  const [dismissed, setDismissed] = React.useState<ReadonlySet<string>>(() => new Set());
  const pendingKey = all
    .filter((change) => change.state === "pending" && isMine(change))
    .map((change) => change.id)
    .join("\n");
  const knownKey = all.map((change) => change.id).join("\n");
  React.useEffect(() => {
    const pendingIds = pendingKey ? pendingKey.split("\n") : [];
    const known = new Set(knownKey ? knownKey.split("\n") : []);
    setIds((current) => nextShownChangeIds(current, pendingIds, known, dismissed));
  }, [pendingKey, knownKey, dismissed]);
  const shown = React.useMemo(
    () => ids.flatMap((id) => all.find((change) => change.id === id) ?? []),
    [ids, all]
  );
  const dismiss = React.useCallback((id: string) => setDismissed((current) => new Set(current).add(id)), []);
  return { shown, dismiss };
}

/**
 * The project row's pending config changes no chat turn made, in a dialog —
 * the same cards a chat shows; a decided one keeps its outcome until closed.
 */
export const ConfigChangesDialog: React.FC<{
  open: boolean;
  projectName: string;
  changes: readonly BoxConfigChangeSet[];
  onClose: () => void;
}> = ({ open, projectName, changes, onClose }) => {
  const pending = changes.filter((change) => change.state === "pending").length;
  return (
    <Modal open={open} onClose={onClose} className="max-h-[min(85dvh,100%)] max-w-2xl">
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex shrink-0 items-start justify-between gap-3 px-5 pb-3 pt-4">
          <span className="min-w-0">
            <span className="block text-read font-semibold text-neutral-50">
              {configChangesIndicator(pending) ?? "Config changes decided"}
            </span>
            <span className="block truncate text-xs text-neutral-400">{projectName}</span>
          </span>
          <ModalCloseButton onClose={onClose} />
        </div>
        <div className="min-h-0 flex-1 divide-y divide-neutral-800 overflow-auto px-5 pb-3">
          {changes.map((change) => (
            <ConfigChangeCard key={change.id} change={change} className="rounded-none border-x-0 border-b-0 bg-transparent px-0 py-4 first:border-t-0 first:pt-1" />
          ))}
        </div>
      </div>
    </Modal>
  );
};
