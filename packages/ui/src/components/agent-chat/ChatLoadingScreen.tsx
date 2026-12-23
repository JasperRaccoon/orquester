import React from "react";
import { Check } from "lucide-react";
import { getRegistryIcon } from "../../icons";
import { cn } from "../../lib/cn";
import { ActivityPulse } from "../ui";

/**
 * Where opening a past conversation stands, oldest step first:
 * - `opening`: the tab is being created (the launch request is in flight);
 * - `reading`: the agent is starting and its own history is being read;
 * - `importing`: `done` of `total` history events are in the thread.
 */
export type ChatLoadingStage =
  | { kind: "opening" }
  | { kind: "reading" }
  | { kind: "importing"; done: number; total: number };

const STEPS = [
  { kind: "opening", label: "Opening the tab" },
  { kind: "reading", label: "Starting the agent and reading its history" },
  { kind: "importing", label: "Loading the conversation" }
] as const;

/**
 * The screen a resumed conversation shows until its history is in: which
 * step it is on, and how far the import is. It covers whatever was under it,
 * so nothing (the recent-conversations list above all) can be clicked twice
 * while it loads.
 */
export const ChatLoadingScreen: React.FC<{
  title: string;
  agentRefId: string;
  agentName: string;
  stage: ChatLoadingStage;
  className?: string;
}> = ({ title, agentRefId, agentName, stage, className }) => {
  const current = STEPS.findIndex((step) => step.kind === stage.kind);
  const percent =
    stage.kind === "importing" && stage.total > 0
      ? Math.min(100, Math.round((stage.done / stage.total) * 100))
      : null;
  return (
    <div
      role="status"
      aria-live="polite"
      className={cn("flex h-full w-full items-center justify-center bg-neutral-950 px-6", className)}
    >
      <div className="w-full max-w-sm">
        <div className="mb-6 flex items-center gap-3">
          <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-neutral-900 text-neutral-200">
            {getRegistryIcon("agent", agentRefId, 20)}
          </span>
          <div className="min-w-0">
            <p className="truncate text-read font-medium text-neutral-50" title={title}>
              {title}
            </p>
            <p className="text-ui text-neutral-400">Opening this {agentName} conversation</p>
          </div>
        </div>

        <ol className="space-y-2.5">
          {STEPS.map((step, index) => {
            const done = index < current;
            const active = index === current;
            return (
              <li key={step.kind} className="flex items-center gap-3 text-ui">
                <span className="flex h-4 w-10 shrink-0 items-center justify-center">
                  {done ? (
                    <Check size={14} className="text-neutral-400" />
                  ) : active ? (
                    <ActivityPulse size={11} />
                  ) : (
                    <span className="h-1 w-1 rounded-full bg-neutral-600" />
                  )}
                </span>
                <span
                  className={cn(
                    "min-w-0 transition-colors duration-200 motion-reduce:transition-none",
                    done ? "text-neutral-400" : active ? "text-neutral-100" : "text-neutral-500"
                  )}
                >
                  {step.label}
                </span>
              </li>
            );
          })}
        </ol>

        {/* Lined up under the steps' words. The space is there from the first
            step, so the bar's arrival moves nothing. */}
        <div className="mt-5 pl-[3.25rem]">
          <div className={cn("h-1 overflow-hidden rounded-full", percent !== null && "bg-neutral-800")}>
            {percent !== null ? (
              <div
                className="h-full origin-left rounded-full bg-accent-solid transition-transform duration-300 ease-out-expo motion-reduce:transition-none"
                style={{ transform: `scaleX(${percent / 100})` }}
              />
            ) : null}
          </div>
          <p className="mt-2 flex justify-between gap-3 text-xs tabular-nums text-neutral-400">
            {stage.kind === "importing" ? (
              <>
                <span>
                  {stage.done.toLocaleString()} of {stage.total.toLocaleString()} events
                </span>
                <span>{percent ?? 0}%</span>
              </>
            ) : (
              "Long conversations can take a few seconds"
            )}
          </p>
        </div>
      </div>
    </div>
  );
};
