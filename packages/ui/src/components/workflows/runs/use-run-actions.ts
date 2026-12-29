/**
 * What a run header's buttons do: Cancel run, Retry run, Retry
 * from failed block, Delete temp project now — each with its busy state and a
 * failure message the header shows. Retries go through the store's Run now,
 * so an overlap skip becomes the rail's "Run anyway" notice as for any run.
 */

import { useCallback, useEffect, useRef, useState } from "react";

import type { WorkflowRunSummary, WorkflowTriggerPayload } from "@orquester/api";

import { errorText } from "../../../lib/error-text";
import { retryFromFailedRequest, retryRunRequest } from "../../../lib/workflows/run-view";
import { loadWorkflowRun, runWorkflowNow } from "../../../lib/workflows/store";
import type { WorkflowRunsApi } from "./shared";

export type RunActionKind = "cancel" | "retry" | "retry-failed" | "delete-temp";

export interface RunActionsState {
  /** The action on its way, if any. */
  busy: RunActionKind | null;
  /** The last action's failure. */
  error: string | null;
  dismissError: () => void;
  cancel: () => void;
  retry: () => void;
  retryFromFailed: () => void;
  deleteTempProject: () => void;
}

type RunAction = Pick<RunActionsState, "busy" | "error">;
const IDLE: RunAction = { busy: null, error: null };

export function useRunActions(
  api: WorkflowRunsApi,
  run: WorkflowRunSummary | null,
  triggerPayload: WorkflowTriggerPayload | null | undefined,
  options: {
    /** A retry started a new run (select it). */
    onStarted?: (runId: string) => void;
  } = {}
): RunActionsState {
  // Kept per run: an answer that comes after another run was selected belongs to the run it was asked for.
  const [actions, setActions] = useState<Readonly<Record<string, RunAction>>>({});
  const onStarted = useRef(options.onStarted);
  onStarted.current = options.onStarted;

  const runId = run?.id ?? null;
  const { busy, error } = (runId !== null ? actions[runId] : undefined) ?? IDLE;
  const patch = useCallback((id: string, change: Partial<RunAction>) => {
    setActions((current) => ({ ...current, [id]: { ...IDLE, ...current[id], ...change } }));
  }, []);
  const dismissError = useCallback(() => {
    if (runId !== null) patch(runId, { error: null });
  }, [runId, patch]);
  // A failure shown is done with once its run is left.
  useEffect(() => dismissError, [dismissError]);

  const act = useCallback(
    (kind: RunActionKind, work: () => Promise<void>) => {
      if (runId === null || busy !== null) return;
      patch(runId, { busy: kind, error: null });
      work().then(
        () => patch(runId, { busy: null }),
        (reason: unknown) => patch(runId, { busy: null, error: errorText(reason) })
      );
    },
    [runId, busy, patch]
  );

  const start = useCallback(
    async (request: Parameters<typeof runWorkflowNow>[2]) => {
      if (!run) return;
      const result = await runWorkflowNow(api, run.workflowId, request);
      if (!result.ok) throw new Error(result.error);
      const started = result.value.runId;
      if (started) onStarted.current?.(started);
    },
    [api, run]
  );

  return {
    busy,
    error,
    dismissError,
    cancel: () =>
      act("cancel", async () => {
        if (!run) return;
        await api.cancelWorkflowRun(run.id);
      }),
    retry: () =>
      act("retry", async () => {
        if (!run) return;
        const request = retryRunRequest(run, triggerPayload);
        if (request === null) throw new Error("The run is still loading; retry it in a moment.");
        await start(request);
      }),
    retryFromFailed: () => act("retry-failed", () => start(run ? retryFromFailedRequest(run) : {})),
    deleteTempProject: () =>
      act("delete-temp", async () => {
        if (!run) return;
        await api.deleteWorkflowRunTempProject(run.id);
        // The run's `tempProject.deleted` flips on the daemon; read it back.
        await loadWorkflowRun(api, run.id, { force: true });
      })
  };
}
