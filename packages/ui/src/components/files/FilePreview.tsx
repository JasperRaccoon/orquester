import React, { useCallback, useState } from "react";
import { FileCode, PenTool } from "lucide-react";
import { EXCALIDRAW_PLUGIN_ID } from "@orquester/api";
import { Button } from "../ui";
import { Editor } from "./Editor";
import { FileHeader, SaveButton, TextFileStatus, ViewerMessage } from "./FileHeader";
import { ImageViewer } from "./viewers/ImageViewer";
import { BinaryCard } from "./viewers/BinaryCard";
import { MediaViewer } from "./viewers/MediaViewer";
import { ArchiveViewer } from "./viewers/ArchiveViewer";
import { ParquetViewer } from "./viewers/ParquetViewer";
import { HtmlViewer } from "./viewers/HtmlViewer";
import { MarkdownViewer } from "./viewers/MarkdownViewer";
import { CsvViewer } from "./viewers/CsvViewer";
import { baseName, type FileJump, type TextViewerProps } from "./viewers/text-viewer";
import { useApi } from "../../context/orquester-context";
import { useFileText } from "../../hooks";
import { detectFileKind, extOf, PREVIEW_CAP_BY_KIND, DOWNLOAD_MAX_BYTES } from "../../lib/file-kind";
import { isGlobalPluginEnabled } from "../../lib/plugins-state";
import { isWhiteboardFile } from "../../lib/whiteboard";
import { useAppStore } from "../../store/app";
import { EmptyState } from "../main/EmptyState";
import { LazyBoundary, lazyNamed } from "../ui/lazy";

// pdf.js loads with the first PDF opened.
const PdfViewer = lazyNamed(() => import("./viewers/PdfViewer"), "PdfViewer");

/**
 * File viewer dispatcher: classifies the selected file and mounts the right
 * viewer. Text stays in CodeMirror (editable + saveable); binary kinds render
 * from raw bytes (or a download card when over their size cap).
 */
export const FilePreview: React.FC<
  FileJump & {
    path: string;
    size: number;
    onBack: () => void;
    /** boxes: false when the project's box has no archive-listing tool. */
    archivePreview?: boolean;
  }
> = ({ path, size, onBack, archivePreview = true, ...jump }) => {
  const api = useApi();
  const fetchBytes = useCallback((p: string, signal?: AbortSignal) => api.readFileBytes(p, signal), [api]);
  const whiteboardsOn = useAppStore((s) => isGlobalPluginEnabled(s.plugins, EXCALIDRAW_PLUGIN_ID));

  const name = baseName(path);
  const { kind, mime } = detectFileKind(name);

  // An Excalidraw drawing, while the whiteboard plugin is on: offered in a whiteboard tab.
  if (whiteboardsOn && isWhiteboardFile(name)) {
    return (
      <WhiteboardFilePreview
        key={path}
        path={path}
        text={<TextPreview path={path} mime={mime} size={size} onBack={onBack} {...jump} />}
        onBack={onBack}
      />
    );
  }

  // Each of these reads the file as text and owns its header: edits save, a
  // search jump lands on its line.
  const text = { path, onBack, ...jump };
  if (kind === "text" && ["csv", "tsv"].includes(extOf(name))) return <CsvViewer key={path} {...text} size={size} />;
  if (kind === "text") return <TextPreview {...text} mime={mime} size={size} />;
  // HTML and Markdown render in a sandboxed iframe, with their source a switch away.
  if (kind === "html") return <HtmlViewer {...text} />;
  if (kind === "markdown") return <MarkdownViewer {...text} />;

  // Parquet is windowed from the daemon (no byte fetch) — size caps don't apply.
  if (kind === "parquet") {
    return (
      <>
        <FileHeader path={path} onBack={onBack} />
        <div className="min-h-0 flex-1 overflow-hidden">
          <ParquetViewer path={path} name={name} size={size} mime={mime} fetchBytes={fetchBytes} />
        </div>
      </>
    );
  }

  const isMedia = kind === "audio" || kind === "video";
  // Over HTTP, audio and video play straight from the download URL: the player
  // fetches byte ranges as it plays and seeks, so no size cap applies. The
  // desktop socket has no such URL and keeps the in-memory path below.
  const streamUrl = isMedia ? api.buildDownloadUrl(path) : null;
  const overCeiling = !streamUrl && size > DOWNLOAD_MAX_BYTES;
  const overPreview = !streamUrl && size > PREVIEW_CAP_BY_KIND[kind];

  let body: React.ReactNode;
  if (isMedia && streamUrl) {
    body = <MediaViewer kind={kind} src={streamUrl} />;
  } else if (overCeiling) {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable={false} title="Too large to preview" fetchBytes={fetchBytes} />
    );
  } else if (overPreview) {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Too large to preview" fetchBytes={fetchBytes} />
    );
  } else if (kind === "image") {
    body = <ImageViewer path={path} mime={mime} size={size} fetchBytes={fetchBytes} />;
  } else if (isMedia) {
    body = <MediaViewer kind={kind} buffered={{ path, mime, fetchBytes }} />;
  } else if (kind === "archive") {
    body = (
      <ArchiveViewer path={path} name={name} size={size} mime={mime} fetchBytes={fetchBytes} previewable={archivePreview} />
    );
  } else if (kind === "pdf") {
    body = (
      <LazyBoundary>
        <PdfViewer path={path} fetchBytes={fetchBytes} />
      </LazyBoundary>
    );
  } else {
    body = (
      <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="No preview for this kind of file" fetchBytes={fetchBytes} />
    );
  }

  return (
    <>
      <FileHeader path={path} onBack={onBack} />
      <div className="min-h-0 flex-1 overflow-hidden">{body}</div>
    </>
  );
};

/** An `.excalidraw` file: open it in a whiteboard tab, or edit its JSON as text (`text`). */
const WhiteboardFilePreview: React.FC<{ path: string; text: React.ReactNode; onBack: () => void }> = ({ path, text, onBack }) => {
  const openWhiteboard = useAppStore((s) => s.openWhiteboard);
  const [asText, setAsText] = useState(false);
  if (asText) return <>{text}</>;
  return (
    <>
      <FileHeader path={path} onBack={onBack} />
      <EmptyState
        icon={<PenTool size={26} strokeWidth={1.6} aria-hidden />}
        title="Excalidraw drawing"
        description="Open it in a whiteboard tab to see and edit it."
        action={
          <>
            <Button size="sm" onClick={() => openWhiteboard(path)}>
              <PenTool size={13} aria-hidden /> Open in Whiteboard
            </Button>
            <Button size="sm" variant="secondary" onClick={() => setAsText(true)}>
              <FileCode size={13} aria-hidden /> Edit as text
            </Button>
          </>
        }
      />
    </>
  );
};

/** Text files: CodeMirror editor with save — plus a null-byte -> binary card
 *  guard so an unknown-extension binary never renders as mojibake. */
const TextPreview: React.FC<TextViewerProps & { mime: string; size: number }> = ({ path, mime, size, onBack, ...jump }) => {
  const api = useApi();
  const fetchBytes = useCallback((p: string, signal?: AbortSignal) => api.readFileBytes(p, signal), [api]);
  const file = useFileText(path);
  const { content, setContent, original, truncated, state, save } = file;

  const name = baseName(path);
  // Same NUL-byte guard the original viewer used to force read-only;
  // written via fromCharCode to keep the source copy-paste-safe (no literal NUL).
  const isBinary = content.includes(String.fromCharCode(0));
  const readOnly = truncated || isBinary;
  const dirty = !readOnly && content !== original;

  return (
    <>
      <FileHeader
        path={path}
        onBack={onBack}
        status={(compact) => (isBinary ? null : <TextFileStatus file={file} dirty={dirty} compact={compact} />)}
        actions={(compact) => <SaveButton file={file} dirty={dirty} compact={compact} />}
      />
      <div className="min-h-0 flex-1 overflow-hidden">
        {state === "loading" && <ViewerMessage>Loading…</ViewerMessage>}
        {state === "error" && <ViewerMessage tone="error">Could not read this file. It may have been moved or deleted.</ViewerMessage>}
        {state === "idle" && isBinary && (
          <BinaryCard path={path} name={name} size={size} mime={mime} downloadable title="Binary file" fetchBytes={fetchBytes} />
        )}
        {state === "idle" && !isBinary && (
          <Editor filename={name} value={content} readOnly={readOnly} {...jump} onChange={setContent} onSave={() => void save()} />
        )}
      </div>
    </>
  );
};
