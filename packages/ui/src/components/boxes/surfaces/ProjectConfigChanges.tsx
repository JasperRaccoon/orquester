/**
 * Ephemeral AI VMs — a project row's line for its box's pending config changes
 * that no chat turn made (spec 2026-10-19 §8.3): "2 config changes need
 * approval", opening the same cards a chat shows in a dialog.
 */

import React from "react";
import { FileCog } from "lucide-react";
import type { BoxConfigChangeSet } from "@orquester/api";

import { useBoxConfigChanges, type ProjectBoxView } from "./box-data";
import { configChangesIndicator, projectPendingConfigChanges } from "./box-surfaces.logic";
import { ConfigChangesDialog, useShownConfigChanges } from "./ConfigChangeCard";

export const ProjectConfigChanges: React.FC<{ view: ProjectBoxView; projectName: string }> = ({ view, projectName }) => {
  const all = useBoxConfigChanges();
  const boxId = view.info.boxId;
  const [open, setOpen] = React.useState(false);
  const isMine = React.useCallback(
    (change: BoxConfigChangeSet) => change.threadId === null && change.boxId === boxId,
    [boxId]
  );
  const { shown, dismiss } = useShownConfigChanges(all, isMine);
  const label = configChangesIndicator(projectPendingConfigChanges(all, boxId).length);
  // Closing the dialog clears what was decided in it; what is still pending stays.
  const close = () => {
    for (const change of shown) if (change.state !== "pending") dismiss(change.id);
    setOpen(false);
  };
  return (
    <>
      {label ? (
        <button
          type="button"
          onClick={() => setOpen(true)}
          className="flex h-7 w-full min-w-0 items-center gap-2.5 rounded-md px-2 text-left text-xs text-warn transition-colors duration-150 can-hover:hover:bg-neutral-800/50 active:bg-neutral-800/70 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10"
          title="Changes the VM made to agent configuration outside a chat turn"
        >
          {/* In the project row's own icon column, so its text starts under the project's name. */}
          <span aria-hidden className="flex w-4 shrink-0 justify-center">
            <FileCog size={13} />
          </span>
          <span className="truncate">{label}</span>
        </button>
      ) : null}
      {open ? (
        <ConfigChangesDialog open projectName={projectName} changes={shown} onClose={close} />
      ) : null}
    </>
  );
};
