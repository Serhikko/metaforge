import { useEffect, useState } from "react";
import { ipc } from "@/lib/ipc";
import type { FileId, NamedStream } from "@/types/ipc";

interface Settled {
  key: string;
  streams: NamedStream[] | null;
}

/**
 * The named data streams a file carries besides its content and Windows' download mark (ADR-021), which
 * replacing the original keeps unless the user asks to remove them. Read while `wanted` (the user chose to
 * replace the original), and again for each new reading of the file (`key`). Null until the answer for the
 * current reading arrives, and when they could not be listed (then nothing is offered).
 */
export function useOtherStreams(id: FileId, key: string, wanted: boolean): NamedStream[] | null {
  const [settled, setSettled] = useState<Settled | null>(null);

  useEffect(() => {
    if (!wanted) return;
    let disposed = false;
    ipc
      .listOtherStreams(id)
      .then((streams) => {
        if (!disposed) setSettled({ key, streams });
      })
      .catch(() => {
        if (!disposed) setSettled({ key, streams: null });
      });
    return () => {
      disposed = true;
    };
  }, [id, key, wanted]);

  return wanted && settled?.key === key ? settled.streams : null;
}
