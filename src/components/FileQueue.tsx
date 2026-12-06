import { FileSearch, FileText, RefreshCw, X } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { cn, formatBytes } from "@/lib/utils";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";
import type { FileCheckStatus, FileId, FileSummary } from "@/types/ipc";

const CHECK_LABELS: Record<FileCheckStatus, { text: string; tone: "success" | "warning" | "danger" }> = {
  unchanged: { text: "Unchanged on disk", tone: "success" },
  changed: { text: "Changed since added", tone: "warning" },
  replaced: { text: "Replaced by another file", tone: "warning" },
  missing: { text: "Missing", tone: "danger" },
};

/** Files the PDF engine can open. The engine reads the file itself and refuses one that is not a PDF. */
function isPdfName(name: string): boolean {
  return /\.pdf$/i.test(name);
}

interface FileQueueProps {
  files: FileSummary[];
  checks: Record<FileId, FileCheckStatus>;
  /** The file whose panel is open, if any. */
  openId: FileId | null;
  /** The file a save is running for, if any: no other panel opens and it cannot be removed meanwhile. */
  savingId: FileId | null;
  onOpen: (id: FileId) => void;
  onCheck: (id: FileId) => void;
  onForget: (id: FileId) => void;
}

export function FileQueue({ files, checks, openId, savingId, onOpen, onCheck, onForget }: FileQueueProps) {
  return (
    <ul className="divide-y rounded-lg border bg-card">
      {files.map((file) => {
        const check = checks[file.id];
        const open = openId === file.id;
        return (
          <li key={file.id} className={cn("flex items-center gap-3 px-4 py-3", open && "bg-accent/50")}>
            <FileText className="size-4 shrink-0 text-muted-foreground" />
            <div className="min-w-0 flex-1">
              <p className={cn("selectable truncate text-sm font-medium", hasHiddenCharacters(file.name) && "text-warning")} title={visibleText(file.name)}>
                {visibleText(file.name, 300)}
              </p>
              <p className="selectable truncate text-xs text-muted-foreground" title={visibleText(file.location)}>
                {formatBytes(file.sizeBytes)} · modified {file.modifiedUtc} UTC · {visibleText(file.location, 300)}
              </p>
            </div>
            {check ? <Badge tone={CHECK_LABELS[check].tone}>{CHECK_LABELS[check].text}</Badge> : null}
            {isPdfName(file.name) ? (
              <Button variant={open ? "secondary" : "ghost"} size="sm" onClick={() => onOpen(file.id)} disabled={savingId !== null} aria-pressed={open}>
                <FileSearch /> Inspect
              </Button>
            ) : null}
            <Button variant="ghost" size="sm" onClick={() => onCheck(file.id)} title="Re-check the file's identity, size and modified time">
              <RefreshCw /> Check
            </Button>
            <Button variant="ghost" size="icon" onClick={() => onForget(file.id)} disabled={savingId === file.id} aria-label="Remove from the list">
              <X />
            </Button>
          </li>
        );
      })}
    </ul>
  );
}
