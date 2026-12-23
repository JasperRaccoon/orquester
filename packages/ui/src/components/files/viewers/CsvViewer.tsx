import React, { useMemo, useState } from "react";
import { Table2 } from "lucide-react";
import { Editor } from "../Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage, ViewSwitch } from "../FileHeader";
import { useFileText } from "../../../hooks";
import { formatBytes } from "../../system/system-format";
import { parseCsv, sortCsvRows } from "../csv";
import { BinaryCard } from "./BinaryCard";
import { DataTable, type TableSort } from "./DataTable";
import { baseName, isBinaryText, useSourceOnJump, type TextViewerProps } from "./text-viewer";

/** CSV and TSV as a table that sorts, with the text behind it (editable, saveable) one switch away. */
export const CsvViewer: React.FC<
  TextViewerProps & {
    size: number;
    mime: string;
    fetchBytes: (path: string, signal?: AbortSignal) => Promise<ArrayBuffer>;
  }
> = ({ path, size, mime, fetchBytes, onBack, ...jump }) => {
  const name = baseName(path);
  const [view, setView] = useState<"table" | "source">(jump.jumpToLine != null ? "source" : "table");
  const file = useFileText(path);
  const { content, setContent, original, truncated, state, save } = file;
  const isBinary = isBinaryText(content);
  const dirty = !truncated && !isBinary && content !== original;
  useSourceOnJump(jump, () => setView("source"));

  const [sort, setSort] = useState<TableSort>(null);
  const showTable = view === "table" && state === "idle" && !isBinary;
  const table = useMemo(() => (showTable ? parseCsv(content, truncated) : null), [showTable, content, truncated]);
  const rows = useMemo(
    () =>
      table && sort && table.columns[sort.index]
        ? sortCsvRows(table.rows, sort.index, table.columns[sort.index]!.numeric, sort.desc)
        : (table?.rows ?? []),
    [table, sort]
  );

  return (
    <>
      <FileHeader
        path={path}
        onBack={onBack}
        status={(compact) => (isBinary ? null : <TextFileStatus file={file} dirty={dirty} compact={compact} />)}
        actions={(compact) => isBinary ? null : (
          <>
            <SaveButton file={file} dirty={dirty} compact={compact} />
            <ViewSwitch
              value={view}
              preview={{ value: "table", label: "Table", icon: <Table2 size={13} aria-hidden /> }}
              compact={compact}
              onChange={setView}
            />
          </>
        )}
      />
      <div className="min-h-0 flex-1 overflow-hidden">
        {state === "loading" && <ViewerMessage>Reading table…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {state === "idle" && isBinary && (
          <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Not UTF-8 text" fetchBytes={fetchBytes} />
        )}
        {table &&
          (table.columns.length === 0 ? (
            <p className="p-5 text-ui text-neutral-400">This file is empty. Switch to Source to add its first line.</p>
          ) : (
            <DataTable
              key={`${path}:${table.columns.length}`}
              columns={table.columns}
              rowCount={rows.length}
              rowAt={(index) => rows[index]}
              sample={table.rows}
              sort={sort}
              onSort={setSort}
              footer={
                <>
                  <span>{formatBytes(size)}</span>
                  {truncated && <span>Only the first megabyte is shown</span>}
                </>
              }
            />
          ))}
        {state === "idle" && !isBinary && view === "source" && (
          <Editor filename={name} value={content} readOnly={truncated} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
