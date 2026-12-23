/**
 * The Attention Center's "Workflow failed" source (spec §5.11): the failed
 * runs of any workflow that nobody has looked at yet, newest first. The
 * sidebar, the home screen and the navigation's dots each draw them; opening
 * a run anywhere, or dismissing it, takes it off the list.
 */

import { useSyncExternalStore } from "react";

import {
  workflowNotificationsStore,
  type WorkflowAttentionEntry,
  type WorkflowNotificationsState
} from "../../../lib/workflows/notifications";

const attentionOf = (state: WorkflowNotificationsState): WorkflowNotificationsState["attention"] => state.attention;

/** The failed runs waiting in the Attention Center. */
export function useWorkflowAttention(): readonly WorkflowAttentionEntry[] {
  return useSyncExternalStore(
    workflowNotificationsStore.subscribe,
    () => attentionOf(workflowNotificationsStore.getState()),
    () => attentionOf(workflowNotificationsStore.getState())
  );
}
