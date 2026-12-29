// Test helpers for the workflow editor's modules (not exported from the package).

import { defaultNodeConfig, type Workflow, type WorkflowEdgeLoop, type WorkflowGateState, type WorkflowNode, type WorkflowNodeType } from "@orquester/api";
import { workflowRecordSchema } from "@orquester/config";

export const T0 = "2026-09-28T10:00:00.000Z";

/** A node of `type` with its default config, overridden by `config` (shallow). */
export function node(
  id: string,
  type: WorkflowNodeType,
  config: Record<string, unknown> = {},
  extra: Partial<WorkflowNode> & { name?: string } = {}
): WorkflowNode {
  return {
    id,
    type,
    name: extra.name ?? id,
    position: { x: 0, y: 0 },
    ...extra,
    config: { ...(defaultNodeConfig(type) as Record<string, unknown>), ...config }
  } as WorkflowNode;
}

export function edge(source: string, target: string, sourceHandle = "success", id?: string) {
  return { id: id ?? `${source}-${sourceHandle}-${target}`, source, target, sourceHandle } as {
    id: string;
    source: string;
    target: string;
    sourceHandle: string;
    loop?: WorkflowEdgeLoop;
  };
}

/** A loop edge; id `<source>-<handle>-loop-<target>`. */
export function loopEdge(
  source: string,
  target: string,
  sourceHandle = "success",
  loop: Partial<WorkflowEdgeLoop> = {},
  id?: string
): ReturnType<typeof edge> {
  return {
    ...edge(source, target, sourceHandle, id ?? `${source}-${sourceHandle}-loop-${target}`),
    loop: { maxLoops: 2, session: "continue", ...loop }
  };
}

/** A schema-valid workflow (parsed, defaults applied). */
export function workflow(
  nodes: WorkflowNode[],
  edges: ReturnType<typeof edge>[] = [],
  overrides: Record<string, unknown> = {}
): Workflow {
  return workflowRecordSchema.parse({
    id: "wf-1",
    name: "Test",
    enabled: false,
    revision: 1,
    project: { kind: "existing", projectPath: "/w/ws/app" },
    settings: { timezone: "UTC" },
    nodes,
    edges,
    createdAt: T0,
    updatedAt: T0,
    ...overrides
  });
}

/** A gate block's decision that waits for a person, opened at `T0`. */
export function gate(overrides: Partial<WorkflowGateState> = {}): WorkflowGateState {
  return {
    gateId: "g1",
    runId: "r1",
    workflowId: "wf-1",
    nodeId: "Gate",
    nodeName: "Gate",
    source: "gate",
    question: "Deploy v2?",
    choices: [
      { id: "approve", label: "Approve", color: "primary", comment: "none" },
      { id: "reject", label: "Reject", color: "danger", comment: "optional" }
    ],
    decider: { kind: "human", label: "you" },
    phase: "person",
    openedAt: T0,
    escalated: false,
    ...overrides
  };
}

/** Sequential ids: "id-1", "id-2", … */
export function sequentialIds(prefix = "id"): () => string {
  let n = 0;
  return () => {
    n += 1;
    return `${prefix}-${n}`;
  };
}
