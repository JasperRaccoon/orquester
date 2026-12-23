// The Knowledge tab's graph selector (multiple graphs spec, "Knowledge tab"): the
// graph shown, a menu of every graph with what it holds, "New graph…" / "Edit …",
// and a graph's file: "Import graph…" and "Export …" (export/import spec). Shown
// with one graph too, so a second one can be made.

import React from "react";
import { Check, ChevronDown, Download, Lock, Pencil, Plus, Upload, Waypoints } from "lucide-react";
import type { KnowledgeGraphView } from "@orquester/api";

import { AdaptiveMenu, DropdownItem, DropdownSeparator } from "../ui";
import { ActivityPulse } from "../ui/activity-pulse";
import { graphLineText } from "./knowledge.logic";

export interface KnowledgeGraphMenuProps {
  graphs: readonly KnowledgeGraphView[];
  /** The graph shown. */
  graphId: string | null;
  onSelect: (graphId: string) => void;
  onNew: () => void;
  onEdit: (graph: KnowledgeGraphView) => void;
  /** Pick a graph file and import it as a new graph. Absent: the client cannot. */
  onImport?: () => void;
  /** Download the graph shown as a graph file. Absent: the client cannot. */
  onExport?: (graph: KnowledgeGraphView) => void;
}

export const KnowledgeGraphMenu: React.FC<KnowledgeGraphMenuProps> = ({ graphs, graphId, onSelect, onNew, onEdit, onImport, onExport }) => {
  const current = graphs.find((graph) => graph.id === graphId) ?? graphs[0] ?? null;
  if (!current) return null;
  return (
    <AdaptiveMenu
      title="Knowledge graphs"
      align="left"
      width="w-72"
      focusOnOpen
      // May shrink in a crowded toolbar, never below a few letters of the name and the chevron.
      triggerClassName="min-w-[5.5rem] max-w-full shrink rounded-md focus:outline-none focus-visible:ring-2 focus-visible:ring-accent"
      trigger={
        <span
          data-knowledge-graph-trigger
          title={current.description ? `${current.name}: ${current.description}` : current.name}
          className="inline-flex h-8 w-full min-w-0 max-w-[14rem] items-center gap-2 rounded-md px-2 text-ui font-medium text-neutral-100 transition-colors duration-150 active:bg-neutral-800 can-hover:hover:bg-neutral-800/60 coarse:h-10"
        >
          {current.globalChats ? <Waypoints size={14} aria-hidden className="shrink-0 text-neutral-500" /> : <Lock size={14} aria-hidden className="shrink-0 text-neutral-500" />}
          <span className="sr-only">Knowledge graph: </span>
          <span className="min-w-0 flex-1 truncate text-left">{current.name}</span>
          <ChevronDown size={12} aria-hidden className="shrink-0 text-neutral-500" />
        </span>
      }
    >
      {graphs.map((graph) => (
        <DropdownItem
          key={graph.id}
          aria-current={graph.id === current.id ? "true" : undefined}
          title={graph.description || undefined}
          icon={graph.id === current.id ? <Check size={13} /> : <span className="inline-block w-[13px]" />}
          onClick={() => onSelect(graph.id)}
        >
          <span className="flex min-w-0 flex-1 flex-col">
            <span className="truncate font-medium text-neutral-100">{graph.name}</span>
            <span className="flex items-center gap-1.5 truncate text-xs text-neutral-500">
              {graph.linking.state === "running" && <ActivityPulse />}
              <span className="truncate">{graphLineText(graph)}</span>
            </span>
          </span>
        </DropdownItem>
      ))}
      <DropdownSeparator />
      <DropdownItem icon={<Plus size={13} />} onClick={onNew}>
        New graph…
      </DropdownItem>
      {onImport && (
        <DropdownItem icon={<Upload size={13} />} title="A new graph from a graph file exported from an Orquester" onClick={onImport}>
          Import graph…
        </DropdownItem>
      )}
      <DropdownSeparator />
      <DropdownItem icon={<Pencil size={13} />} onClick={() => onEdit(current)}>
        <span className="truncate">Edit “{current.name}”…</span>
      </DropdownItem>
      {onExport && (
        <DropdownItem icon={<Download size={13} />} title="Download this graph as one file, to import it on another Orquester" onClick={() => onExport(current)}>
          <span className="truncate">Export “{current.name}”…</span>
        </DropdownItem>
      )}
    </AdaptiveMenu>
  );
};
