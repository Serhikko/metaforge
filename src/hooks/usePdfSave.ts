import { useCallback, useRef, useState } from "react";
import { errorCode, errorMessage } from "@/lib/ipc";
import type { SaveResult } from "@/types/ipc";

export type SaveStatus =
  | { state: "idle" }
  | { state: "saving" }
  | { state: "saved"; result: SaveResult }
  | { state: "cancelled" }
  /** `context` is what the refused save was started with (see usePdfSave). */
  | { state: "failed"; code: string | null; message: string; context: string };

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
 *
 * Answering repeats the refused save exactly as it was started, so a save is started with a `context`: a
 * token for everything on screen it was started with. The caller offers an answer only while its context
 * is still the refused save's, and confirm() checks it again.
 * onBusyChange hears when a save starts and when it has finished, whatever its result.
 */
export function usePdfSave(onSaved: (result: SaveResult) => void, onBusyChange: (busy: boolean) => void) {
  const [status, setStatus] = useState<SaveStatus>({ state: "idle" });
  const last = useRef<{ runner: SaveRunner; confirmations: Confirmations; context: string } | null>(null);

  const run = useCallback(
    (runner: SaveRunner, confirmations: Confirmations, context: string) => {
      last.current = { runner, confirmations, context };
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
        .catch((cause: unknown) =>
          setStatus({ state: "failed", code: errorCode(cause), message: errorMessage(cause), context }),
        )
        .finally(() => onBusyChange(false));
    },
    [onSaved, onBusyChange],
  );

  const save = useCallback((runner: SaveRunner, context: string) => run(runner, NONE, context), [run]);

  const confirm = useCallback(
    (answer: keyof Confirmations, context: string) => {
      const previous = last.current;
      if (previous?.context === context) run(previous.runner, { ...previous.confirmations, [answer]: true }, context);
    },
    [run],
  );

  return { status, saving: status.state === "saving", save, confirm };
}
