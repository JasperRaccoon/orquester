// A graph's file on its way (export/import spec, "What the user sees"): the graph
// shown being written to a file and downloaded, or a picked graph file being
// uploaded and made a new graph. One dialog for both: what is happening, then
// what arrived (or why not). It cannot be dismissed while the work is in flight.

import React from "react";
import { CheckCircle2, Loader2 } from "lucide-react";
import type { ImportKnowledgeGraphResponse } from "@orquester/api";

import { Button, Modal, UploadProgressBar } from "../ui";
import { formatBytes } from "../system/system-format";
import { ErrorLine } from "./parts";
import { importedGraphText } from "./knowledge.logic";

export type KnowledgeGraphTransfer =
  | { kind: "export"; step: "working"; graphName: string }
  | { kind: "export"; step: "done"; graphName: string; fileName: string; bytes: number }
  | { kind: "import"; step: "working"; fileName: string; sent: number; total: number }
  | { kind: "import"; step: "done"; fileName: string; result: ImportKnowledgeGraphResponse }
  | { kind: "export" | "import"; step: "failed"; message: string };

export interface KnowledgeGraphTransferDialogProps {
  transfer: KnowledgeGraphTransfer | null;
  onClose: () => void;
}

export const KnowledgeGraphTransferDialog: React.FC<KnowledgeGraphTransferDialogProps> = ({ transfer, onClose }) => {
  if (!transfer) return null;
  const working = transfer.step === "working";
  const title = transfer.kind === "export" ? "Export graph" : "Import graph";
  const dismiss = working ? () => undefined : onClose;
  return (
    <Modal open onClose={dismiss} className="max-w-md" ariaLabel={title}>
      <div className="w-full space-y-4 p-5">
        <h2 className="text-sm font-medium text-neutral-100">{title}</h2>
        {transfer.step === "working" && transfer.kind === "export" && (
          <p role="status" className="flex items-center gap-2 text-xs text-neutral-300">
            <Loader2 size={13} aria-hidden className="shrink-0 motion-safe:animate-spin" />
            <span className="min-w-0">Writing “{transfer.graphName}” to a file…</span>
          </p>
        )}
        {transfer.step === "working" && transfer.kind === "import" && (
          <div className="space-y-2">
            <UploadProgressBar
              label={transfer.total > 0 && transfer.sent >= transfer.total ? "Unpacking" : "Uploading"}
              progress={{ fraction: transfer.total > 0 ? transfer.sent / transfer.total : 0, sent: transfer.sent, total: transfer.total, fileName: transfer.fileName, fileIndex: 1, fileCount: 1 }}
            />
            <p role="status" className="text-[11px] leading-relaxed text-neutral-500">
              The graph arrives with its concepts and links: nothing is linked again.
            </p>
          </div>
        )}
        {transfer.step === "done" && transfer.kind === "export" && (
          <div role="status" className="space-y-1.5 text-xs leading-relaxed">
            <p className="flex items-start gap-2 text-neutral-200">
              <CheckCircle2 size={13} aria-hidden className="mt-0.5 shrink-0 text-ok" />
              <span className="min-w-0 break-words">
                Exported “{transfer.graphName}” as {transfer.fileName} ({formatBytes(transfer.bytes)}).
              </span>
            </p>
            <p className="text-neutral-500">
              Import it in another Orquester's Knowledge tab. The file holds this graph's documents as plain text: send it the way you would send them.
            </p>
          </div>
        )}
        {transfer.step === "done" && transfer.kind === "import" && (
          <div role="status" className="space-y-1.5 text-xs leading-relaxed">
            <p className="flex items-start gap-2 text-neutral-200">
              <CheckCircle2 size={13} aria-hidden className="mt-0.5 shrink-0 text-ok" />
              <span className="min-w-0 break-words">
                Imported “{transfer.result.graph.name}”: {importedGraphText(transfer.result.imported)}.
              </span>
            </p>
            <p className="text-neutral-500">
              No chat sees it yet. Open it to chats without a profile in “Edit”, or pick it in an Agent Profile.
            </p>
            {transfer.result.graph.error && <ErrorLine>It was imported but could not be opened: {transfer.result.graph.error}</ErrorLine>}
          </div>
        )}
        {transfer.step === "failed" && <ErrorLine>{transfer.message}</ErrorLine>}
        <div className="flex justify-end pt-1">
          <Button type="button" size="sm" variant={transfer.step === "failed" ? "ghost" : undefined} disabled={working} onClick={onClose}>
            {transfer.step === "done" ? "Done" : "Close"}
          </Button>
        </div>
      </div>
    </Modal>
  );
};
