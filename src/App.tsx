import { useState } from "react";
import { FilePlus2, UploadCloud } from "lucide-react";
import { FileQueue } from "@/components/FileQueue";
import { TopBar } from "@/components/layout/TopBar";
import { PdfPanel } from "@/components/pdf/PdfPanel";
import { Button } from "@/components/ui/button";
import { useExifToolStatus } from "@/hooks/useExifToolStatus";
import { useFiles } from "@/hooks/useFiles";
import { useTheme } from "@/hooks/useTheme";
import { cn } from "@/lib/utils";
import { visibleText } from "@/lib/visible-text";
import type { FileId } from "@/types/ipc";

export default function App() {
  const { theme, toggle } = useTheme();
  const exiftool = useExifToolStatus();
  const queue = useFiles();
  const [openId, setOpenId] = useState<FileId | null>(null);
  // The file a PDF save is running for: its panel stays open until the result is shown.
  const [savingId, setSavingId] = useState<FileId | null>(null);
  const hasFiles = queue.files.length > 0;
  // A file removed from the list closes its panel.
  const openFile = queue.files.find((file) => file.id === openId) ?? null;

  return (
    <div className="flex h-full flex-col">
      <TopBar theme={theme} onToggleTheme={toggle} exiftool={exiftool} />

      <main className="relative flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-6">
        {queue.dragActive ? (
          <div className="pointer-events-none absolute inset-3 z-10 grid place-items-center rounded-xl border-2 border-dashed border-ring bg-background/80">
            <p className="text-sm font-medium">Drop files to add them</p>
          </div>
        ) : null}

        {hasFiles ? (
          <>
            <div className="flex items-center justify-between">
              <h1 className="text-sm font-semibold">Files in this session</h1>
              <Button variant="outline" size="sm" onClick={queue.pickFiles} disabled={queue.busy}>
                <FilePlus2 /> Add files
              </Button>
            </div>
            <FileQueue
              files={queue.files}
              checks={queue.checks}
              openId={openFile?.id ?? null}
              savingId={savingId}
              onOpen={(id) => setOpenId((current) => (current === id ? null : id))}
              onCheck={queue.checkFile}
              onForget={queue.forgetFile}
            />
            {openFile ? (
              <PdfPanel
                key={openFile.id}
                file={openFile}
                onClose={() => setOpenId(null)}
                onFileReplaced={queue.replaceFile}
                onSavingChange={(saving) => setSavingId(saving ? openFile.id : null)}
              />
            ) : null}
          </>
        ) : (
          <section className={cn("grid flex-1 place-items-center rounded-xl border border-dashed", queue.dragActive && "border-ring")}>
            <div className="flex max-w-md flex-col items-center gap-4 text-center">
              <UploadCloud className="size-10 text-muted-foreground" />
              <div className="space-y-1">
                <h1 className="text-lg font-semibold tracking-tight">Drop files here to inspect them</h1>
                <p className="text-sm text-muted-foreground">
                  Office documents, PDFs, images, video and audio. In this preview, PDFs can be inspected, stripped and edited;
                  other files are only listed so far.
                </p>
              </div>
              <Button onClick={queue.pickFiles} disabled={queue.busy}>
                <FilePlus2 /> Open files
              </Button>
            </div>
          </section>
        )}

        {queue.rejected.length > 0 || queue.error ? (
          <div className="rounded-lg border border-warning/30 bg-warning/10 p-3 text-sm" role="status">
            {queue.error ? <p>{visibleText(queue.error, 500)}</p> : null}
            {queue.rejected.map((item, index) => (
              <p key={`${index}-${item.name}`}>
                <span className="font-medium">{visibleText(item.name, 200)}</span>: {visibleText(item.reason, 300)}
              </p>
            ))}
            <Button variant="ghost" size="sm" className="mt-2" onClick={queue.dismissNotices}>
              Dismiss
            </Button>
          </div>
        ) : null}
      </main>

      <footer className="shrink-0 border-t px-4 py-2 text-xs text-muted-foreground">
        Files are read and processed on this computer. MetaForge never uploads them. The Windows WebView2 component that
        draws this window sends Microsoft its own diagnostic data.
      </footer>
    </div>
  );
}
