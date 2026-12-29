/**
 * A sticky note on the canvas: tinted by its colour, resizable while
 * selected, edited in place on double-click. Notes never run and never
 * connect — no handles at all. Its size rides the node record as `size`
 * (nodes are passthrough on disk), 240 × 160 by default; it fills the flow
 * node, which the canvas sizes, live while it is being resized.
 */

import React, { memo, useEffect, useRef, useState } from "react";
import { NodeResizer, type Node, type NodeProps } from "@xyflow/react";

import { cn } from "../../../lib/cn";
import { isComposingKey } from "../../../lib/ime";
import { useCanvasActions, type BlockNodeData } from "./canvas-context";

export type NoteFlowNode = Node<BlockNodeData, "note">;

function NoteNodeView({ id, data, selected }: NodeProps<NoteFlowNode>): React.ReactElement {
  const actions = useCanvasActions();
  const node = data.node;
  const config = node.type === "note" ? node.config : { text: "", color: "yellow" as const };
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(config.text);
  const areaRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    if (!editing) setDraft(config.text);
  }, [config.text, editing]);

  useEffect(() => {
    if (editing) areaRef.current?.focus();
  }, [editing]);

  const commit = (): void => {
    setEditing(false);
    if (draft !== config.text) actions.updateNote(id, { text: draft });
  };

  return (
    <div
      className={cn(
        "relative flex h-full w-full flex-col rounded-lg border",
        `wf-note-${config.color}`,
        "border-[rgb(var(--wf-note)/0.35)] bg-[rgb(var(--wf-note)/var(--wf-note-alpha))]",
        selected && "outline outline-2 outline-offset-[3px] outline-accent"
      )}
      onDoubleClick={(event) => {
        if (actions.readOnly) return;
        event.stopPropagation();
        setEditing(true);
      }}
    >
      {!actions.readOnly ? (
        <NodeResizer
          isVisible={selected && !editing}
          minWidth={120}
          minHeight={60}
          color="rgb(var(--accent))"
          handleClassName="!h-2.5 !w-2.5 !rounded-full !border-2 !border-accent !bg-neutral-950"
          lineClassName="!border-transparent"
          onResizeEnd={(_event, params) =>
            actions.updateNote(id, {
              size: { width: Math.round(params.width), height: Math.round(params.height) },
              position: { x: params.x, y: params.y }
            })
          }
        />
      ) : null}
      {editing ? (
        <textarea
          ref={areaRef}
          value={draft}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            event.stopPropagation();
            if (isComposingKey(event)) return;
            if (event.key === "Escape") {
              event.preventDefault();
              setDraft(config.text);
              setEditing(false);
            }
            if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) commit();
          }}
          aria-label={`Edit ${node.name}`}
          className="nodrag nowheel h-full w-full resize-none rounded-lg bg-transparent p-3 text-ui leading-5 text-neutral-100 focus:outline-none"
        />
      ) : (
        <div className="h-full w-full overflow-hidden whitespace-pre-wrap break-words p-3 text-ui leading-5 text-neutral-200">
          {config.text || <span className="text-neutral-400">Double-click to write a note</span>}
        </div>
      )}
    </div>
  );
}

export const NoteNode = memo(NoteNodeView);
