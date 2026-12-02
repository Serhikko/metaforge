import { FileText, RefreshCw, X } from "lucide-react";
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

interface FileQueueProps {
  files: FileSummary[];
  checks: Record<FileId, FileCheckStatus>;
  onCheck: (id: FileId) => void;
  onForget: (id: FileId) => void;
}

export function FileQueue({ files, checks, onCheck, onForget }: FileQueueProps) {
  return (
    <ul className="divide-y rounded-lg border bg-card">
      {files.map((file) => {
        const check = checks[file.id];
        return (
          <li key={file.id} className="flex items-center gap-3 px-4 py-3">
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
            <Button variant="ghost" size="sm" onClick={() => onCheck(file.id)} title="Re-check the file's identity, size and modified time">
              <RefreshCw /> Check
            </Button>
            <Button variant="ghost" size="icon" onClick={() => onForget(file.id)} aria-label="Remove from the list">
              <X />
            </Button>
          </li>
        );
      })}
    </ul>
  );
}
