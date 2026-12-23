/**
 * The ways to bring items into a profile (agent profiles spec §4.5, §5.2):
 * from Global, a Git repository, a file, or another profile — and the Plugins
 * tab's "Add plugin" from a marketplace (routes `sessionProfileRoutes.importGlobal`,
 * `importGit`, `importUpload`, `importScan`, `copyFrom`, `plugins`).
 *
 * One list, drawn twice by `ProfileEditorView`: `ProfileImportMenu` beside the
 * Add button of a tab that has items, and `ProfileImportWays` spelled out in
 * an empty one. Each handler given becomes an entry (`SessionProfilesPanel`
 * opens a `SessionProfileImportDialog`); one left out is not drawn at all.
 * Handlers receive the profile and the kind tab shown.
 */

import React from "react";
import { FileArchive, FolderGit2, Globe, Import, Layers, type LucideIcon } from "lucide-react";

import type { SessionProfileDetail, SessionProfileItemKind } from "@orquester/api";

import { cn } from "../../../lib/cn";
import { AdaptiveMenu } from "../../ui/adaptive-menu";
import { DropdownItem } from "../../ui/dropdown";

export interface ProfileImportActionHandlers {
  importFromGlobal?: (profile: SessionProfileDetail, kind: SessionProfileItemKind) => void;
  importFromGit?: (profile: SessionProfileDetail, kind: SessionProfileItemKind) => void;
  importFromZip?: (profile: SessionProfileDetail, kind: SessionProfileItemKind) => void;
  copyFromProfile?: (profile: SessionProfileDetail, kind: SessionProfileItemKind) => void;
  /** The Plugins tab's "Add plugin" (from the agent's marketplaces into the profile's plugin cache). */
  addPlugin?: (profile: SessionProfileDetail) => void;
}

interface ImportWaysProps {
  profile: SessionProfileDetail;
  kind: SessionProfileItemKind;
  handlers: ProfileImportActionHandlers;
  sheet: boolean;
}

interface ImportWay {
  id: "global" | "git" | "file" | "copy";
  label: string;
  Icon: LucideIcon;
  run: () => void;
}

function importWays({ profile, kind, handlers }: Omit<ImportWaysProps, "sheet">): ImportWay[] {
  const { importFromGlobal, importFromGit, importFromZip, copyFromProfile } = handlers;
  const ways: ImportWay[] = [];
  if (importFromGlobal) ways.push({ id: "global", label: "Import from Global", Icon: Globe, run: () => importFromGlobal(profile, kind) });
  if (importFromGit) ways.push({ id: "git", label: "From a Git repository", Icon: FolderGit2, run: () => importFromGit(profile, kind) });
  if (importFromZip) ways.push({ id: "file", label: "From a .zip or .md file", Icon: FileArchive, run: () => importFromZip(profile, kind) });
  if (copyFromProfile) ways.push({ id: "copy", label: "Copy from another profile", Icon: Layers, run: () => copyFromProfile(profile, kind) });
  return ways;
}

/** Import, at the end of the Add button's row: a word on a phone, its glyph in the dock, whose narrowest has no room for more. */
export const ProfileImportMenu: React.FC<ImportWaysProps> = ({ sheet, ...props }) => {
  const ways = importWays(props);
  if (ways.length === 0) return null;
  return (
    <AdaptiveMenu
      align="right"
      width="w-60"
      title="Import into this profile"
      focusOnOpen
      triggerClassName="shrink-0 rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      trigger={
        <span
          data-profile-import-menu=""
          title={sheet ? undefined : "Import"}
          className={cn(
            "inline-flex items-center justify-center gap-1.5 rounded-md text-ui font-medium text-neutral-300 transition-colors duration-150 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-100",
            sheet ? "h-10 px-2.5" : "h-7 w-7 coarse:h-10 coarse:w-10"
          )}
        >
          <Import size={14} aria-hidden />
          <span className={cn(!sheet && "sr-only")}>Import</span>
        </span>
      }
    >
      {ways.map(({ id, label, Icon, run }) => (
        <DropdownItem key={id} icon={<Icon size={14} />} onClick={run} className={cn(sheet && "py-3")}>
          {label}
        </DropdownItem>
      ))}
    </AdaptiveMenu>
  );
};

/** The same ways, in the open: what an empty tab offers under its main button. */
export const ProfileImportWays: React.FC<ImportWaysProps & { skipGlobal?: boolean }> = ({ sheet, skipGlobal = false, ...props }) => {
  const ways = importWays(props).filter((way) => !(skipGlobal && way.id === "global"));
  if (ways.length === 0) return null;
  return (
    <div role="group" aria-label="Import" className="mx-auto flex w-full max-w-[18rem] flex-col">
      {ways.map(({ id, label, Icon, run }) => (
        <button
          key={id}
          type="button"
          onClick={run}
          className={cn(
            "flex min-w-0 items-center gap-2.5 rounded-md px-2.5 text-left text-ui text-neutral-300 transition-colors duration-150",
            "can-hover:hover:bg-neutral-800/50 can-hover:hover:text-neutral-100 active:bg-neutral-800",
            "focus:outline-none focus-visible:ring-2 focus-visible:ring-accent",
            sheet ? "h-11" : "h-8 coarse:h-11"
          )}
        >
          <Icon size={14} aria-hidden className="shrink-0 text-neutral-500" />
          <span className="min-w-0 truncate">{label}</span>
        </button>
      ))}
    </div>
  );
};
