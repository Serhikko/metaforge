import { File, FileImage, FilePlus2, FileSpreadsheet, FileText, FileVideo, FileAudio, Loader2, Presentation, X } from "lucide-react";
import type { LucideIcon } from "lucide-react";
import type { Risk } from "@/components/inspector/types";
import { Button } from "@/components/ui/button";
import type { RouteState } from "@/hooks/useRoutes";
import { cn, formatBytes } from "@/lib/utils";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";
import type { FileId, FileSummary } from "@/types/ipc";

/** The extension is only a hint for the icon; what a file is comes from its content (identify_file). */
function iconFor(name: string, route: RouteState): LucideIcon {
  if (route.state === "done") {
    if (route.route.engine === "pdf") return FileText;
    if (route.route.engine === "ooxml") {
      if (route.route.kind === "xlsx" || route.route.kind === "macroEnabledSheet" || route.route.kind === "binaryWorkbook") return FileSpreadsheet;
      if (route.route.kind === "pptx" || route.route.kind === "macroEnabledDeck") return Presentation;
      return FileText;
    }
  }
  const extension = /\.([a-z0-9]{1,5})$/i.exec(name)?.[1]?.toLowerCase() ?? "";
  if (["jpg", "jpeg", "png", "webp", "heic", "heif", "avif", "tif", "tiff", "gif", "jxl", "psd", "dng", "cr2", "nef", "arw"].includes(extension)) return FileImage;
  if (["mp4", "mov", "m4v", "mkv", "webm"].includes(extension)) return FileVideo;
  if (["mp3", "flac", "wav", "ogg", "aac", "m4a", "aiff", "aif"].includes(extension)) return FileAudio;
  return File;
}

function routeLabel(route: RouteState): string {
  switch (route.state) {
    case "loading":
      return "Identifying…";
    case "failed":
      return route.code === "cloud_placeholder" ? "Online only" : "Not readable";
    case "done":
      switch (route.route.engine) {
        case "pdf":
          return "PDF";
        case "ooxml":
          return route.route.support.mode === "supported" ? "Office" : "Office (inspect only)";
        case "unsupportedOle2":
          return "Not supported";
        case "mediaOrOther":
          return "Media or other";
      }
  }
}

const RISK_DOT: Record<Risk, { className: string; label: string }> = {
  high: { className: "bg-danger", label: "Reveals a lot" },
  medium: { className: "bg-warning", label: "Reveals some details" },
  low: { className: "bg-muted-foreground", label: "Reveals little" },
  none: { className: "bg-success", label: "No metadata found" },
};

interface SidebarProps {
  files: FileSummary[];
  routeOf: (file: FileSummary) => RouteState;
  risks: Record<FileId, Risk>;
  selectedId: FileId | null;
  /** The file a change is being prepared or saved for: no other can be selected meanwhile. */
  lockedId: FileId | null;
  busy: boolean;
  onSelect: (id: FileId) => void;
  onForget: (id: FileId) => void;
  onAdd: () => void;
}

/** The files of this session. Paths never leave Rust; each file is its opaque id. */
export function Sidebar({ files, routeOf, risks, selectedId, lockedId, busy, onSelect, onForget, onAdd }: SidebarProps) {
  return (
    <aside className="flex w-72 shrink-0 flex-col border-r bg-card/40" aria-label="Files">
      <div className="flex items-center justify-between gap-2 px-3 py-2">
        <h2 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">
          Files <span className="tabular-nums">({files.length})</span>
        </h2>
        <Button variant="ghost" size="sm" onClick={onAdd} disabled={busy}>
          <FilePlus2 /> Add
        </Button>
      </div>
      <ul className="relative min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-2">
        {files.map((file) => {
          const route = routeOf(file);
          const Icon = iconFor(file.name, route);
          const selected = file.id === selectedId;
          const risk = risks[file.id];
          const locked = lockedId !== null && lockedId !== file.id;
          return (
            <li key={file.id} className="group relative">
              <button
                type="button"
                onClick={() => onSelect(file.id)}
                disabled={locked}
                aria-current={selected ? "true" : undefined}
                className={cn(
                  "flex w-full items-start gap-2 rounded-md px-2 py-2 pr-8 text-left outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/50 disabled:opacity-50",
                  selected ? "bg-accent text-accent-foreground" : "hover:bg-accent/60",
                )}
              >
                <Icon className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
                <span className="min-w-0 flex-1">
                  <span className={cn("block truncate text-sm", hasHiddenCharacters(file.name) && "text-warning")} title={visibleText(file.name)}>
                    {visibleText(file.name, 200)}
                  </span>
                  <span className="flex items-center gap-1.5 text-xs text-muted-foreground">
                    {route.state === "loading" ? <Loader2 className="size-3 animate-spin" /> : null}
                    {routeLabel(route)} · {formatBytes(file.sizeBytes)}
                  </span>
                </span>
                {risk ? <span className={cn("mt-1.5 size-2 shrink-0 rounded-full", RISK_DOT[risk].className)} title={RISK_DOT[risk].label} aria-label={RISK_DOT[risk].label} /> : null}
              </button>
              <Button
                variant="ghost"
                size="icon"
                className="absolute top-1.5 right-1 size-7 opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
                onClick={() => onForget(file.id)}
                disabled={lockedId === file.id}
                aria-label={`Remove ${visibleText(file.name, 80)} from the list`}
              >
                <X />
              </Button>
            </li>
          );
        })}
      </ul>
    </aside>
  );
}
