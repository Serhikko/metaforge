import { useCallback, useEffect, useRef, useState } from "react";
import { errorCode, errorMessage, ipc } from "@/lib/ipc";
import type { FileId, FileSummary, RouteDecision } from "@/types/ipc";

export type RouteState =
  | { state: "loading" }
  | { state: "done"; route: RouteDecision }
  | { state: "failed"; code: string | null; message: string };

interface Routes {
  /** Each identification, by the file as it was on disk (fileKey). */
  byKey: Record<string, RouteState>;
  /**
   * The last route each file was identified with, by FileId. A file a save replaced keeps it while it is
   * identified again, so its inspector stays open and shows the save's result instead of closing for a moment.
   */
  lastDone: Record<string, RouteState>;
}

/** Names a file as it is on disk: a file changed since it was identified is identified again. */
function fileKey(file: FileSummary): string {
  return `${file.id}:${file.modifiedUtc}:${file.sizeBytes}`;
}

function without(record: Record<string, RouteState>, id: FileId): Record<string, RouteState> {
  return Object.fromEntries(Object.entries(record).filter(([key]) => key !== id));
}

/**
 * Which engine reads each listed file, decided by its content (identify_file), one file at a time in the
 * order they were added. An online-only file is not downloaded until the user asks (retry(id, true)).
 */
export function useRoutes(files: FileSummary[]) {
  const [routes, setRoutes] = useState<Routes>({ byKey: {}, lastDone: {} });
  const started = useRef(new Set<string>());
  const queue = useRef<Promise<void>>(Promise.resolve());

  const identify = useCallback((file: FileSummary, allowCloudRecall: boolean, keepLast: boolean) => {
    const key = fileKey(file);
    started.current.add(key);
    setRoutes((current) => ({
      byKey: { ...current.byKey, [key]: { state: "loading" } },
      lastDone: keepLast ? current.lastDone : without(current.lastDone, file.id),
    }));
    queue.current = queue.current.then(() =>
      ipc
        .identifyFile(file.id, allowCloudRecall)
        .then((route) => {
          const done: RouteState = { state: "done", route };
          setRoutes((current) => ({ byKey: { ...current.byKey, [key]: done }, lastDone: { ...current.lastDone, [file.id]: done } }));
        })
        .catch((cause: unknown) => {
          const failed: RouteState = { state: "failed", code: errorCode(cause), message: errorMessage(cause) };
          setRoutes((current) => ({ byKey: { ...current.byKey, [key]: failed }, lastDone: without(current.lastDone, file.id) }));
        }),
    );
  }, []);

  useEffect(() => {
    for (const file of files) {
      if (!started.current.has(fileKey(file))) identify(file, false, true);
    }
  }, [files, identify]);

  const routeOf = useCallback(
    (file: FileSummary): RouteState => {
      const current = routes.byKey[fileKey(file)];
      if (current && current.state !== "loading") return current;
      return routes.lastDone[file.id] ?? current ?? { state: "loading" };
    },
    [routes],
  );

  /** Identify a file again: after a failure, or to allow the download of an online-only file. */
  const retry = useCallback(
    (id: FileId, allowCloudRecall: boolean) => {
      const file = files.find((candidate) => candidate.id === id);
      if (file) identify(file, allowCloudRecall, false);
    },
    [files, identify],
  );
  return { routeOf, retry };
}
