import { useCallback, useEffect, useRef, useState } from "react";
import { errorCode, errorMessage, ipc } from "@/lib/ipc";
import type { FileId, FileSummary, RouteDecision } from "@/types/ipc";

export type RouteState =
  | { state: "loading" }
  | { state: "done"; route: RouteDecision }
  | { state: "failed"; code: string | null; message: string };

export interface Routes {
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
 * `routes` once `file`'s identification is `state`. A finished one becomes the file's last route. Otherwise
 * the last route stays only with `keepLast` (a file a save replaced, or that changed on disk), also when
 * identifying it again fails, say while a scanner holds it: its inspector stays, with the save's result, and
 * its own reading says what failed. "Try again" identifies without it, so a failure then shows as it is.
 */
export function withRoute(routes: Routes, file: FileSummary, state: RouteState, keepLast: boolean): Routes {
  const lastDone =
    state.state === "done" ? { ...routes.lastDone, [file.id]: state } : keepLast ? routes.lastDone : without(routes.lastDone, file.id);
  return { byKey: { ...routes.byKey, [fileKey(file)]: state }, lastDone };
}

/** The route `file` is shown with: its own identification once done, else the last route it had. */
export function routeFor(routes: Routes, file: FileSummary): RouteState {
  const current = routes.byKey[fileKey(file)];
  if (current?.state === "done") return current;
  return routes.lastDone[file.id] ?? current ?? { state: "loading" };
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
    started.current.add(fileKey(file));
    setRoutes((current) => withRoute(current, file, { state: "loading" }, keepLast));
    queue.current = queue.current.then(() =>
      ipc
        .identifyFile(file.id, allowCloudRecall)
        .then((route) => setRoutes((current) => withRoute(current, file, { state: "done", route }, keepLast)))
        .catch((cause: unknown) => {
          const failed: RouteState = { state: "failed", code: errorCode(cause), message: errorMessage(cause) };
          setRoutes((current) => withRoute(current, file, failed, keepLast));
        }),
    );
  }, []);

  useEffect(() => {
    for (const file of files) {
      if (!started.current.has(fileKey(file))) identify(file, false, true);
    }
  }, [files, identify]);

  const routeOf = useCallback((file: FileSummary): RouteState => routeFor(routes, file), [routes]);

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
