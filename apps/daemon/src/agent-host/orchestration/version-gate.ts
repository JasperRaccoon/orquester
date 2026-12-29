/**
 * Agent host — the minimum-CLI-version gate.
 *
 * Ported from T3 Code (MIT): `apps/server/src/provider/opencodeRuntime.ts:42`
 * + `:143-177` (`MINIMUM_OPENCODE_VERSION`) and
 * `apps/server/src/provider/Layers/OpenCodeProvider.ts:472-494` (the same gate
 * on the CLI version).
 *
 * An out-of-range CLI is refused **with the required version in the message**
 * at session start, rather than started and allowed to fail on the first
 * unrecognised frame. A version the probe could not read is never a refusal —
 * we cannot tell, and refusing on "unknown" would make a working install
 * unusable.
 */

import type { AgentAdapterId } from "@orquester/api/agent-chat";

import { meetsMinimumVersion } from "../support/minimum-version.ts";

/**
 * OpenCode and Antigravity have a pinned floor. Other adapters declare their
 * validated range in their own adapter. A `null` here means "no host-side
 * floor".
 */
const MINIMUM_CLI_VERSIONS: Readonly<Record<AgentAdapterId, string | null>> = {
  claude: null,
  codex: null,
  opencode: "1.14.19",
  grok: null,
  antigravity: "1.5.1"
};

interface VersionGateResult {
  ok: boolean;
  message?: string;
}

export function checkMinimumVersion(input: {
  adapter: AgentAdapterId;
  version: string | null | undefined;
}): VersionGateResult {
  const minimum = MINIMUM_CLI_VERSIONS[input.adapter];
  if (minimum === null || minimum === undefined) {
    return { ok: true };
  }
  const version = input.version;
  if (typeof version !== "string" || version.trim().length === 0) {
    // Unknown is not out-of-range.
    return { ok: true };
  }
  // A leading `v` and a pre-release or build tag do not count.
  if (meetsMinimumVersion(version.trim().replace(/^v/i, "").split(/[-+]/, 1)[0]!, minimum)) {
    return { ok: true };
  }
  return {
    ok: false,
    message: `${input.adapter} ${version} is too old for chat: version ${minimum} or newer is required. Update it from Settings → Agents.`
  };
}
