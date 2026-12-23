/**
 * Going to a decision that waits for the user (spec 2026-11-10 §6.4): the
 * rows are `useGateAttention`'s, drawn by the sidebar, the home screen and the
 * navigation's dots; opening one opens the run with that gate's block
 * selected, where its decision card is.
 */

import type { GateAttentionRow } from "../../../lib/workflows/gates";
import { openWorkflowRunInEditor } from "../runs/open-run";

/** Open a row's run with its gate selected. */
export function openGateRow(row: Pick<GateAttentionRow, "runId" | "gateId" | "workflowId" | "workflowName" | "projectPath">): boolean {
  return openWorkflowRunInEditor({
    runId: row.runId,
    workflowId: row.workflowId,
    workflowName: row.workflowName,
    gateId: row.gateId,
    ...(row.projectPath ? { projectPath: row.projectPath } : {})
  });
}
