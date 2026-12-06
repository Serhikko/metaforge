import { useCallback, useRef, useState } from "react";
import { FileText, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EditForm, type EditChanges } from "@/components/pdf/EditForm";
import { PdfReportView } from "@/components/pdf/PdfReportView";
import { DestinationPicker, SaveStatusView, saveChoice, type Destination } from "@/components/pdf/SaveControls";
import { StripForm } from "@/components/pdf/StripForm";
import { usePdfInspection } from "@/hooks/usePdfInspection";
import { usePdfSave } from "@/hooks/usePdfSave";
import { ipc } from "@/lib/ipc";
import { cn } from "@/lib/utils";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";
import type { FileSummary, PdfReport, SaveChoice, SaveResult } from "@/types/ipc";

interface PdfPanelProps {
  file: FileSummary;
  onClose: () => void;
  /** The file's entry after a save replaced the original. */
  onFileReplaced: (file: FileSummary) => void;
  /** A save started (true) or finished (false). While one runs, the panel stays open so its result is seen. */
  onSavingChange: (saving: boolean) => void;
}

/** Why a file can be shown but not changed, or null when it can be changed. */
function unchangeable(report: PdfReport): string | null {
  if (report.encrypted) {
    return "This PDF is encrypted (it has a password or permission restrictions). MetaForge does not change encrypted PDFs; remove the protection in a PDF program first.";
  }
  if (report.needsRepair) {
    return "This PDF is damaged: it had to be repaired to be read. MetaForge shows what it could read, but does not save changes to it. Saving it again from a PDF program may fix this.";
  }
  return null;
}

/** Sends one save: Strip or Edit, with the signature permission, the destination and the download permission. */
type Send = (allowBreakingSignature: boolean, choice: SaveChoice, allowCloudRecall: boolean) => Promise<SaveResult | null>;

/**
 * One PDF: what it carries, and Strip and Edit with a choice of where to save. Mount it once per file (key
 * it by FileId), so nothing the user agreed to for one file carries over to another.
 */
export function PdfPanel({ file, onClose, onFileReplaced, onSavingChange }: PdfPanelProps) {
  const { inspection, refresh, allowDownload } = usePdfInspection(file.id);
  const [destination, setDestination] = useState<Destination>("copy");
  const [overwriteConfirmed, setOverwriteConfirmed] = useState(false);
  const [signatureAccepted, setSignatureAccepted] = useState(false);
  // Where the last save went: after a save in place, the report describes a file that is gone.
  const savingTo = useRef<Destination>("copy");

  const handleSaved = useCallback(
    (result: SaveResult) => {
      // Each confirmation covers one save.
      setOverwriteConfirmed(false);
      setSignatureAccepted(false);
      if (result.file) onFileReplaced(result.file);
      if (savingTo.current === "overwrite") refresh();
    },
    [onFileReplaced, refresh],
  );
  const { status, saving, save, confirm } = usePdfSave(handleSaved, onSavingChange);

  const chooseDestination = (next: Destination) => {
    setDestination(next);
    setOverwriteConfirmed(false);
  };

  // The save keeps the choices made when the button was pressed, so answering a refusal repeats that save.
  const startSave = (send: Send) => {
    const chosen = destination;
    const confirmed = overwriteConfirmed;
    const accepted = signatureAccepted;
    savingTo.current = chosen;
    save((confirmations) =>
      send(accepted || confirmations.breakSignature, saveChoice(chosen, confirmed, confirmations), confirmations.cloudRecall),
    );
  };

  const strip = (anonymiseCommentAuthors: boolean) =>
    startSave((allowBreakingSignature, choice, allowCloudRecall) =>
      ipc.stripPdf(file.id, { anonymiseCommentAuthors, allowBreakingSignature }, choice, allowCloudRecall),
    );

  const edit = (changes: EditChanges) =>
    startSave((allowBreakingSignature, choice, allowCloudRecall) =>
      ipc.editPdf(file.id, { ...changes, allowBreakingSignature }, choice, allowCloudRecall),
    );

  const done = inspection.state === "done" ? inspection : null;
  const blocked = done ? unchangeable(done.report) : null;
  const ready = (destination !== "overwrite" || overwriteConfirmed) && (!done?.report.isSigned || signatureAccepted);

  return (
    <section className="space-y-4 rounded-lg border bg-card p-4" aria-label="PDF">
      <header className="flex items-center gap-2">
        <FileText className="size-4 shrink-0 text-muted-foreground" />
        <h2
          className={cn("selectable min-w-0 flex-1 truncate text-sm font-semibold", hasHiddenCharacters(file.name) && "text-warning")}
          title={visibleText(file.name)}
        >
          {visibleText(file.name, 300)}
        </h2>
        <Button variant="ghost" size="icon" onClick={onClose} disabled={saving} aria-label="Close this PDF">
          <X />
        </Button>
      </header>

      <PdfReportView inspection={inspection} onAllowDownload={allowDownload} onRetry={refresh} />

      {done && blocked ? <p className="rounded-md border border-warning/30 bg-warning/10 p-3 text-sm">{blocked}</p> : null}

      {done && !blocked ? (
        <div className="space-y-4 border-t pt-4">
          <DestinationPicker
            destination={destination}
            onDestination={chooseDestination}
            overwriteConfirmed={overwriteConfirmed}
            onOverwriteConfirmed={setOverwriteConfirmed}
            disabled={saving}
          />
          {done.report.isSigned ? (
            <label className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
              <input
                type="checkbox"
                className="mt-1"
                checked={signatureAccepted}
                disabled={saving}
                onChange={(event) => setSignatureAccepted(event.target.checked)}
              />
              <span>This PDF is digitally signed. I understand that the saved file&apos;s signature will no longer be valid.</span>
            </label>
          ) : null}
          <div className="grid items-start gap-4 lg:grid-cols-2">
            <StripForm busy={saving} canSave={ready} onStrip={strip} />
            <EditForm key={done.revision} report={done.report} busy={saving} canSave={ready} onEdit={edit} />
          </div>
        </div>
      ) : null}

      {/* Outside the forms, so the result of a save in place stays shown while the file is read again. */}
      <SaveStatusView status={status} onConfirm={confirm} />
    </section>
  );
}
