import { useCallback, useState } from "react";
import { InspectionStatus } from "@/components/inspector/InspectionStatus";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import type { InspectorProps } from "@/components/inspector/types";
import { Tabs } from "@/components/ui/tabs";
import { useDatesApplied } from "@/hooks/useDatesApplied";
import { useInspection } from "@/hooks/useInspection";
import { ipc } from "@/lib/ipc";
import { visibleText } from "@/lib/visible-text";
import type { FileId, FileSummary } from "@/types/ipc";

/** inspect_timestamps as a Reader: the file system's dates need no download of an online-only file. */
const readTimestamps = (id: FileId) => ipc.inspectTimestamps(id);

/** The file system's dates of a file no engine reads, with the date actions. */
export function OsTimestamps({ file, busy, onFileReplaced }: { file: FileSummary; busy: boolean; onFileReplaced: (file: FileSummary) => void }) {
  const { inspection, refresh, allowDownload } = useInspection(file, readTimestamps);
  const dates = useDatesApplied(onFileReplaced, refresh);
  if (inspection.state !== "done") {
    return (
      <InspectionStatus
        state={inspection.state}
        what="the file's dates"
        code={inspection.state === "failed" ? inspection.code : null}
        message={inspection.state === "failed" ? inspection.message : undefined}
        onAllowDownload={allowDownload}
        onRetry={refresh}
      />
    );
  }
  return <TimestampsTab file={file} report={inspection.report} insideChange={null} officeChangeable={false} busy={busy} dates={dates} />;
}

interface BasicInspectorProps extends InspectorProps {
  /** What MetaForge knows about the file and why it does not read it further: a sentence from Rust or the app. */
  explanation: string;
}

/** A file no engine reads (legacy Office, encrypted or rights-managed files): why, and its file system dates. */
export function BasicInspector({ file, explanation, onFileReplaced }: BasicInspectorProps) {
  const [tab, setTab] = useState<"overview" | "timestamps">("overview");
  const replaced = useCallback((next: FileSummary) => onFileReplaced(next), [onFileReplaced]);
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <Tabs
        label="Inspector"
        items={[
          { value: "overview", label: "Overview & Privacy" },
          { value: "timestamps", label: "Timestamps" },
        ]}
        value={tab}
        onChange={setTab}
      >
        <p hidden={tab !== "overview"} className="m-4 rounded-md border p-3 text-sm">
          {visibleText(explanation, 800)}
        </p>
        {/* Kept mounted on the other tab, so what the last change of dates said is still there. */}
        <div hidden={tab !== "timestamps"}>
          <OsTimestamps file={file} busy={false} onFileReplaced={replaced} />
        </div>
      </Tabs>
    </div>
  );
}
