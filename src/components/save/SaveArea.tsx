import { useCallback, useRef, useState } from "react";
import { FlowStatus } from "@/components/save/FlowStatus";
import { ReviewDialog } from "@/components/save/ReviewDialog";
import { SaveBar } from "@/components/save/SaveBar";
import { saveChoice, type Destination } from "@/components/save/destination";
import { useOtherStreams } from "@/hooks/useOtherStreams";
import { useSaveFlow, type Preparer } from "@/hooks/useSaveFlow";
import type { FileSummary, SaveResult } from "@/types/ipc";

/** A change the user has set up: what it is called and how to prepare it. */
export interface PendingAction {
  title: string;
  /** Identifies the request: a refusal can be answered only while the request is unchanged. */
  signature: string;
  prepare: Preparer;
  /** The engine can stop the preparation part-way (media). */
  cancellable: boolean;
}

interface SaveAreaProps {
  file: FileSummary;
  /** Names the reading of the file the change was set up on (useInspection's key). */
  readingKey: string;
  action: PendingAction | null;
  /** Why the change cannot be reviewed yet (a confirmation missing...), when it cannot. */
  blocked: string | null;
  onFileReplaced: (file: FileSummary) => void;
  /** Read the file again: after a save replaced it, the report describes a file that is gone. */
  onReplacedOriginal: () => void;
  onBusyChange: (busy: boolean) => void;
}

/**
 * The bottom of an inspector: where the change goes, its preparation, the review dialog and the result.
 * Mount it once per file (key it by FileId), so no choice or answer carries over to another file.
 */
export function SaveArea({ file, readingKey, action, blocked, onFileReplaced, onReplacedOriginal, onBusyChange }: SaveAreaProps) {
  const [destination, setDestination] = useState<Destination>("copy");
  const [keepOriginalDates, setKeepOriginalDates] = useState(false);
  // Where the last commit went: after a replacement, the file is read again.
  const committedTo = useRef<Destination>("copy");

  const handleSaved = useCallback(
    (result: SaveResult) => {
      if (result.file) onFileReplaced(result.file);
      if (committedTo.current === "overwrite") onReplacedOriginal();
    },
    [onFileReplaced, onReplacedOriginal],
  );
  const { flow, busy, prepare, answer, cancelPreparing, commit, discard, dismiss } = useSaveFlow(handleSaved, onBusyChange);
  const reviewing = flow.phase === "review" || flow.phase === "committing";
  const otherStreams = useOtherStreams(file.id, readingKey, reviewing && destination === "overwrite");

  const context = action ? `${readingKey}|${action.signature}` : readingKey;
  const answerable = flow.phase === "failed" && flow.context === context;

  return (
    <>
      <div className="shrink-0 space-y-2 px-4 empty:hidden">
        <FlowStatus flow={flow} answerable={answerable} onAnswer={(key) => answer(key, context)} onDismiss={dismiss} />
      </div>
      <SaveBar
        action={action?.title ?? null}
        blocked={blocked}
        destination={destination}
        onDestination={setDestination}
        keepOriginalDates={keepOriginalDates}
        onKeepOriginalDates={setKeepOriginalDates}
        preparing={flow.phase === "preparing"}
        canCancel={flow.phase === "preparing" && flow.cancellable && !flow.cancelling}
        busy={busy}
        onReview={() => {
          if (action) prepare(action.prepare, context, action.cancellable);
        }}
        onCancel={cancelPreparing}
      />
      {flow.phase === "review" || flow.phase === "committing" ? (
        <ReviewDialog
          action={action?.title ?? "Change"}
          fileName={file.name}
          prepared={flow.prepared}
          destination={destination}
          otherStreams={otherStreams}
          committing={flow.phase === "committing"}
          error={flow.phase === "review" ? flow.error : null}
          onSave={(answers) => {
            committedTo.current = destination;
            commit(saveChoice(destination, answers), keepOriginalDates);
          }}
          onCancel={discard}
        />
      ) : null}
    </>
  );
}
