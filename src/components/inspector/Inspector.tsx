import { useState } from "react";
import { Loader2, RefreshCw, ShieldCheck } from "lucide-react";
import { BasicInspector } from "@/components/inspector/BasicInspector";
import { CoverageDrawer, type Coverage } from "@/components/inspector/CoverageDrawer";
import type { InspectorProps } from "@/components/inspector/types";
import { MediaInspector } from "@/components/media/MediaInspector";
import { OfficeInspector } from "@/components/office/OfficeInspector";
import { PdfInspector } from "@/components/pdf/PdfInspector";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import type { RouteState } from "@/hooks/useRoutes";
import { formatTypedTime } from "@/lib/time";
import { cn, formatBytes } from "@/lib/utils";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";
import type { FileCheckStatus } from "@/types/ipc";

const CHECK_LABELS: Record<FileCheckStatus, { text: string; tone: "success" | "warning" | "danger" }> = {
  unchanged: { text: "Unchanged on disk", tone: "success" },
  changed: { text: "Changed since added", tone: "warning" },
  replaced: { text: "Replaced by another file", tone: "warning" },
  missing: { text: "Missing", tone: "danger" },
};

/** A button that opens the coverage list of one kind of file. */
export function CoverageButton({ coverage }: { coverage: Coverage }) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
        <ShieldCheck /> Coverage
      </Button>
      {open ? <CoverageDrawer coverage={coverage} onClose={() => setOpen(false)} /> : null}
    </>
  );
}

interface InspectorShellProps extends InspectorProps {
  route: RouteState;
  check: FileCheckStatus | undefined;
  onCheck: () => void;
  /** Identify the file again, allowing the download of an online-only file. */
  onIdentify: (allowCloudRecall: boolean) => void;
}

/** The selected file: its header, and the inspector of the engine that reads it. */
export function Inspector({ route, check, onCheck, onIdentify, ...props }: InspectorShellProps) {
  const { file } = props;
  return (
    <section className="flex min-h-0 min-w-0 flex-1 flex-col" aria-label="Inspector">
      <header className="flex shrink-0 items-start gap-3 border-b px-4 py-3">
        <div className="min-w-0 flex-1">
          <h1 className={cn("selectable truncate text-base font-semibold", hasHiddenCharacters(file.name) && "text-warning")} title={visibleText(file.name)}>
            {visibleText(file.name, 300)}
          </h1>
          <p className="selectable truncate text-xs text-muted-foreground" title={visibleText(file.location)}>
            {formatBytes(file.sizeBytes)} · modified {formatTypedTime({ kind: "instant", iso: file.modifiedUtc })} · {visibleText(file.location, 300)}
          </p>
        </div>
        {check ? <Badge tone={CHECK_LABELS[check].tone}>{CHECK_LABELS[check].text}</Badge> : null}
        <Button variant="ghost" size="sm" onClick={onCheck} title="Check the file's identity, size and modified time again">
          <RefreshCw /> Check
        </Button>
      </header>
      {route.state === "loading" ? (
        <p className="flex items-center gap-2 p-4 text-sm text-muted-foreground" role="status">
          <Loader2 className="size-4 animate-spin" /> Identifying the file…
        </p>
      ) : route.state === "failed" ? (
        <div className="m-4 space-y-2 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
          <p>{visibleText(route.message, 600)}</p>
          <Button size="sm" variant="outline" onClick={() => onIdentify(route.code === "cloud_placeholder")}>
            {route.code === "cloud_placeholder" ? "Download the file and read it" : "Try again"}
          </Button>
        </div>
      ) : route.route.engine === "pdf" ? (
        <PdfInspector key={file.id} {...props} />
      ) : route.route.engine === "ooxml" ? (
        <OfficeInspector key={file.id} {...props} />
      ) : route.route.engine === "unsupportedOle2" ? (
        <BasicInspector key={file.id} {...props} explanation={route.route.reason} />
      ) : (
        <MediaInspector key={file.id} {...props} />
      )}
    </section>
  );
}
