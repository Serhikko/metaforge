import { useCallback, useRef, useState } from "react";
import { errorCode, errorMessage } from "@/lib/ipc";
import type { SaveResult } from "@/types/ipc";

export type SaveStatus =
  | { state: "idle" }
  | { state: "saving" }
  | { state: "saved"; result: SaveResult }
  | { state: "cancelled" }
  | { state: "failed"; code: string | null; message: string };

/** What the user agreed to after MetaForge refused and asked. */
export interface Confirmations {
  /** A signed PDF may be changed: the copy's signature will no longer be valid. */
  breakSignature: boolean;
  /** An online-only file may be downloaded by its sync program so that it can be read. */
  cloudRecall: boolean;
  /** A read-only original may be replaced (its attribute is cleared and put back). */
  readonly: boolean;
}

/** The refusals the user can answer, and the confirmation each answer gives. */
export const CONFIRMABLE: Record<string, keyof Confirmations> = {
  pdf_signed: "breakSignature",
  cloud_placeholder: "cloudRecall",
  read_only_file: "readonly",
};

const NONE: Confirmations = { breakSignature: false, cloudRecall: false, readonly: false };

/** Starts a save with what the user has confirmed so far; resolves to null when Save As was cancelled. */
export type SaveRunner = (confirmations: Confirmations) => Promise<SaveResult | null>;

/**
 * Runs one save at a time. Every new save starts without confirmations; confirm() answers the refusal of
 * the last one and runs it again, so each confirmation covers only the save it was given for.
 * onBusyChange hears when a save starts and when it has finished, whatever its result.
 */
export function usePdfSave(onSaved: (result: SaveResult) => void, onBusyChange: (busy: boolean) => void) {
  const [status, setStatus] = useState<SaveStatus>({ state: "idle" });
  const last = useRef<{ runner: SaveRunner; confirmations: Confirmations } | null>(null);

  const run = useCallback(
    (runner: SaveRunner, confirmations: Confirmations) => {
      last.current = { runner, confirmations };
      setStatus({ state: "saving" });
      onBusyChange(true);
      runner(confirmations)
        .then((result) => {
          if (result === null) {
            setStatus({ state: "cancelled" });
            return;
          }
          setStatus({ state: "saved", result });
          onSaved(result);
        })
        .catch((cause: unknown) => setStatus({ state: "failed", code: errorCode(cause), message: errorMessage(cause) }))
        .finally(() => onBusyChange(false));
    },
    [onSaved, onBusyChange],
  );

  const save = useCallback((runner: SaveRunner) => run(runner, NONE), [run]);

  const confirm = useCallback(
    (answer: keyof Confirmations) => {
      const previous = last.current;
      if (previous) run(previous.runner, { ...previous.confirmations, [answer]: true });
    },
    [run],
  );

  return { status, saving: status.state === "saving", save, confirm };
}
