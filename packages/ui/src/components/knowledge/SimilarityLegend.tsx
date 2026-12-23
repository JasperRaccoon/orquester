// The similarity layer's corner panel: the "Colour by: cluster | collection" switch and the
// legend for it (each cluster with its label and size, or each collection). Picking a line
// marks its entries on the canvas; picking it again lets go. A cluster line lists its top
// concepts: picking one opens it in the Concepts layer. A line in the destructive colour stands
// for the pairs of entries that disagree, when any is drawn. It folds to one "Legend" button
// (on a narrow canvas it starts folded, so the graph stays in view).

import React, { useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronUp, Palette } from "lucide-react";
import type { KnowledgeConceptRef } from "@orquester/api";

import { IconButton } from "../ui";
import { cn } from "../../lib/cn";
import { SegmentedControl } from "../settings/primitives";
import { CollectionDot } from "./parts";
import type { Legend, SimilarityColorBy } from "./graph.logic";

const COLOR_BY_OPTIONS = [
  { value: "cluster" as const, label: "Cluster" },
  { value: "collection" as const, label: "Collection" }
];

export const SimilarityLegend: React.FC<{
  colorBy: SimilarityColorBy;
  onColorBy: (colorBy: SimilarityColorBy) => void;
  legend: Legend;
  /** The picked line's key, or null. */
  picked: string | null;
  onPick: (key: string | null) => void;
  /** A cluster's concept picked: show it in the Concepts layer (its concepts are not offered without it). */
  onConcept?: (concept: KnowledgeConceptRef) => void;
  /** Drawn pairs of entries that disagree. */
  contradictions?: number;
  /**
   * Start folded to one small button (a narrow canvas, which the panel would mostly cover); it
   * follows a change of this (the device turned) until the user folds or unfolds it.
   */
  defaultCollapsed?: boolean;
  /** Told whether it is folded, at first and each time that changes. */
  onCollapsed?: (collapsed: boolean) => void;
}> = ({ colorBy, onColorBy, legend, picked, onPick, onConcept, contradictions = 0, defaultCollapsed = false, onCollapsed }) => {
  const [collapsed, setCollapsed] = useState(defaultCollapsed);
  const [chosen, setChosen] = useState(false);
  useEffect(() => {
    if (!chosen) setCollapsed(defaultCollapsed);
  }, [defaultCollapsed, chosen]);
  const onCollapsedRef = useRef(onCollapsed);
  onCollapsedRef.current = onCollapsed;
  useEffect(() => onCollapsedRef.current?.(collapsed), [collapsed]);
  const toggle = () => {
    setChosen(true);
    setCollapsed((c) => !c);
  };

  if (collapsed) {
    return (
      <button
        type="button"
        aria-expanded={false}
        onClick={toggle}
        className="pointer-events-auto inline-flex h-8 items-center gap-1.5 self-start rounded-md bg-neutral-900 px-2.5 text-xs font-medium text-neutral-200 shadow-lg transition-colors active:bg-neutral-800 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:h-10 coarse:px-3"
      >
        <Palette size={13} aria-hidden className="shrink-0 text-neutral-500" />
        Legend
        {picked !== null && <span aria-hidden className="h-1.5 w-1.5 rounded-full bg-accent-solid" />}
        <ChevronDown size={13} aria-hidden className="shrink-0 text-neutral-500" />
      </button>
    );
  }

  return (
    <div className="pointer-events-auto flex max-h-full w-60 max-w-full flex-col rounded-lg bg-neutral-900 p-2 shadow-lg animate-fade-in motion-reduce:animate-none">
      {/* With a finger the options grow, so they take a line of their own under the label and the hide button. */}
      <div className="flex flex-wrap items-center gap-x-1 gap-y-1.5 pb-2 pl-1.5">
        <span className="min-w-0 flex-1 whitespace-nowrap text-xs text-neutral-400">Colour by</span>
        <SegmentedControl
          value={colorBy}
          options={COLOR_BY_OPTIONS}
          onChange={onColorBy}
          size="xs"
          ariaLabel="Colour by"
          className="shrink-0 flex-nowrap coarse:order-last coarse:basis-full"
        />
        <IconButton label="Hide the legend" aria-expanded onClick={toggle} className="h-6 w-6">
          <ChevronUp size={14} />
        </IconButton>
      </div>
      {legend.items.length > 0 && (
        <ul aria-label={colorBy === "cluster" ? "Clusters" : "Collections"} className="min-h-0 overflow-y-auto overscroll-contain">
          {legend.items.map((item) => {
            const on = picked === item.key;
            const concepts = onConcept ? (item.concepts ?? []) : [];
            return (
              <li key={item.key}>
                <button
                  type="button"
                  aria-pressed={on}
                  title={on ? "Stop marking these entries" : "Mark these entries"}
                  onClick={() => onPick(on ? null : item.key)}
                  className={cn(
                    "flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-xs transition-colors duration-150 coarse:py-2.5",
                    "focus:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-accent",
                    on ? "bg-neutral-800 text-neutral-50" : "text-neutral-200 active:bg-neutral-800 can-hover:hover:bg-neutral-800/60"
                  )}
                >
                  <CollectionDot color={item.color} />
                  <span className="min-w-0 flex-1 truncate">{item.label}</span>
                  <span className="shrink-0 tabular-nums text-neutral-500">{item.size.toLocaleString("en-US")}</span>
                </button>
                {concepts.length > 0 && (
                  <div role="group" aria-label={`Top concepts of ${item.label}`} className="mb-1.5 flex flex-wrap gap-1 pl-[1.375rem] pr-1 pt-0.5">
                    {concepts.map((concept) => (
                      <button
                        key={concept.id}
                        type="button"
                        data-cluster-concept={concept.id}
                        title={`${concept.type}: show it in the Concepts layer`}
                        onClick={() => onConcept?.(concept)}
                        className="max-w-full truncate rounded bg-neutral-800/70 px-1.5 py-0.5 text-micro text-neutral-400 transition-colors active:bg-neutral-700 can-hover:hover:bg-neutral-800 can-hover:hover:text-neutral-50 focus:outline-none focus-visible:ring-2 focus-visible:ring-accent coarse:px-2.5 coarse:py-2"
                      >
                        {concept.name}
                      </button>
                    ))}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
      {legend.more > 0 && (
        <p className="px-1.5 pt-1 text-xs text-neutral-500">
          and {legend.more.toLocaleString("en-US")} more {legend.more === 1 ? "cluster" : "clusters"}
        </p>
      )}
      {contradictions > 0 && (
        <p data-legend-contradictions className="flex items-center gap-2 px-1.5 pt-1.5 text-xs text-neutral-400">
          <span aria-hidden className="inline-block h-0.5 w-3 shrink-0 rounded-full bg-danger" />
          {contradictions.toLocaleString("en-US")} {contradictions === 1 ? "pair disagrees" : "pairs disagree"}
        </p>
      )}
    </div>
  );
};
