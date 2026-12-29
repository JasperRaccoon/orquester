import React, { useEffect, useMemo, useState } from "react";
import { rewriteSelfAnchors } from "../../../lib/html-preview";
import { PreviewSourceViewer, usePreviewSource } from "./PreviewSourceViewer";
import type { TextViewerProps } from "./text-viewer";

/** HTML viewer with a Preview | Source toggle: the preview is the file itself, its scripts inert. */
export const HtmlViewer: React.FC<TextViewerProps> = (props) => {
  const source = usePreviewSource(props);
  const { name } = source;
  const { content, state } = source.file;
  // Self-referential TOC links (href="<thisfile>#x") are rewritten to bare fragments.
  const previewHtml = useMemo(() => rewriteSelfAnchors(content, name), [content, name]);
  const [blobUrl, setBlobUrl] = useState<string | null>(null);
  useEffect(() => {
    if (state !== "idle") {
      setBlobUrl(null);
      return;
    }
    const url = URL.createObjectURL(new Blob([previewHtml], { type: "text/html" }));
    setBlobUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [previewHtml, state]);

  return <PreviewSourceViewer source={source} blobUrl={blobUrl} frameClassName="bg-white" />;
};
