import { useCallback, useEffect, useState } from "react";
import { errorCode, errorMessage, ipc } from "@/lib/ipc";
import type { FileSummary, PdfReport } from "@/types/ipc";

export type Inspection =
  | { state: "loading" }
  /** `key` names the reading: the same key, the same file as read and the same report. */
  | { state: "done"; report: PdfReport; key: string }
  | { state: "failed"; code: string | null; message: string };

interface Settled {
  key: string;
  inspection: Exclude<Inspection, { state: "loading" }>;
}

/**
 * Inspects one PDF: again after refresh(), and again when its entry in the list changes (the file was
 * changed on disk and added again), so the report never describes content that is gone. Mount it once per
 * file (key the component by FileId), so a permission to download an online-only file never carries over
 * to another file.
 */
export function usePdfInspection(file: FileSummary) {
  const { id, modifiedUtc, sizeBytes } = file;
  const [revision, setRevision] = useState(0);
  const [allowCloudRecall, setAllowCloudRecall] = useState(false);
  const [settled, setSettled] = useState<Settled | null>(null);
  const key = `${id}:${modifiedUtc}:${sizeBytes}:${revision}:${allowCloudRecall}`;

  useEffect(() => {
    let disposed = false;
    ipc
      .inspectPdf(id, allowCloudRecall)
      .then((report) => {
        if (!disposed) setSettled({ key, inspection: { state: "done", report, key } });
      })
      .catch((cause: unknown) => {
        if (!disposed) setSettled({ key, inspection: { state: "failed", code: errorCode(cause), message: errorMessage(cause) } });
      });
    return () => {
      disposed = true;
    };
  }, [id, key, allowCloudRecall]);

  // Until the answer for the current request arrives, the panel shows that it is reading the file.
  const inspection: Inspection = settled?.key === key ? settled.inspection : { state: "loading" };
  const refresh = useCallback(() => setRevision((current) => current + 1), []);
  const allowDownload = useCallback(() => setAllowCloudRecall(true), []);
  return { inspection, key, refresh, allowDownload };
}
