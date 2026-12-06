import { useCallback, useEffect, useState } from "react";
import { errorCode, errorMessage, ipc } from "@/lib/ipc";
import type { FileId, PdfReport } from "@/types/ipc";

export type Inspection =
  | { state: "loading" }
  | { state: "done"; report: PdfReport; revision: number }
  | { state: "failed"; code: string | null; message: string };

interface Settled {
  key: string;
  inspection: Exclude<Inspection, { state: "loading" }>;
}

/**
 * Inspects one PDF, and again after refresh(). Mount it once per file (key the component by FileId), so a
 * permission to download an online-only file never carries over to another file.
 */
export function usePdfInspection(id: FileId) {
  const [revision, setRevision] = useState(0);
  const [allowCloudRecall, setAllowCloudRecall] = useState(false);
  const [settled, setSettled] = useState<Settled | null>(null);
  const key = `${id}:${revision}:${allowCloudRecall}`;

  useEffect(() => {
    let disposed = false;
    ipc
      .inspectPdf(id, allowCloudRecall)
      .then((report) => {
        if (!disposed) setSettled({ key, inspection: { state: "done", report, revision } });
      })
      .catch((cause: unknown) => {
        if (!disposed) setSettled({ key, inspection: { state: "failed", code: errorCode(cause), message: errorMessage(cause) } });
      });
    return () => {
      disposed = true;
    };
  }, [id, key, revision, allowCloudRecall]);

  // Until the answer for the current request arrives, the panel shows that it is reading the file.
  const inspection: Inspection = settled?.key === key ? settled.inspection : { state: "loading" };
  const refresh = useCallback(() => setRevision((current) => current + 1), []);
  const allowDownload = useCallback(() => setAllowCloudRecall(true), []);
  return { inspection, refresh, allowDownload };
}
