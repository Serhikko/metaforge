import { useCallback, useState } from "react";
import { FilePlus2, UploadCloud } from "lucide-react";
import { Inspector } from "@/components/inspector/Inspector";
import type { Risk } from "@/components/inspector/types";
import { Sidebar } from "@/components/layout/Sidebar";
import { TopBar } from "@/components/layout/TopBar";
import { Button } from "@/components/ui/button";
import { useExifToolStatus } from "@/hooks/useExifToolStatus";
import { useFiles } from "@/hooks/useFiles";
import { useRoutes } from "@/hooks/useRoutes";
import { useTheme } from "@/hooks/useTheme";
import { cn } from "@/lib/utils";
import { visibleText } from "@/lib/visible-text";
import type { FileId } from "@/types/ipc";

/** What MetaForge does with each kind of file (the capability summary of the empty state). */
const CAPABILITIES = [
  { kind: "Word, Excel and PowerPoint", what: "inspect; clean with a preset or edit the document's properties" },
  { kind: "PDF", what: "inspect; strip, or edit the document information" },
  { kind: "Images", what: "inspect; strip, or edit the common fields" },
  { kind: "Video", what: "inspect; strip the container's tags" },
  { kind: "Audio and other files", what: "inspect" },
];

function EmptyState({ dragActive, busy, onOpen }: { dragActive: boolean; busy: boolean; onOpen: () => void }) {
  return (
    <section
      className={cn("relative m-6 grid flex-1 place-items-center overflow-y-auto rounded-xl border border-dashed p-6", dragActive && "border-ring")}
      aria-label="Add files"
    >
      <div className="flex max-w-lg flex-col items-center gap-5 text-center">
        <UploadCloud className="size-10 text-muted-foreground" />
        <div className="space-y-1">
          <h1 className="text-lg font-semibold tracking-tight">Drop files here to see what they reveal</h1>
          <p className="text-sm text-muted-foreground">
            Every change is prepared privately and shown to you before it is saved, as a copy unless you choose otherwise.
          </p>
        </div>
        <Button onClick={onOpen} disabled={busy}>
          <FilePlus2 /> Open files
        </Button>
        <dl className="grid w-full grid-cols-[auto_1fr] gap-x-4 gap-y-1 rounded-lg border p-3 text-left text-sm">
          {CAPABILITIES.map((item) => (
            <div key={item.kind} className="contents">
              <dt className="font-medium">{item.kind}</dt>
              <dd className="text-muted-foreground">{item.what}</dd>
            </div>
          ))}
        </dl>
        <p className="text-xs text-muted-foreground">
          Files are read and changed on this computer only. A cleaned file does not reach copies made before: earlier versions
          kept by a cloud service, File History or shadow copies, or deleted data still on the disk.
        </p>
      </div>
    </section>
  );
}

export default function App() {
  const { theme, toggle } = useTheme();
  const exiftool = useExifToolStatus();
  const queue = useFiles();
  const { routeOf, retry } = useRoutes(queue.files);
  const [selectedId, setSelectedId] = useState<FileId | null>(null);
  // The file a change is being prepared, reviewed or saved for: no other file can be opened meanwhile.
  const [busyId, setBusyId] = useState<FileId | null>(null);
  const [risks, setRisks] = useState<Record<FileId, Risk>>({});

  // The chosen file while it is listed, or else the first one.
  const selected = queue.files.find((file) => file.id === selectedId) ?? queue.files[0] ?? null;
  const selectedFileId = selected?.id ?? null;
  const lockedId = busyId !== null && busyId === selectedFileId ? busyId : null;

  const onBusyChange = useCallback((busy: boolean) => setBusyId(busy ? selectedFileId : null), [selectedFileId]);
  const onRisk = useCallback(
    (risk: Risk) => {
      if (selectedFileId === null) return;
      setRisks((current) => (current[selectedFileId] === risk ? current : { ...current, [selectedFileId]: risk }));
    },
    [selectedFileId],
  );

  return (
    <div className="flex h-full flex-col">
      <TopBar theme={theme} onToggleTheme={toggle} exiftool={exiftool} />

      <div className="relative flex min-h-0 flex-1">
        {queue.dragActive ? (
          <div className="pointer-events-none absolute inset-3 z-20 grid place-items-center rounded-xl border-2 border-dashed border-ring bg-background/80">
            <p className="text-sm font-medium">Drop files to add them</p>
          </div>
        ) : null}

        {selected ? (
          <>
            <Sidebar
              files={queue.files}
              routeOf={routeOf}
              risks={risks}
              selectedId={selected.id}
              lockedId={lockedId}
              busy={queue.busy}
              onSelect={setSelectedId}
              onForget={queue.forgetFile}
              onAdd={queue.pickFiles}
            />
            <Inspector
              key={selected.id}
              file={selected}
              route={routeOf(selected)}
              check={queue.checks[selected.id]}
              onCheck={() => queue.checkFile(selected.id)}
              onIdentify={(allowCloudRecall) => retry(selected.id, allowCloudRecall)}
              onFileReplaced={queue.replaceFile}
              onBusyChange={onBusyChange}
              onRisk={onRisk}
            />
          </>
        ) : (
          <EmptyState dragActive={queue.dragActive} busy={queue.busy} onOpen={queue.pickFiles} />
        )}
      </div>

      {queue.rejected.length > 0 || queue.error ? (
        <div className="shrink-0 space-y-1 border-t border-warning/30 bg-warning/10 px-4 py-2 text-sm" role="status">
          {queue.error ? <p>{visibleText(queue.error, 500)}</p> : null}
          {queue.rejected.map((item, index) => (
            <p key={`${index}-${item.name}`}>
              <span className="font-medium">{visibleText(item.name, 200)}</span>: {visibleText(item.reason, 300)}
            </p>
          ))}
          <Button variant="ghost" size="sm" onClick={queue.dismissNotices}>
            Dismiss
          </Button>
        </div>
      ) : null}

      <footer className="shrink-0 border-t px-4 py-1.5 text-xs text-muted-foreground">
        MetaForge never uploads your files. The Windows WebView2 component that draws this window sends Microsoft its own
        diagnostic data.
      </footer>
    </div>
  );
}
