import { Eye, Loader2, X } from "lucide-react";
import { Segmented } from "@/components/ui/tabs";
import { Button } from "@/components/ui/button";
import type { Destination } from "@/components/save/destination";

interface SaveBarProps {
  /** What the change is called ("Strip metadata"...), or null when nothing is set up to save. */
  action: string | null;
  /** Why the change cannot be reviewed yet, when it cannot. */
  blocked: string | null;
  destination: Destination;
  onDestination: (destination: Destination) => void;
  keepOriginalDates: boolean;
  onKeepOriginalDates: (keep: boolean) => void;
  preparing: boolean;
  /** The preparation can be stopped (media), and stopping was not asked for yet. */
  canCancel: boolean;
  busy: boolean;
  onReview: () => void;
  onCancel: () => void;
}

const DESTINATIONS: { value: Destination; label: string }[] = [
  { value: "copy", label: "Save a copy" },
  { value: "saveAs", label: "Save as…" },
  { value: "overwrite", label: "Replace the original" },
];

const HINTS: Record<Destination, string> = {
  copy: 'Beside the original, with "_clean" added to its name. The original is not changed.',
  saveAs: "You choose the name and folder in a Windows dialog after reviewing the changes.",
  overwrite: "The original is replaced for good. You confirm this after reviewing the changes.",
};

/** The bar under the inspector: where a change goes, and the button that prepares it for review. */
export function SaveBar({
  action,
  blocked,
  destination,
  onDestination,
  keepOriginalDates,
  onKeepOriginalDates,
  preparing,
  canCancel,
  busy,
  onReview,
  onCancel,
}: SaveBarProps) {
  return (
    <div className="shrink-0 space-y-2 border-t bg-card px-4 py-3">
      <div className="flex flex-wrap items-center gap-3">
        <Segmented label="Where to save" items={DESTINATIONS} value={destination} onChange={onDestination} disabled={busy} />
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={keepOriginalDates} disabled={busy} onChange={(event) => onKeepOriginalDates(event.target.checked)} />
          Keep the original&apos;s Created and Modified dates
        </label>
        <div className="ml-auto flex items-center gap-2">
          {preparing ? (
            <>
              <span className="flex items-center gap-2 text-sm text-muted-foreground" role="status">
                <Loader2 className="size-4 animate-spin" /> Preparing and checking the change…
              </span>
              {canCancel ? (
                <Button variant="outline" size="sm" onClick={onCancel}>
                  <X /> Stop
                </Button>
              ) : null}
            </>
          ) : (
            <Button onClick={onReview} disabled={busy || action === null || blocked !== null} title={blocked ?? undefined}>
              <Eye /> Review changes{action ? `: ${action}` : ""}
            </Button>
          )}
        </div>
      </div>
      <p className="text-xs text-muted-foreground">{blocked ?? HINTS[destination]}</p>
    </div>
  );
}
