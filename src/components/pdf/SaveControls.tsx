import { useId } from "react";
import { CheckCircle2, Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { visibleText } from "@/lib/visible-text";
import { CONFIRMABLE, type Confirmations, type SaveStatus } from "@/hooks/usePdfSave";
import type { SaveChoice } from "@/types/ipc";

export type Destination = "copy" | "saveAs" | "overwrite";

/** The choice sent to Rust. Overwrite carries the user's confirmation; the path of Save As never leaves Rust. */
export function saveChoice(destination: Destination, overwriteConfirmed: boolean, confirmations: Confirmations): SaveChoice {
  if (destination === "overwrite") {
    return { mode: "overwrite", confirmedIrreversible: overwriteConfirmed, allowReadonly: confirmations.readonly };
  }
  return { mode: destination };
}

const DESTINATIONS: { value: Destination; label: string; hint: string }[] = [
  { value: "copy", label: "Save a copy beside the original", hint: 'In the same folder, with "_clean" added to the name; the original is not changed.' },
  { value: "saveAs", label: "Save as…", hint: "Choose the name and folder in a Windows dialog." },
  { value: "overwrite", label: "Replace the original", hint: "The original is gone for good: this cannot be undone." },
];

interface DestinationPickerProps {
  destination: Destination;
  onDestination: (destination: Destination) => void;
  overwriteConfirmed: boolean;
  onOverwriteConfirmed: (confirmed: boolean) => void;
  disabled: boolean;
}

export function DestinationPicker({ destination, onDestination, overwriteConfirmed, onOverwriteConfirmed, disabled }: DestinationPickerProps) {
  const name = useId();
  return (
    <fieldset className="space-y-1.5" disabled={disabled}>
      <legend className="mb-1 text-xs font-medium text-muted-foreground">Where to save</legend>
      {DESTINATIONS.map((option) => (
        <label key={option.value} className="flex items-start gap-2 text-sm">
          <input
            type="radio"
            name={name}
            className="mt-1"
            checked={destination === option.value}
            onChange={() => onDestination(option.value)}
          />
          <span>
            {option.label} <span className="text-xs text-muted-foreground">{option.hint}</span>
          </span>
        </label>
      ))}
      {destination === "overwrite" ? (
        <label className="ml-6 flex items-start gap-2 rounded-md border border-danger/30 bg-danger/10 p-2 text-sm">
          <input type="checkbox" className="mt-1" checked={overwriteConfirmed} onChange={(event) => onOverwriteConfirmed(event.target.checked)} />
          <span>I understand that the original file will be replaced and that this cannot be undone.</span>
        </label>
      ) : null}
    </fieldset>
  );
}

const CONFIRM_LABELS: Record<keyof Confirmations, string> = {
  breakSignature: "Save anyway; the saved file's signature will no longer be valid",
  cloudRecall: "Download the file and continue",
  readonly: "Replace the read-only original anyway",
};

/** The last save's progress or result. Paths and warnings come from Rust and go through visibleText(). */
export function SaveStatusView({ status, onConfirm }: { status: SaveStatus; onConfirm: (answer: keyof Confirmations) => void }) {
  switch (status.state) {
    case "idle":
      return null;
    case "saving":
      return (
        <p className="flex items-center gap-2 text-sm text-muted-foreground" role="status">
          <Loader2 className="size-4 animate-spin" /> Saving. MetaForge checks the copy in several ways before it saves it, which can
          take several minutes for a large file.
        </p>
      );
    case "cancelled":
      return (
        <p className="text-sm text-muted-foreground" role="status">
          Save As was cancelled. Nothing was saved.
        </p>
      );
    case "failed": {
      const answer = status.code === null ? undefined : CONFIRMABLE[status.code];
      return (
        <div className="space-y-2 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
          <p>{visibleText(status.message, 600)}</p>
          {answer ? (
            <Button size="sm" variant="outline" onClick={() => onConfirm(answer)}>
              {CONFIRM_LABELS[answer]}
            </Button>
          ) : null}
        </div>
      );
    }
    case "saved": {
      // Rust's warnings already name any other data streams the saved file carries.
      const { outcome } = status.result;
      return (
        <div className="space-y-2 rounded-md border border-success/30 bg-success/10 p-3 text-sm" role="status">
          <p className="flex items-center gap-2 font-medium">
            <CheckCircle2 className="size-4 shrink-0 text-success" /> Saved
          </p>
          <p className="selectable break-all">{visibleText(outcome.outputPath, 1000)}</p>
          {outcome.carriedMarkOfTheWeb ? (
            <p>Like the original, the saved file carries Windows' mark that it came from the internet.</p>
          ) : null}
          {outcome.warnings.length > 0 ? (
            <ul className="list-disc space-y-1 pl-5">
              {outcome.warnings.map((warning, index) => (
                <li key={index}>{visibleText(warning, 1000)}</li>
              ))}
            </ul>
          ) : null}
        </div>
      );
    }
  }
}
