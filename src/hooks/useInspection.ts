import { useCallback, useEffect, useState } from "react";
import { errorCode, errorMessage } from "@/lib/ipc";
import type { FileId, FileSummary } from "@/types/ipc";

export type Inspection<T> =
  | { state: "loading" }
  /** `key` names the reading: the same key, the same file as read and the same report. */
  | { state: "done"; report: T; key: string }
  | { state: "failed"; code: string | null; message: string };

/**
 * Reads one file. `allowCloudRecall`: the user agreed that an online-only file may be downloaded to read it.
 * `deep`: the engine's slower, fuller reading, where it has one (embedded and timed metadata of media).
 * Must be a stable function (an `ipc` member), or the file is read again on every render.
 */
export type Reader<T> = (id: FileId, allowCloudRecall: boolean, deep: boolean) => Promise<T>;

interface Settled<T> {
  key: string;
  inspection: Exclude<Inspection<T>, { state: "loading" }>;
}

/**
 * Inspects one file with `read`: again after refresh(), again when its entry in the list changes (the file
 * was changed on disk and added again), and again when a deep reading is asked for, so the report never
 * describes content that is gone. Mount it once per file (key the component by FileId), so a permission to
 * download an online-only file never carries over to another file.
 */
export function useInspection<T>(file: FileSummary, read: Reader<T>) {
  const { id, modifiedUtc, sizeBytes } = file;
  const [revision, setRevision] = useState(0);
  const [allowCloudRecall, setAllowCloudRecall] = useState(false);
  const [deep, setDeep] = useState(false);
  const [settled, setSettled] = useState<Settled<T> | null>(null);
  const key = `${id}:${modifiedUtc}:${sizeBytes}:${revision}:${allowCloudRecall}:${deep}`;

  useEffect(() => {
    let disposed = false;
    read(id, allowCloudRecall, deep)
      .then((report) => {
        if (!disposed) setSettled({ key, inspection: { state: "done", report, key } });
      })
      .catch((cause: unknown) => {
        if (!disposed) setSettled({ key, inspection: { state: "failed", code: errorCode(cause), message: errorMessage(cause) } });
      });
    return () => {
      disposed = true;
    };
  }, [id, key, allowCloudRecall, deep, read]);

  // Until the answer for the current request arrives, the panel shows that it is reading the file.
  const inspection: Inspection<T> = settled?.key === key ? settled.inspection : { state: "loading" };
  const refresh = useCallback(() => setRevision((current) => current + 1), []);
  const allowDownload = useCallback(() => setAllowCloudRecall(true), []);
  const readDeeply = useCallback(() => setDeep(true), []);
  return { inspection, key, refresh, allowDownload, allowCloudRecall, deep, readDeeply };
}
