import { useCallback, useEffect, useRef, useState } from "react";
import { errorCode, errorMessage, ipc, newJobId } from "@/lib/ipc";
import type { PreparedSave, SaveChoice, SaveResult } from "@/types/ipc";

/** What the user agreed to after MetaForge refused and asked. Each holds for one change. */
export interface Answers {
  /** A signed PDF may be changed: the copy's signature will no longer be valid. */
  breakSignature: boolean;
  /** An online-only file may be downloaded by its sync program so that it can be read. */
  cloudRecall: boolean;
  /** An Office file's tracked changes may keep their text with "Author" as their author and no dates. */
  anonymiseTrackedChanges: boolean;
}

/** The refusals of a preparation the user can answer, and the answer each gives. */
export const PREPARE_ANSWERS: Record<string, keyof Answers> = {
  pdf_signed: "breakSignature",
  cloud_placeholder: "cloudRecall",
  tracked_changes_present: "anonymiseTrackedChanges",
};

export const ANSWER_LABELS: Record<keyof Answers, string> = {
  breakSignature: "Continue; the saved file's signature will no longer be valid",
  cloudRecall: "Download the file and continue",
  anonymiseTrackedChanges: "Keep the tracked changes, with \"Author\" as their author and without dates",
};

const NO_ANSWERS: Answers = { breakSignature: false, cloudRecall: false, anonymiseTrackedChanges: false };

/**
 * Errors after which a prepared change no longer fits the original, or is no longer held: it is dropped,
 * and must be prepared again.
 */
const STALE = new Set(["file_changed", "file_replaced", "file_missing", "unknown_file", "prepared_change_gone"]);

/**
 * Starts a preparation with what the user has answered so far. `job` names this run of it: a media
 * preparation passes it to Rust so that Stop cancels this run and no other.
 */
export type Preparer = (answers: Answers, job: string) => Promise<PreparedSave>;

export type SaveFlow =
  | { phase: "idle" }
  | { phase: "preparing"; cancellable: boolean; cancelling: boolean }
  /** The prepared change is shown for review. `error` is a commit that failed and can be tried again. */
  | { phase: "review"; prepared: PreparedSave; error: { code: string | null; message: string } | null }
  | { phase: "committing"; prepared: PreparedSave }
  | { phase: "saved"; result: SaveResult }
  /** A preparation, or a commit whose change could not be kept, failed. `context`: see prepare(). */
  | { phase: "failed"; code: string | null; message: string; context: string };

interface Last {
  preparer: Preparer;
  answers: Answers;
  context: string;
  cancellable: boolean;
}

/**
 * The two phases of every save (F3): prepare() writes and checks the change privately and opens it for
 * review; commit() saves exactly that file where the user chooses; discard() deletes it.
 *
 * A preparation is started with a `context`: a token for everything on screen it was started with.
 * Answering a refusal repeats that preparation as it was started, so a refusal can be answered only while
 * the caller's context is still the refused one (answer() checks it again).
 * onBusyChange hears when the flow starts and stops working on a change (preparing, reviewing or saving).
 */
export function useSaveFlow(onSaved: (result: SaveResult) => void, onBusyChange: (busy: boolean) => void) {
  const [flow, setFlow] = useState<SaveFlow>({ phase: "idle" });
  const last = useRef<Last | null>(null);
  // The prepared change Rust holds, so that it can be discarded when the panel goes away.
  const held = useRef<string | null>(null);
  // The preparation that is running, by the job name it was started with.
  const runningJob = useRef<string | null>(null);

  const busy = flow.phase === "preparing" || flow.phase === "review" || flow.phase === "committing";
  useEffect(() => onBusyChange(busy), [busy, onBusyChange]);
  const latestBusyChange = useRef(onBusyChange);
  useEffect(() => {
    latestBusyChange.current = onBusyChange;
  }, [onBusyChange]);

  // A panel that closes while a change is prepared deletes it, and no longer holds the file. A preparation
  // or a failed save that ends after the panel closed deletes what Rust then holds.
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (held.current !== null) void ipc.discardPrepared(held.current).catch(() => undefined);
      held.current = null;
      latestBusyChange.current(false);
    };
  }, []);

  const run = useCallback((next: Last) => {
    last.current = next;
    const job = newJobId();
    runningJob.current = job;
    setFlow({ phase: "preparing", cancellable: next.cancellable, cancelling: false });
    next
      .preparer(next.answers, job)
      .then((prepared) => {
        if (!mounted.current) {
          void ipc.discardPrepared(prepared.token).catch(() => undefined);
          return;
        }
        held.current = prepared.token;
        setFlow({ phase: "review", prepared, error: null });
      })
      .catch((cause: unknown) => setFlow({ phase: "failed", code: errorCode(cause), message: errorMessage(cause), context: next.context }))
      .finally(() => {
        if (runningJob.current === job) runningJob.current = null;
      });
  }, []);

  /** Prepares a change. `cancellable`: the engine can stop its work part-way (media). */
  const prepare = useCallback(
    (preparer: Preparer, context: string, cancellable: boolean) => run({ preparer, answers: NO_ANSWERS, context, cancellable }),
    [run],
  );

  /** Answers the refusal of the last preparation and prepares it again, if `context` is still its own. */
  const answer = useCallback(
    (key: keyof Answers, context: string) => {
      const previous = last.current;
      if (previous?.context === context) run({ ...previous, answers: { ...previous.answers, [key]: true } });
    },
    [run],
  );

  const cancelPreparing = useCallback(() => {
    const job = runningJob.current;
    if (job === null) return;
    setFlow((current) => (current.phase === "preparing" && current.cancellable ? { ...current, cancelling: true } : current));
    void ipc.cancelMediaSave(job).catch(() => undefined);
  }, []);

  const commit = useCallback(
    (choice: SaveChoice, keepOriginalDates: boolean) => {
      if (flow.phase !== "review") return;
      const { prepared } = flow;
      setFlow({ phase: "committing", prepared });
      ipc
        .commitPrepared(prepared.token, choice, keepOriginalDates)
        .then((result) => {
          // Save As was cancelled: the change stays prepared, while its panel is there to show it.
          if (result === null) {
            if (mounted.current) setFlow({ phase: "review", prepared, error: null });
            else void ipc.discardPrepared(prepared.token).catch(() => undefined);
            return;
          }
          held.current = null;
          setFlow({ phase: "saved", result });
          onSaved(result);
        })
        .catch((cause: unknown) => {
          const code = errorCode(cause);
          const message = errorMessage(cause);
          if (code !== null && STALE.has(code)) {
            // Rust has dropped the prepared change.
            held.current = null;
            setFlow({ phase: "failed", code, message, context: "" });
          } else if (mounted.current) {
            setFlow({ phase: "review", prepared, error: { code, message } });
          } else {
            // Rust put the change back for another try, but nothing shows it any more.
            void ipc.discardPrepared(prepared.token).catch(() => undefined);
          }
        });
    },
    [flow, onSaved],
  );

  const discard = useCallback(() => {
    if (flow.phase !== "review") return;
    const { token } = flow.prepared;
    held.current = null;
    setFlow({ phase: "idle" });
    void ipc.discardPrepared(token).catch(() => undefined);
  }, [flow]);

  /** Forgets a shown result or refusal. */
  const dismiss = useCallback(() => setFlow((current) => (current.phase === "saved" || current.phase === "failed" ? { phase: "idle" } : current)), []);

  return { flow, busy, prepare, answer, cancelPreparing, commit, discard, dismiss };
}
