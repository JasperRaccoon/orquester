import { useEffect, useMemo, useState } from "react";
import type { GitFileChange, GitFileStatus } from "@orquester/api";
import { useApi } from "../../context/orquester-context";
import { subscribeProjectGit, subscribeProjectGitNudge } from "../git/git-watch";

export interface GitMarks {
  /** What git says about a path. An untracked folder is listed as itself, not file by file. */
  status: ReadonlyMap<string, GitFileStatus>;
  /** Changed files somewhere below a folder. */
  inside: ReadonlyMap<string, number>;
}

/**
 * The working tree's changes under `root`, by absolute path, for a file tree to
 * show beside its names. Reads once when it becomes active, then follows the
 * daemon's own pushes; empty for a folder that is not a repository.
 */
export function useGitMarks(root: string, active: boolean): GitMarks {
  const api = useApi();
  const [files, setFiles] = useState<readonly GitFileChange[]>([]);

  useEffect(() => setFiles([]), [root]);
  useEffect(() => {
    if (!active || !root) return undefined;
    let alive = true;
    const read = () => {
      api
        .gitStatus(root)
        .then((status) => alive && setFiles(status.files))
        .catch(() => undefined); // the tree is complete without its marks
    };
    read();
    const offPush = subscribeProjectGit(api, root, {
      onChange: ({ status }) => setFiles(status.files),
      onState: () => undefined
    });
    const offNudge = subscribeProjectGitNudge(root, read);
    return () => {
      alive = false;
      offPush();
      offNudge();
    };
  }, [api, root, active]);

  return useMemo(() => {
    const base = root.replace(/\/$/, "");
    const status = new Map<string, GitFileStatus>();
    const inside = new Map<string, number>();
    for (const file of files) {
      const path = `${base}/${file.path.replace(/\/$/, "")}`;
      status.set(path, file.status);
      for (let dir = path.slice(0, path.lastIndexOf("/")); dir.length > base.length; dir = dir.slice(0, dir.lastIndexOf("/"))) {
        inside.set(dir, (inside.get(dir) ?? 0) + 1);
      }
    }
    return { status, inside };
  }, [files, root]);
}
