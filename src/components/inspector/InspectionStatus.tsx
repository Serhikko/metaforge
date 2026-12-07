import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { visibleText } from "@/lib/visible-text";

interface InspectionStatusProps {
  state: "loading" | "failed";
  /** What is being read ("the PDF", "the picture"...). */
  what: string;
  code?: string | null;
  message?: string;
  onAllowDownload: () => void;
  onRetry: () => void;
}

/** A reading in progress, or why it failed, with the way forward. */
export function InspectionStatus({ state, what, code, message, onAllowDownload, onRetry }: InspectionStatusProps) {
  if (state === "loading") {
    return (
      <p className="flex items-center gap-2 p-4 text-sm text-muted-foreground" role="status">
        <Loader2 className="size-4 animate-spin" /> Reading {what}…
      </p>
    );
  }
  return (
    <div className="m-4 space-y-2 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
      <p>{visibleText(message ?? "", 600)}</p>
      {code === "cloud_placeholder" ? (
        <Button size="sm" variant="outline" onClick={onAllowDownload}>
          Download the file and read it
        </Button>
      ) : (
        <Button size="sm" variant="outline" onClick={onRetry}>
          Try again
        </Button>
      )}
    </div>
  );
}
