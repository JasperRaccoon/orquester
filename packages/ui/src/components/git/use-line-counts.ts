import { useEffect, useMemo, useState } from "react";
import { GIT_WORKING_DIFF_MAX_BYTES, type GitFileChange } from "@orquester/api";
import { useApi } from "../../context/orquester-context";
import { parseDiffFiles } from "./git-diff";

export type LineCount = { additions: number; deletions: number };

/**
 * Lines added and removed per changed file, against the last commit. Read once
 * for the whole tree, again when the list of changes or `reloadToken` does; a
 * file too far down a very long patch simply has no count.
 */
export function useLineCounts(
  projectPath: string,
  files: readonly GitFileChange[],
  reloadToken: number,
  startRead: () => () => void
): ReadonlyMap<string, LineCount> {
  const api = useApi();
  const [counts, setCounts] = useState<ReadonlyMap<string, LineCount>>(new Map());
  const signature = useMemo(() => files.map((file) => `${file.path}|${file.status}`).join("\n"), [files]);
  useEffect(() => {
    if (!signature) {
      setCounts(new Map());
      return;
    }
    const abort = new AbortController();
    const endRead = startRead();
    api
      .gitWorkingDiff(projectPath, GIT_WORKING_DIFF_MAX_BYTES, abort.signal)
      .then((res) => {
        if (abort.signal.aborted) return;
        const changed = parseDiffFiles(res.diff);
        // A cut patch ends inside its last file, whose count would be wrong.
        if (res.truncated) changed.pop();
        setCounts(new Map(changed.filter((file) => !file.binary).map((file) => [file.path, file])));
      })
      .catch(() => {
        /* counts are an extra: the list stands without them */
      })
      .finally(endRead);
    return () => {
      abort.abort();
      endRead();
    };
  }, [api, projectPath, signature, reloadToken, startRead]);
  return counts;
}
