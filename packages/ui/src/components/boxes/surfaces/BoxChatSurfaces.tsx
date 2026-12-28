/**
 * Ephemeral AI VMs — what an agent chat shows about boxes,
 * at the top of the chat above the transcript:
 *
 *  - for a chat of a box project, a chip naming the box, and the state's
 *    banner or notice — destroyed (read-only; the composer is replaced by
 *    {@link BoxComposerLock}), provisioning (disabled until ready),
 *    unreachable ("Reconnecting", non-blocking);
 *  - a card per temporary box this chat created, with its cost so far, its
 *    countdown, Watch (a terminal in the box) and Destroy (Release for the
 *    owner's own machine, which is given back untouched);
 *  - the logins lent to the box, on a temporary box's card and for the chat's
 *    project box, each of which can be ended;
 *  - the box → host config change sets this chat's turns made, to approve or
 *    deny.
 *
 * The panel scrolls on its own past a third of the view, so the transcript
 * below always keeps most of the height. Its bottom edge drags to another
 * height and its header folds it to one line; both are kept per device, like
 * the agent roster's fold.
 */

import React from "react";
import { ChevronDown, Loader2, Lock, Server, SquareTerminal } from "lucide-react";
import type { BoxConfigChangeSet, BoxSummary } from "@orquester/api";

import { useApi } from "../../../context/orquester-context";
import { useUsageNow } from "../../../hooks/use-usage-display";
import { boxesErrorText } from "../../../lib/boxes/errors";
import { cn } from "../../../lib/cn";
import { launchWithNotice } from "../../../lib/launch-notice";
import { ActivityPulse, Button, ConfirmDialog, ResizeHandle } from "../../ui";
import { RELEASE_MACHINE_CONFIRM, deadlineTitle, destroyBoxLabel } from "../settings/boxes-list.logic";
import { destroyBox, useBoxConfigChanges, useBoxes, watchBox, type ProjectBoxView } from "./box-data";
import { BOX_PILL_TONE, BOX_TEXT_TONE } from "./BoxBadge";
import {
  boxChatChip,
  boxChatGate,
  boxPanelSummary,
  chatTemporaryBoxes,
  clampBoxPanelHeight,
  parseBoxPanelHeight,
  temporaryBoxCard
} from "./box-surfaces.logic";
import { ConfigChangeCard, useShownConfigChanges } from "./ConfigChangeCard";
import { LentAccountsSection } from "./LentAccountsSection";
import { lentAccountsModel } from "./lent-accounts.logic";

/** One temporary box the chat created. */
const TemporaryBoxCard: React.FC<{ box: BoxSummary; now: number }> = ({ box, now }) => {
  const api = useApi();
  const model = temporaryBoxCard(box, now);
  const ownMachine = box.provider === "byo";
  const endLabel = destroyBoxLabel(box);
  const [confirming, setConfirming] = React.useState(false);
  const [destroying, setDestroying] = React.useState(false);
  const [error, setError] = React.useState<string | null>(null);

  const destroy = async (): Promise<void> => {
    setConfirming(false);
    setDestroying(true);
    setError(null);
    try {
      await destroyBox(api, box.id);
    } catch (failure) {
      setError(boxesErrorText(failure));
    } finally {
      setDestroying(false);
    }
  };

  // Said only when it is news: a running VM is the normal case, its cost and time left say it.
  const stateText = box.state === "ready" && box.connected ? null : model.stateText;
  return (
    <div
      data-temporary-box={box.id}
      data-state={box.state}
      className={cn("min-w-0 space-y-1.5 py-2 text-xs", box.state === "destroyed" && "opacity-70")}
    >
      <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1">
        <div className="flex min-w-0 flex-1 basis-56 items-start gap-2">
          <span className="flex h-5 w-4 shrink-0 items-center justify-center text-neutral-400">
            {box.state === "provisioning" ? <ActivityPulse size={11} label={model.stateText} /> : <Server size={14} aria-hidden />}
          </span>
          <span className="min-w-0 flex-1">
            <span className="block truncate text-ui font-medium text-neutral-100" title={model.title}>
              {model.title}
            </span>
            <span className="block truncate text-neutral-500" title={model.subtitle}>
              {stateText ? (
                <span className={BOX_TEXT_TONE[model.tone]} title={box.stateReason ?? undefined}>
                  {stateText}
                  {model.subtitle ? " · " : null}
                </span>
              ) : null}
              {model.subtitle}
            </span>
          </span>
        </div>
        <div className="flex min-w-0 items-center gap-1 max-sm:w-full max-sm:pl-6">
          <span className="min-w-0 tabular-nums max-sm:mr-auto sm:mr-1 sm:text-right">
            <span className="block truncate text-neutral-200">{model.cost}</span>
            {model.countdown ? (
              <span
                className={cn("block", model.countdown.urgency === "normal" ? "text-neutral-500" : "text-danger")}
                title={deadlineTitle(box)}
              >
                {model.countdown.text}
              </span>
            ) : null}
          </span>
          {box.state !== "destroyed" ? (
            <>
              <Button
                size="sm"
                variant="ghost"
                disabled={!model.canWatch}
                title={model.watchTitle}
                onClick={() => launchWithNotice(watchBox(box), "the VM's terminal")}
              >
                <SquareTerminal size={13} aria-hidden />
                Watch
              </Button>
              <Button
                size="sm"
                variant="ghost"
                disabled={!model.canDestroy || destroying}
                onClick={() => setConfirming(true)}
                className="-mr-2.5 text-danger can-hover:hover:bg-danger-soft/40 can-hover:hover:text-danger"
                title={ownMachine ? "Give this machine back now" : "Destroy this VM now"}
              >
                {destroying ? <Loader2 size={12} aria-hidden className="animate-spin motion-reduce:animate-none" /> : null}
                {endLabel}
              </Button>
            </>
          ) : null}
        </div>
      </div>
      {error ? (
        <p role="alert" className="pl-6 text-danger">
          {error}
        </p>
      ) : null}
      <LentAccountsSection box={box} now={now} className="pl-6" />
      <ConfirmDialog
        open={confirming}
        title={ownMachine ? RELEASE_MACHINE_CONFIRM.title : "Destroy VM"}
        message={
          ownMachine ? (
            RELEASE_MACHINE_CONFIRM.message
          ) : (
            <>
              Destroy <span className="font-medium text-neutral-200">{model.title}</span> at {box.providerLabel}? Anything
              in it the agent did not copy out is lost, and the agent can no longer use it.
            </>
          )
        }
        confirmLabel={endLabel}
        onCancel={() => setConfirming(false)}
        onConfirm={() => void destroy()}
      />
    </div>
  );
};

const PANEL_COLLAPSED_KEY = "orquester.chat.box-panel-collapsed";
const PANEL_HEIGHT_KEY = "orquester.chat.box-panel-height";

function readStored(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStored(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    /* storage unavailable */
  }
}

function viewportHeight(): number {
  return typeof window === "undefined" ? 800 : window.innerHeight;
}

/** The panel's fold and dragged list height, per device: how this person likes the space split. */
function useBoxPanelLayout(): {
  collapsed: boolean;
  setCollapsed: (collapsed: boolean) => void;
  height: number | null;
  setHeight: (px: number | null, persist?: boolean) => void;
} {
  const [collapsed, setCollapsedState] = React.useState(() => readStored(PANEL_COLLAPSED_KEY) === "1");
  const [height, setHeightState] = React.useState(() => parseBoxPanelHeight(readStored(PANEL_HEIGHT_KEY)));
  const setCollapsed = React.useCallback((next: boolean) => {
    setCollapsedState(next);
    writeStored(PANEL_COLLAPSED_KEY, next ? "1" : "0");
  }, []);
  const setHeight = React.useCallback((px: number | null, persist = true) => {
    setHeightState(px);
    if (persist) writeStored(PANEL_HEIGHT_KEY, px === null ? null : String(px));
  }, []);
  return { collapsed, setCollapsed, height, setHeight };
}

/** The top-of-chat box panel; renders nothing for a host chat with no boxes or changes. */
export const BoxChatPanel: React.FC<{ sessionId: string; view: ProjectBoxView | null }> = ({ sessionId, view }) => {
  const now = useUsageNow();
  const boxes = useBoxes();
  const temporary = React.useMemo(() => chatTemporaryBoxes(boxes, sessionId), [boxes, sessionId]);
  const changes = useBoxConfigChanges();
  const isMine = React.useCallback((change: BoxConfigChangeSet) => change.threadId === sessionId, [sessionId]);
  const { shown, dismiss } = useShownConfigChanges(changes, isMine);
  const gate = boxChatGate(view?.info, view?.setupStep ?? null);
  const { collapsed, setCollapsed, height, setHeight } = useBoxPanelLayout();
  const listRef = React.useRef<HTMLDivElement>(null);

  if (!view && temporary.length === 0 && shown.length === 0) return null;
  const chip = view ? boxChatChip(view.info, now) : null;
  const projectLends = view?.box ? lentAccountsModel(view.box, now).rows.length : 0;
  const temporaryLends = temporary.reduce((sum, box) => sum + lentAccountsModel(box, now).rows.length, 0);
  // The chip stays on the header; the rest is what folds.
  const foldable = gate.notice !== null || temporary.length > 0 || shown.length > 0 || projectLends > 0;
  const pending = shown.filter((change) => change.state === "pending").length;
  const open = foldable && !collapsed;

  return (
    <div className="shrink-0 border-b border-neutral-800/70 bg-neutral-950" data-box-chat-panel="">
      <div
        className={cn(
          "mx-auto flex w-full min-w-0 max-w-3xl items-center gap-2 px-3 pt-1.5 text-xs sm:px-5",
          !open && "pb-1.5"
        )}
      >
        {foldable ? (
          <button
            type="button"
            onClick={() => setCollapsed(!collapsed)}
            aria-expanded={!collapsed}
            title={collapsed ? "Show the VMs" : "Hide the VMs"}
            className={cn(
              "-ml-1 inline-flex min-w-0 items-center gap-1.5 rounded px-1 py-0.5 text-xs text-neutral-400 transition-colors duration-150",
              "can-hover:hover:bg-neutral-800/40 can-hover:hover:text-neutral-200 focus:outline-none",
              "focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent coarse:min-h-10"
            )}
          >
            <ChevronDown
              size={13}
              aria-hidden
              className={cn("shrink-0 transition-transform duration-200 ease-out-expo motion-reduce:transition-none", collapsed && "-rotate-90")}
            />
            {collapsed || !chip ? (
              <span className={cn("truncate", pending > 0 && "text-warn")}>
                {boxPanelSummary(temporary, pending, projectLends + temporaryLends)}
              </span>
            ) : null}
          </button>
        ) : (
          <Server size={12} aria-hidden className="shrink-0 text-neutral-500" />
        )}
        {chip ? (
          <span
            title={chip.title}
            data-box-chip={chip.tone}
            className={cn(
              "inline-flex h-[1.125rem] min-w-0 items-center truncate rounded px-1.5 text-micro font-medium tabular-nums",
              BOX_PILL_TONE[chip.tone]
            )}
          >
            <span className="truncate">{chip.text}</span>
          </span>
        ) : null}
      </div>
      {open ? (
        <>
          <div
            ref={listRef}
            data-box-panel-list=""
            style={height !== null ? { maxHeight: height } : undefined}
            className={cn(
              "mx-auto w-full min-w-0 max-w-3xl overflow-y-auto overflow-x-hidden px-3 pb-2 sm:px-5",
              height === null && "max-h-[33dvh]"
            )}
          >
            {gate.notice ? (
              <div
                role={gate.notice.tone === "danger" ? "alert" : "status"}
                data-box-notice={view?.info.state}
                className="flex items-start gap-2 py-2 text-xs"
              >
                <span className="flex h-5 w-4 shrink-0 items-center justify-center">
                  {gate.notice.tone === "danger" ? (
                    <Server size={14} aria-hidden className="text-danger" />
                  ) : (
                    <ActivityPulse size={11} />
                  )}
                </span>
                <div className="min-w-0">
                  <p className={cn("text-ui font-medium", gate.notice.tone === "danger" ? "text-danger" : "text-neutral-50")}>{gate.notice.title}</p>
                  <p className="text-pretty text-neutral-400 [overflow-wrap:anywhere]">{gate.notice.text}</p>
                </div>
              </div>
            ) : null}
            {view?.box ? (
              <LentAccountsSection box={view.box} now={now} className="py-1" />
            ) : null}
            {temporary.length > 0 ? (
              <div className="divide-y divide-neutral-800/70">
                {temporary.map((box) => (
                  <TemporaryBoxCard key={box.id} box={box} now={now} />
                ))}
              </div>
            ) : null}
            {shown.length > 0 ? (
              <div className="space-y-2 pt-1">
                {shown.map((change) => (
                  <ConfigChangeCard key={change.id} change={change} onDismiss={() => dismiss(change.id)} />
                ))}
              </div>
            ) : null}
          </div>
          <ResizeHandle
            orientation="horizontal"
            aria-label="Resize the VM list"
            getCurrent={() => listRef.current?.offsetHeight ?? height ?? 0}
            clamp={(px) => clampBoxPanelHeight(px, viewportHeight())}
            onResize={(px) => setHeight(px, false)}
            onCommit={(px) => setHeight(px)}
            onReset={() => setHeight(null)}
          />
        </>
      ) : null}
    </div>
  );
};

/**
 * Stands where the composer is while the box cannot take messages (destroyed,
 * provisioning, being destroyed): the same rounded shape, inert, saying why.
 * The thread's draft stays in its store and comes back with the composer.
 */
export const BoxComposerLock: React.FC<{ reason: string }> = ({ reason }) => (
  <div className="pointer-events-auto w-full min-w-0 pb-2 sm:pb-3" data-box-composer-lock="">
    <div
      aria-disabled="true"
      className="flex min-h-[3.25rem] items-center gap-2.5 rounded-2xl border border-neutral-800 bg-neutral-900/60 px-4 py-3 text-ui text-neutral-400"
    >
      <Lock size={14} aria-hidden className="shrink-0 text-neutral-500" />
      <span className="min-w-0 flex-1">{reason}</span>
    </div>
  </div>
);
