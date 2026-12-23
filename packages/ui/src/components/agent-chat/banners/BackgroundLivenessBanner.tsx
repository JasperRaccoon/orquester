// Ported from T3 Code (MIT): apps/web/src/components/ChatView.tsx:6225-6303
import React from "react";
import type { BackgroundLiveness } from "@orquester/api/agent-chat";

import { ActivityPulse } from "../../ui/activity-pulse";
import { Button } from "../../ui/button";
import { BannerCard, StatusDot } from "../primitives";
import { backgroundLivenessTitle } from "./banner-model";

export interface BackgroundLivenessBannerProps {
  liveness: BackgroundLiveness;
  /** From the roster's panel model; 0 means "something is running, unnamed". */
  liveAgentCount: number;
  /** Background shells still running, named apart from the agents. */
  liveShellCount?: number;
  /** True from the click until liveness clears — not until the command returns. */
  stopping: boolean;
  onStop: () => void;
}

/**
 * The background-work banner — the one stop affordance after a turn settles.
 *
 * Background work (subagent fleets, watch loops, background shells) outlives
 * the turn that started it, and once the turn settles **the composer's stop
 * button is gone**. So while liveness is non-null and no turn is working, this
 * banner sits in the notice stack at `activity` priority with a single Stop.
 *
 * Two rules that look like details and are not:
 *
 *  - **Stop posts `/interrupt` with no `turnId`** (§6.2), which stops every
 *    live subagent, shell and watch loop of the thread at once. There is no
 *    per-row stop: a fleet is stopped as a fleet.
 *  - **"Stopping…" holds until `backgroundLiveness` clears**, not until the
 *    command returns — an accepted interrupt is not yet a dead process. The
 *    caller owns that flag and resets it per thread, so switching tabs while
 *    one thread is stopping never disables another's button.
 *
 * *T3: `ChatView.tsx:6225-6303`.*
 */
export function BackgroundLivenessBanner({
  liveness,
  liveAgentCount,
  liveShellCount = 0,
  stopping,
  onStop
}: BackgroundLivenessBannerProps): React.ReactElement {
  const working = liveness === "working";
  return (
    <BannerCard
      variant="default"
      density="compact"
      icon={working ? <ActivityPulse size={10} /> : <StatusDot tone="muted" size="xs" />}
      title={backgroundLivenessTitle(liveness, liveAgentCount, liveShellCount)}
      actions={
        <Button
          type="button"
          variant="secondary"
          size="sm"
          disabled={stopping}
          onClick={onStop}
          data-background-stop="true"
        >
          {stopping ? "Stopping…" : "Stop"}
        </Button>
      }
    />
  );
}
