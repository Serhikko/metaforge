import { useEffect, useState } from "react";
import { errorMessage, ipc, onExifToolStatus } from "@/lib/ipc";
import type { ExifToolStatus } from "@/types/ipc";

/** Result of the startup `exiftool -ver` probe that Rust runs in the background. */
export function useExifToolStatus(): ExifToolStatus {
  const [status, setStatus] = useState<ExifToolStatus>({ state: "checking" });

  useEffect(() => {
    let disposed = false;
    const unlisten = onExifToolStatus(setStatus);
    ipc
      .exiftoolStatus()
      .then((current) => {
        // The event may already have delivered a final result; never overwrite it with "checking".
        if (!disposed && current.state !== "checking") setStatus(current);
      })
      .catch((cause: unknown) => {
        if (!disposed) setStatus({ state: "failed", reason: errorMessage(cause) });
      });
    return () => {
      disposed = true;
      void unlisten.then((stop) => stop());
    };
  }, []);

  return status;
}
