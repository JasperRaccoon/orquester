// A graph's file on its way (export/import spec, "What the user sees"): the graph
// shown being written to a file and downloaded, or a picked graph file being
// uploaded and made a new graph. One dialog for both: what is happening, then
// what arrived (or why not). It cannot be dismissed while the work is in flight.

import React from "react";
import { CheckCircle2 } from "lucide-react";
import type { ApplyKnowledgeGraphUpdateResponse, ImportKnowledgeGraphResponse } from "@orquester/api";

import { Button, Modal, UploadProgressBar } from "../ui";
import { formatBytes } from "../system/system-format";
import { ActivityPulse } from "../ui/activity-pulse";
import { ErrorLine } from "./parts";
import { importedGraphText, updatedGraphText } from "./knowledge.logic";

export type KnowledgeGraphTransfer =
  /** `received`/`total`: the download so far (total null until the server answers, or when it sends no length). */
  | { kind: "export"; step: "working"; graphName: string; received: number; total: number | null }
  | { kind: "export"; step: "done"; graphName: string; fileName: string; bytes: number }
  | { kind: "import"; step: "working"; fileName: string; sent: number; total: number }
  | { kind: "import"; step: "done"; fileName: string; result: ImportKnowledgeGraphResponse }
  /** A copy updated from a graph file (the update dialog applied it). */
  | { kind: "update"; step: "done"; result: ApplyKnowledgeGraphUpdateResponse }
  | { kind: "export" | "import"; step: "failed"; message: string };

export interface KnowledgeGraphTransferDialogProps {
  transfer: KnowledgeGraphTransfer | null;
  onClose: () => void;
}

export const KnowledgeGraphTransferDialog: React.FC<KnowledgeGraphTransferDialogProps> = ({ transfer, onClose }) => {
  if (!transfer) return null;
  const working = transfer.step === "working";
  const title = transfer.kind === "export" ? "Export graph" : transfer.kind === "update" ? "Update graph" : "Import graph";
  const dismiss = working ? () => undefined : onClose;
  return (
    <Modal open onClose={dismiss} className="max-w-md" ariaLabel={title}>
      <div className="w-full space-y-4 overflow-y-auto overscroll-contain p-5 short:space-y-3 short:p-4">
        <h2 className="text-read font-semibold text-neutral-50 [overflow-wrap:anywhere]">{title}</h2>
        {transfer.step === "working" && transfer.kind === "export" && (
          <div className="space-y-2">
            {transfer.total !== null && transfer.total > 0 ? (
              <UploadProgressBar
                label="Downloading"
                progress={{ fraction: transfer.received / transfer.total, sent: transfer.received, total: transfer.total, fileName: `“${transfer.graphName}”`, fileIndex: 1, fileCount: 1 }}
              />
            ) : (
              <Working>
                {transfer.received > 0 ? `Downloading “${transfer.graphName}”: ${formatBytes(transfer.received)}…` : `Writing “${transfer.graphName}” to a file…`}
              </Working>
            )}
            <Steps steps={["Write the file", "Download it"]} at={transfer.total !== null || transfer.received > 0 ? 1 : 0} />
          </div>
        )}
        {transfer.step === "working" && transfer.kind === "import" && (
          <div className="space-y-2">
            {transfer.total > 0 && transfer.sent >= transfer.total ? (
              <Working>Unpacking and checking “{transfer.fileName}”…</Working>
            ) : (
              <UploadProgressBar
                label="Uploading"
                progress={{ fraction: transfer.total > 0 ? transfer.sent / transfer.total : 0, sent: transfer.sent, total: transfer.total, fileName: transfer.fileName, fileIndex: 1, fileCount: 1 }}
              />
            )}
            <Steps steps={["Upload the file", "Unpack and check it"]} at={transfer.total > 0 && transfer.sent >= transfer.total ? 1 : 0} />
            <p role="status" className="text-xs leading-relaxed text-neutral-500">
              The graph arrives with its concepts and links: nothing is linked again.
            </p>
          </div>
        )}
        {transfer.step === "done" && transfer.kind === "export" && (
          <div role="status" className="space-y-1.5 text-ui leading-relaxed">
            <p className="flex items-start gap-2 text-neutral-200">
              <CheckCircle2 size={14} aria-hidden className="mt-[3px] shrink-0 text-ok" />
              <span className="min-w-0 break-words">
                Exported “{transfer.graphName}” as {transfer.fileName} ({formatBytes(transfer.bytes)}).
              </span>
            </p>
            <p className="text-pretty text-neutral-400">
              Import it in another Orquester's Knowledge tab. The file holds this graph's documents as plain text: send it the way you would send them.
            </p>
          </div>
        )}
        {transfer.step === "done" && transfer.kind === "import" && (
          <div role="status" className="space-y-1.5 text-ui leading-relaxed">
            <p className="flex items-start gap-2 text-neutral-200">
              <CheckCircle2 size={14} aria-hidden className="mt-[3px] shrink-0 text-ok" />
              <span className="min-w-0 break-words">
                Imported “{transfer.result.graph.name}”: {importedGraphText(transfer.result.imported)}.
              </span>
            </p>
            <p className="text-pretty text-neutral-400">
              No chat sees it yet. Open it to chats without a profile in “Edit”, or pick it in an Agent Profile.
            </p>
            {transfer.result.graph.error && <ErrorLine>It was imported but could not be opened: {transfer.result.graph.error}</ErrorLine>}
          </div>
        )}
        {transfer.step === "done" && transfer.kind === "update" && (
          <div role="status" className="space-y-1.5 text-ui leading-relaxed">
            <p className="flex items-start gap-2 text-neutral-200">
              <CheckCircle2 size={14} aria-hidden className="mt-[3px] shrink-0 text-ok" />
              <span className="min-w-0 break-words">{updatedGraphText(transfer.result.graph.name, transfer.result.applied)}.</span>
            </p>
            {transfer.result.graph.error && <ErrorLine>It was updated but could not be opened: {transfer.result.graph.error}</ErrorLine>}
          </div>
        )}
        {transfer.step === "failed" && <ErrorLine className="text-ui">{transfer.message}</ErrorLine>}
        <div className="flex justify-end pt-1">
          <Button type="button" variant={transfer.step === "done" ? undefined : "secondary"} disabled={working} onClick={onClose}>
            {transfer.step === "done" ? "Done" : "Close"}
          </Button>
        </div>
      </div>
    </Modal>
  );
};

/** A step that shows no measure of its own: that it runs, and what is happening. */
const Working: React.FC<{ children: React.ReactNode }> = ({ children }) => (
  <p role="status" className="flex items-center gap-2.5 text-ui text-neutral-200">
    <ActivityPulse size={12} />
    <span className="min-w-0 break-words">{children}</span>
  </p>
);

/** The transfer's steps, the current one marked: "Step 2 of 2 · Download it". */
const Steps: React.FC<{ steps: readonly string[]; at: number }> = ({ steps, at }) => (
  <p className="text-xs tabular-nums text-neutral-500">
    Step {at + 1} of {steps.length} · {steps[at]}
  </p>
);
