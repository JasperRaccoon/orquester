import React, { useEffect, useState } from "react";
import { CheckCircle2, ChevronDown, Circle, Loader2, MinusCircle, ScrollText, Server, XCircle } from "lucide-react";
import type { BoxSetupStepState, BoxSummary } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { useAppStore } from "../../../store/app";
import { boxesErrorText } from "../../../lib/boxes/errors";
import { useNow } from "../../../lib/boxes/hooks";
import { destroyBox, useBoxes, useBoxesLoaded, useBoxesTotals } from "../../../lib/boxes/store";
import { ActivityPulse, Button, ConfirmDialog, Modal, ModalCloseButton, Skeleton } from "../../ui";
import { EmptyState, RowsSkeleton, SettingsSection } from "../../settings/primitives";
import { LentAccountsSection } from "../surfaces/LentAccountsSection";
import { StateBadge } from "./bits";
import {
  boxCostLine,
  boxCountdown,
  boxOwner,
  boxStateView,
  boxTitle,
  canDestroyBox,
  destroyBoxLabel,
  listedBoxes,
  setupProgress
} from "./boxes-list.logic";
import { totalsLine } from "./providers.logic";

const STEP_ICON: Record<BoxSetupStepState, React.ReactNode> = {
  pending: <Circle size={12} className="text-neutral-600" />,
  running: <ActivityPulse active size={10} />,
  done: <CheckCircle2 size={12} className="text-ok" />,
  failed: <XCircle size={12} className="text-danger" />,
  skipped: <MinusCircle size={12} className="text-neutral-500" />
};

/** Countdowns and costs move once a minute (a display tick). */
const TICK_MS = 60_000;

/** Every live box and the recently destroyed ones; `runningOnly` (the plugin is off) leaves the destroyed ones out. */
export const BoxesList: React.FC<{ runningOnly?: boolean }> = ({ runningOnly = false }) => {
  const boxes = useBoxes();
  const loaded = useBoxesLoaded();
  const line = totalsLine(useBoxesTotals());
  const now = useNow(TICK_MS);
  const listed = listedBoxes(boxes, now, runningOnly);
  const [logFor, setLogFor] = useState<BoxSummary | null>(null);
  const [confirmDestroy, setConfirmDestroy] = useState<BoxSummary | null>(null);
  const [destroying, setDestroying] = useState<string | null>(null);
  const [error, setError] = useState<{ boxId: string; message: string } | null>(null);
  const api = useAppStore((s) => s.api);

  const destroy = async (box: BoxSummary) => {
    if (!api) return;
    setDestroying(box.id);
    setError(null);
    try {
      await destroyBox(api, box.id);
    } catch (err) {
      setError({ boxId: box.id, message: boxesErrorText(err, "Could not destroy the box.") });
    } finally {
      setDestroying(null);
    }
  };

  return (
    <SettingsSection
      title="Boxes"
      description="Costs are estimates: uptime × the hourly price at creation."
      actions={line ? <span className="text-xs tabular-nums text-neutral-400">{line}</span> : undefined}
    >
      {!loaded ? (
        <RowsSkeleton rows={2} label="Loading boxes" />
      ) : listed.length === 0 ? (
        <EmptyState
          icon={<Server size={18} />}
          title="No boxes"
          description="Choose a box under Runs on when you create a project, or let an agent rent one for a task."
        />
      ) : (
        <ul aria-label="Boxes" className="divide-y divide-neutral-800/80">
          {listed.map((box) => (
            <BoxRow
              key={box.id}
              box={box}
              now={now}
              destroying={destroying === box.id}
              error={error?.boxId === box.id ? error.message : null}
              onViewLog={() => setLogFor(box)}
              onDestroy={() => setConfirmDestroy(box)}
            />
          ))}
        </ul>
      )}

      <ConfirmDialog
        open={confirmDestroy !== null}
        title={confirmDestroy?.provider === "byo" ? "Give this machine back?" : "Destroy this box?"}
        message={
          confirmDestroy?.provider === "byo"
            ? "The agent chat can't use your machine any more and its background jobs stop. Nothing on the machine is deleted."
            : "The box is deleted at the provider with everything on it. The agent that made it can't use it any more."
        }
        confirmLabel={confirmDestroy ? destroyBoxLabel(confirmDestroy) : "Destroy"}
        onCancel={() => setConfirmDestroy(null)}
        onConfirm={() => {
          const box = confirmDestroy;
          setConfirmDestroy(null);
          if (box) void destroy(box);
        }}
      />
      {logFor && <SetupLogDialog box={logFor} onClose={() => setLogFor(null)} />}
    </SettingsSection>
  );
};

const BoxRow: React.FC<{
  box: BoxSummary;
  now: number;
  destroying: boolean;
  error: string | null;
  onViewLog: () => void;
  onDestroy: () => void;
}> = ({ box, now, destroying, error, onViewLog, onDestroy }) => {
  const [expanded, setExpanded] = useState(false);
  const state = boxStateView(box);
  const countdown = boxCountdown(box, now);
  const progress = setupProgress(box);
  const showProgress = progress.total > 0;

  const gone = box.state === "destroyed";

  // Whose it is and its state, then what it is; its price and time left beside the way to end it.
  return (
    <li className={cn("space-y-2 px-4 py-3", gone && "opacity-70")}>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5">
        <div className="min-w-0 flex-1 basis-64">
          <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
            <p className="min-w-0 truncate text-ui font-medium text-neutral-100 max-sm:text-sm" title={boxOwner(box)}>
              {boxOwner(box)}
            </p>
            <StateBadge tone={state.tone} title={state.title}>
              {state.label}
            </StateBadge>
          </div>
          <p className="text-xs text-neutral-500 [overflow-wrap:anywhere]">{boxTitle(box)}</p>
        </div>
        <div className="flex min-w-0 items-center gap-x-3 max-sm:w-full max-sm:justify-between">
          <p className="min-w-0 text-xs tabular-nums sm:text-right">
            <span className={gone ? "text-neutral-500" : "text-neutral-200"}>{boxCostLine(box)}</span>
            {countdown && (
              <span
                className={cn("max-sm:ml-1.5 sm:block", /[hd] /.test(countdown) ? "text-neutral-500" : "text-warn")}
                title="Destroyed automatically when its time limit ends"
              >
                {countdown}
              </span>
            )}
          </p>
          {canDestroyBox(box) && (
            <Button
              size="sm"
              variant="ghost"
              className="-mr-2 text-danger can-hover:hover:bg-danger-soft/40 can-hover:hover:text-danger"
              disabled={destroying}
              aria-label={`${destroyBoxLabel(box)} ${boxTitle(box)}`}
              onClick={onDestroy}
            >
              {destroying && <Loader2 size={12} className="animate-spin motion-reduce:animate-none" />}
              {destroyBoxLabel(box)}
            </Button>
          )}
        </div>
      </div>
      {box.stateReason && <p className="text-xs text-neutral-500 [overflow-wrap:anywhere]">{box.stateReason}</p>}
      {box.state === "destroy-failed" && box.purpose === "project" && (
        <p className="text-xs text-danger">It may still be billing. Delete its project again to retry.</p>
      )}
      <LentAccountsSection box={box} now={now} />

      {showProgress && (
        <div className="space-y-1.5">
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((value) => !value)}
            className="-mx-1 flex max-w-full items-center gap-1.5 rounded px-1 text-left text-xs text-neutral-400 hover:text-neutral-200 focus:outline-none focus-visible:ring-1 focus-visible:ring-accent coarse:min-h-10"
          >
            <ChevronDown
              size={12}
              aria-hidden
              className={cn("shrink-0 transition-transform duration-200 ease-out-expo motion-reduce:transition-none", !expanded && "-rotate-90")}
            />
            <span className="shrink-0 tabular-nums">
              {progress.complete ? "Setup steps" : `Setup ${progress.done} of ${progress.total}`}
            </span>
            {progress.current && (
              <span className={cn("min-w-0 truncate", progress.failed ? "text-danger" : "text-neutral-500")}>
                · {progress.failed ? `failed at ${progress.current.label}` : progress.current.label}
              </span>
            )}
          </button>
          {!progress.complete && (
            <div aria-hidden className="h-1 overflow-hidden rounded-full bg-neutral-800">
              <div
                className={cn(
                  "h-full rounded-full transition-[width] duration-500 ease-out-expo motion-reduce:transition-none",
                  progress.failed ? "bg-danger" : "bg-accent-solid"
                )}
                style={{ width: `${Math.round((progress.done / progress.total) * 100)}%` }}
              />
            </div>
          )}
          {expanded && (
            <div className="space-y-1.5 pl-4 animate-rise motion-reduce:animate-none">
              <ol aria-label="Setup steps" className="space-y-1">
                {box.setup.map((step) => (
                  <li key={step.id} className="flex gap-2 text-xs">
                    <span className="flex h-4 w-3 shrink-0 items-center justify-center" aria-label={step.state}>
                      {STEP_ICON[step.state]}
                    </span>
                    <span className="min-w-0">
                      <span className={cn(step.state === "pending" ? "text-neutral-500" : "text-neutral-300")}>{step.label}</span>
                      {step.message && (
                        <span
                          className={cn("block [overflow-wrap:anywhere]", step.state === "failed" ? "text-danger" : "text-neutral-500")}
                        >
                          {step.message}
                        </span>
                      )}
                    </span>
                  </li>
                ))}
              </ol>
              <Button size="sm" variant="ghost" className="-ml-2" onClick={onViewLog}>
                <ScrollText size={12} /> View log
              </Button>
            </div>
          )}
        </div>
      )}
      {error && (
        <p role="alert" className="text-xs text-danger [overflow-wrap:anywhere]">
          {error}
        </p>
      )}
    </li>
  );
};

/** A box's setup log (text the daemon keeps; no secrets). */
const SetupLogDialog: React.FC<{ box: BoxSummary; onClose: () => void }> = ({ box, onClose }) => {
  const api = useAppStore((s) => s.api);
  const [log, setLog] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!api) return;
    const controller = new AbortController();
    api
      .boxSetupLog(box.id, controller.signal)
      .then(setLog)
      .catch((err: unknown) => {
        if (!controller.signal.aborted) setError(boxesErrorText(err, "Could not read the setup log."));
      });
    return () => controller.abort();
  }, [api, box.id]);

  return (
    <Modal open onClose={onClose} className="h-[70dvh] max-w-3xl">
      <div className="flex min-h-0 w-full flex-col">
        <div className="flex shrink-0 items-start justify-between gap-2 px-4 pb-2 pt-3">
          <span className="min-w-0">
            <span className="block text-read font-semibold text-neutral-50">Setup log</span>
            <span className="block truncate text-xs text-neutral-400" title={boxTitle(box)}>
              {boxTitle(box)}
            </span>
          </span>
          <ModalCloseButton onClose={onClose} />
        </div>
        <div className="mx-4 mb-4 min-h-0 flex-1 overflow-auto rounded-md bg-neutral-900 p-3">
          {error ? (
            <p className="text-xs text-danger">{error}</p>
          ) : log === null ? (
            <div role="status" aria-label="Loading the log" className="space-y-2.5">
              {["w-3/5", "w-2/5", "w-1/2", "w-1/3"].map((width) => (
                <Skeleton key={width} className={cn("h-2.5", width)} />
              ))}
            </div>
          ) : (
            <pre className="select-text whitespace-pre-wrap break-words font-mono text-xs text-neutral-300">
              {log || "The log is empty."}
            </pre>
          )}
        </div>
      </div>
    </Modal>
  );
};
