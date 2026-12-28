import React, { useCallback, useEffect, useState } from "react";

import { useUsageResetFormat } from "../../hooks";
import { useAppStore } from "../../store/app";
import { Segmented } from "../ui";
import { UsageOverview } from "../settings/UsageOverview";
import { RESET_OPTIONS } from "../settings/UsageSettings";

/** A quota snapshot received this recently needs no forced read on entering the tab. */
const FRESH_MS = 60_000;

/** The Limits tab: each agent's quota windows with a pace marker. */
export const UsageLimitsPanel: React.FC = () => {
  const loadUsage = useAppStore((s) => s.loadUsage);
  const [resetFormat, setResetFormat] = useUsageResetFormat();
  const [refreshing, setRefreshing] = useState(false);

  const refresh = useCallback(async () => {
    setRefreshing(true);
    try {
      await loadUsage(true);
    } finally {
      setRefreshing(false);
    }
  }, [loadUsage]);

  // Entering the tab reads the quotas afresh when the store's snapshot arrived over a minute
  // ago (by this device's clock); a fresher one shows as is, without a forced recompute.
  useEffect(() => {
    const receivedAt = useAppStore.getState().usageReceivedAt;
    if (receivedAt !== null && Date.now() - receivedAt < FRESH_MS) return;
    void refresh();
  }, [refresh]);

  return (
    <section className="flex flex-col gap-3" aria-label="Limits">
      <div className="flex flex-wrap items-center justify-end gap-2">
        <span className="text-xs text-neutral-500">Show resets as</span>
        <Segmented
          size="sm"
          wrap
          label="Show reset times as"
          value={resetFormat}
          onChange={setResetFormat}
          options={RESET_OPTIONS}
        />
      </div>
      <UsageOverview refreshing={refreshing} onRefresh={() => void refresh()} showPace />
    </section>
  );
};
