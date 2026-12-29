/** What a device host says of its box, the same for iOS and Android: its status, its facts and whether its time limit is near. */

import type { DeviceHostBoxInfo } from "@orquester/api";
import type { StoredBox } from "@orquester/config";

import type { DeviceHostState } from "../../host.ts";

/** A host whose box's time limit ends within this takes no new lease. */
const DEADLINE_MARGIN_MS = 20 * 60_000;

export type Phase = "pending" | "preparing" | "ready" | "needs-setup" | "failed" | "stopped";

/** What the box itself answers before the host's phase counts: torn down, not paired, being set up, not connected; null when it is there. */
export function boxState(record: StoredBox | undefined, connected: boolean, kind: "box" | "byo", phase: Phase): DeviceHostState | null {
  if (!record || record.state === "destroyed" || record.state === "destroying" || record.state === "destroy-failed") {
    return { status: "stopping", detail: "The host is being torn down." };
  }
  if (record.state === "pairing") return { status: "needs-setup", detail: "Pair this machine first (Settings → Ephemeral AI VMs)." };
  if (record.state === "provisioning" && phase !== "preparing") return { status: "starting", detail: provisioningDetail(record) };
  if (connected) return null;
  return { status: "unreachable", detail: kind === "byo" ? "Your machine is offline (its orq-agent is not connected)." : "Reconnecting to the host…" };
}

/** The state while the box is there and connected; `ready` is what a ready host adds. */
export function phaseState(phase: Phase, detail: string | null, place: "host" | "machine", ready: string | null): DeviceHostState {
  switch (phase) {
    case "pending":
      return { status: "starting", detail: `Connecting to the ${place}…` };
    case "preparing":
      return { status: "starting", detail: detail ?? `Preparing the ${place}…` };
    case "ready":
      return { status: "ready", detail: ready };
    case "stopped":
      return { status: "needs-setup", detail: "Idle: its device helpers start again when a device is opened." };
    case "needs-setup":
    case "failed":
      return { status: phase, detail };
  }
}

export function boxInfo(record: StoredBox | undefined): DeviceHostBoxInfo | null {
  if (!record) return null;
  return {
    boxId: record.id,
    provider: record.provider,
    hourlyUsd: record.provider === "byo" ? 0 : (record.hourlyUsd ?? null),
    startedAt: record.readyAt ?? record.createdAt,
    deadlineAt: record.deadlineAt ?? null
  };
}

export function nearDeadline(record: StoredBox | undefined): boolean {
  const at = record?.deadlineAt ? Date.parse(record.deadlineAt) : NaN;
  return at - Date.now() < DEADLINE_MARGIN_MS;
}

/** What a box being set up is doing now (its running setup step). */
function provisioningDetail(record: StoredBox): string {
  const running = (record.setup ?? []).find((step) => step.state === "running");
  switch (running?.id) {
    case "create":
      return `Renting a ${record.kind === "macos" ? "Mac" : "Linux"} host (${record.sizeLabel ?? record.size})…`;
    case "connect":
      return "Waiting for the host to start…";
    case "devices":
      return running.message ? `Preparing: ${running.message}` : "Preparing the host…";
    default:
      return "Setting up the host…";
  }
}
