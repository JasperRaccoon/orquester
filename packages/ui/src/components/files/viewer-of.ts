import { detectFileKind, extOf, type FileKind, type FileKindInfo } from "../../lib/file-kind";
import { isWhiteboardFile } from "../../lib/whiteboard";

/** The file's kind, and the view it opens in: the kind's own, except for delimited text and drawings. */
export function viewerOf(name: string, whiteboardsOn: boolean): FileKindInfo & { viewer: FileKind | "table" | "whiteboard" } {
  const info = detectFileKind(name);
  if (whiteboardsOn && isWhiteboardFile(name)) return { ...info, viewer: "whiteboard" };
  return { ...info, viewer: ["csv", "tsv"].includes(extOf(name)) ? "table" : info.kind };
}
