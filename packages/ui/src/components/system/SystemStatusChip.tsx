import React from "react";
import { ChevronRight, Cpu, ExternalLink, Folder, MemoryStick } from "lucide-react";
import { useIsDesktop } from "../../hooks";
import { useAppStore } from "../../store/app";
import { AdaptiveMenu, DropdownContext, IconButton } from "../ui";
import { useResourceHistory } from "./sparkline";
import { levelTone, SystemResourcePanel } from "./SystemResources";
import { formatPercent } from "./system-format";
import { SYSTEM_POLL_MS, useSystemPollEnabled, useSystemResources } from "./use-system-status";

/** Settings → Host status, closing the popover first so it does not float over the modal. */
function useOpenHostStatus(): () => void {
  const openSettings = useAppStore((s) => s.openSettings);
  const { close } = React.useContext(DropdownContext);
  return () => {
    close();
    openSettings("system");
  };
}

const PopoverHeader: React.FC = () => {
  const openHostStatus = useOpenHostStatus();
  return (
    <div className="flex items-center gap-2">
      <p className="text-xs font-medium text-neutral-300">Host resources</p>
      <span
        className="inline-flex items-center gap-1.5 text-xs text-neutral-500"
        title={`Refreshed every ${Math.round(SYSTEM_POLL_MS / 1000)}s`}
      >
        <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-ok" />
        Live
      </span>
      <IconButton label="Open Host status in Settings" title="Open Host status" onClick={openHostStatus} className="-my-1 -mr-1 ml-auto">
        <ExternalLink size={14} />
      </IconButton>
    </div>
  );
};

const PopoverFooter: React.FC<{ path: string }> = ({ path }) => {
  const openHostStatus = useOpenHostStatus();
  return (
    <div className="space-y-1 border-t border-neutral-800 pt-3">
      <p className="flex min-w-0 items-center gap-2 text-xs text-neutral-500" title={path}>
        <Folder size={13} className="shrink-0" />
        <span className="truncate font-mono">{path}</span>
      </p>
      <button
        type="button"
        onClick={openHostStatus}
        className="group flex w-full items-center gap-2 rounded-md py-1 text-left text-xs text-neutral-300 transition-colors coarse:py-2.5 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      >
        <span className="flex-1">Processes, ports and storage</span>
        <ChevronRight size={14} className="shrink-0 transition-transform can-hover:group-hover:translate-x-0.5 motion-reduce:transition-none" />
      </button>
    </div>
  );
};

/**
 * Sidebar-footer host chip: CPU% and memory% of the machine the daemon runs
 * on, with the full resource breakdown in a popover.
 *
 * It sits in the desktop sidebar and in the phone drawer's footer. The drawer
 * stays mounted off-canvas, so on a phone it polls only while the drawer is
 * open. Hidden when the host can't report (`supported: false`, i.e. anything
 * but Linux) or when nothing has been read yet, following the UsageWidget
 * convention of staying out of the chrome rather than showing a placeholder.
 */
export const SystemStatusChip: React.FC = () => {
  const isDesktop = useIsDesktop();
  const drawerOpen = useAppStore((s) => s.sidebarDrawerOpen);
  const active = useSystemPollEnabled(isDesktop || drawerOpen);
  const { data } = useSystemResources(active);
  // Collected by the chip, which stays mounted, so the popover opens onto the
  // history read so far instead of an empty chart.
  const history = useResourceHistory(data);

  if (!data || !data.supported) {
    return null;
  }

  const cpu = data.cpu.percent;
  const mem = data.memory.usedPercent;
  const label = `Host: CPU ${formatPercent(cpu)}, memory ${formatPercent(mem)}`;
  const trigger = (
    <span
      title={label}
      aria-label={label}
      className="flex h-6 shrink-0 items-center gap-2 whitespace-nowrap rounded-md px-1.5 text-xs font-medium text-neutral-300 transition-colors can-hover:hover:bg-neutral-800 coarse:h-10 coarse:px-2"
    >
      <span className="flex items-center gap-1 tabular-nums">
        <Cpu size={13} className={levelTone(cpu)} />
        {formatPercent(cpu)}
      </span>
      <span className="flex items-center gap-1 tabular-nums">
        <MemoryStick size={13} className={levelTone(mem)} />
        {formatPercent(mem)}
      </span>
    </span>
  );

  return (
    // Left-aligned: the panel is wider than the sidebar can be, so it must open
    // rightward into the content area; Dropdown flips it upward from the footer
    // on its own.
    <AdaptiveMenu title="Host" trigger={trigger} align="left" width="w-[26rem] max-w-[calc(100vw-1rem)]">
      <div className="space-y-3.5 p-3">
        <PopoverHeader />
        <SystemResourcePanel resources={data} history={history} />
        <PopoverFooter path={data.workspacesDisk.path} />
      </div>
    </AdaptiveMenu>
  );
};
