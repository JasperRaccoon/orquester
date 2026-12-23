/**
 * The toast a finished workflow run raises in the open clients (spec §5.11):
 * "Workflow failed: <name>" (danger) — or, when the workflow asks for it,
 * "Workflow finished: <name>" — with **Open run**, which opens the workflow's
 * editor tab on the run. The newest shows; older ones behind it are counted.
 *
 * Positioning belongs to `ToastStack` — this renders only its card.
 */

import React, { useSyncExternalStore } from "react";
import { CircleCheck, CircleX } from "lucide-react";

import {
  dismissWorkflowToasts,
  workflowNotificationsStore,
  type WorkflowNotificationsState
} from "../../../lib/workflows/notifications";
import { Toast, useLingering } from "../../status/Toast";
import { ACTION_TOAST_AUTO_DISMISS_MS, useAutoDismiss } from "../../status/use-auto-dismiss";
import { Badge } from "../../ui/badge";
import { openWorkflowRunInEditor } from "./open-run";

const toastsOf = (state: WorkflowNotificationsState): WorkflowNotificationsState["toasts"] => state.toasts;

export const WorkflowRunToast: React.FC = () => {
  const toasts = useSyncExternalStore(
    workflowNotificationsStore.subscribe,
    () => toastsOf(workflowNotificationsStore.getState()),
    () => toastsOf(workflowNotificationsStore.getState())
  );
  const newest = toasts[0] ?? null;
  const hold = useAutoDismiss(newest ? newest.runId : null, dismissWorkflowToasts, ACTION_TOAST_AUTO_DISMISS_MS);
  const { shown, leaving } = useLingering(newest);
  if (!shown) return null;
  const more = toasts.length - 1;
  return (
    <Toast
      icon={
        shown.tone === "danger" ? (
          <CircleX size={15} aria-hidden className="text-danger" />
        ) : (
          <CircleCheck size={15} aria-hidden className="text-ok" />
        )
      }
      title={
        <>
          {shown.title}
          {more > 0 ? (
            <Badge className="ml-1.5 align-text-bottom" title={`${more} more behind this one`}>
              +{more}
            </Badge>
          ) : null}
        </>
      }
      message={shown.message}
      action={{
        label: "Open run",
        onClick: () => {
          dismissWorkflowToasts();
          openWorkflowRunInEditor({
            runId: shown.runId,
            workflowId: shown.workflowId,
            workflowName: shown.workflowName,
            ...(shown.projectPath ? { projectPath: shown.projectPath } : {})
          });
        }
      }}
      onDismiss={dismissWorkflowToasts}
      leaving={leaving}
      hold={hold}
    />
  );
};
