import React, { useCallback, useEffect, useState } from "react";
import { Bot, FolderCog, KeyRound, Receipt, RefreshCw } from "lucide-react";

import { useAppStore } from "../../../store/app";
import { boxesErrorText } from "../../../lib/boxes/errors";
import { loadBlacksmithSetup, loadBoxConnection, loadBoxes, loadBoxesList, useActiveBoxes, useBoxes } from "../../../lib/boxes/store";
import { useNow } from "../../../lib/boxes/hooks";
import { Button } from "../../ui";
import { Notice, SettingsSection } from "../../settings/primitives";
import { BoxesList } from "./BoxesList";
import { listedBoxes } from "./boxes-list.logic";
import { ByoMachinesCard } from "./ByoMachinesCard";
import { ConnectionCard } from "./ConnectionCard";
import { ProvidersCard } from "./ProvidersCard";

const HOW_IT_WORKS = [
  { icon: FolderCog, text: "A new project can run on a box: choose it under Runs on. Deleting the project destroys the box." },
  { icon: Bot, text: "An agent can rent a box for one task, once you approve it." },
  { icon: Receipt, text: "A box bills until it is destroyed. Prices are the providers' estimates." },
  { icon: KeyRound, text: "Provider keys and agent logins stay on this server." }
];

/**
 * The Ephemeral AI VMs plugin's part of its detail panel (spec §2 goal 1, §6,
 * §8.10, §11.3): what it does and, while it is on, the providers (Blacksmith's
 * macOS checklist among them), how boxes reach this server, and every box.
 * While it is off, it still lists the boxes that are running (they bill until
 * destroyed), so the temporary ones can be destroyed from here.
 */
export const BoxesPluginSection: React.FC<{ enabled: boolean }> = ({ enabled }) => {
  const api = useAppStore((s) => s.api);
  const connected = useAppStore((s) => s.connectionStatus === "connected");
  const [loadError, setLoadError] = useState<string | null>(null);

  // On open, on a connection switch and after every reconnect (the event stream
  // has no replay); the connection and Blacksmith setup are only read here.
  const load = useCallback(() => {
    if (!api) return;
    setLoadError(null);
    Promise.all([loadBoxes(api), loadBoxConnection(api), loadBlacksmithSetup(api)]).catch((err: unknown) =>
      setLoadError(boxesErrorText(err, "Could not load the plugin's state."))
    );
  }, [api]);

  useEffect(() => {
    if (enabled && connected) load();
  }, [enabled, connected, load]);

  // Off: re-read the list for boxes still running (the store keeps it only while
  // one is). An older daemon refuses the route while the plugin is off — then
  // there is nothing to show.
  const running = useActiveBoxes();
  useEffect(() => {
    if (!enabled && connected && api) void loadBoxesList(api).catch(() => undefined);
  }, [enabled, connected, api]);

  const now = useNow(60_000);
  const hasBoxes = listedBoxes(useBoxes(), now, false).length > 0;

  // What bills comes first; before the first box, connecting a provider does.
  return (
    <>
      {enabled ? (
        <>
          {loadError && (
            <Notice
              tone="danger"
              title="Could not load everything"
              action={
                <Button size="sm" variant="secondary" onClick={load}>
                  <RefreshCw size={13} /> Retry
                </Button>
              }
            >
              {loadError}
            </Notice>
          )}
          {hasBoxes && <BoxesList />}
          <ProvidersCard />
          <ConnectionCard />
          <ByoMachinesCard />
          {!hasBoxes && <BoxesList />}
        </>
      ) : (
        running.length > 0 && (
          <>
            <Notice tone="warn">Ephemeral AI VMs is off, but these boxes are still running and billing.</Notice>
            <BoxesList runningOnly />
          </>
        )
      )}

      <SettingsSection title="How it works" bare>
        <ul className="grid gap-x-6 gap-y-2 text-xs text-neutral-400 sm:grid-cols-2">
          {HOW_IT_WORKS.map(({ icon: Icon, text }) => (
            <li key={text} className="flex gap-2 text-pretty">
              <Icon size={14} aria-hidden className="mt-px shrink-0 text-neutral-500" />
              {text}
            </li>
          ))}
        </ul>
      </SettingsSection>
    </>
  );
};
