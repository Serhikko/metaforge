import { useCallback, useEffect, useState } from "react";
import { OsTimestamps } from "@/components/inspector/BasicInspector";
import { IMAGE_COVERAGE, INSPECT_ONLY_COVERAGE, VIDEO_COVERAGE } from "@/components/inspector/CoverageDrawer";
import { CoverageButton } from "@/components/inspector/Inspector";
import { InspectionStatus } from "@/components/inspector/InspectionStatus";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import type { InspectorProps, Risk } from "@/components/inspector/types";
import { MediaEditForm } from "@/components/media/MediaEditForm";
import { MediaOverview } from "@/components/media/MediaOverview";
import { MediaStripForm } from "@/components/media/MediaStripForm";
import { SaveArea, type PendingAction } from "@/components/save/SaveArea";
import { TagTable } from "@/components/TagTable";
import { Segmented, Tabs } from "@/components/ui/tabs";
import { useDatesApplied } from "@/hooks/useDatesApplied";
import { useInspection } from "@/hooks/useInspection";
import { ipc } from "@/lib/ipc";
import type { FindingKind, MediaEditRequest, MediaReport, MediaStripRequest } from "@/types/ipc";

type Tab = "overview" | "timestamps" | "tags";
type Mode = "strip" | "edit";

const MEDIUM_RISK: FindingKind[] = ["people", "device", "makerNotes", "previews"];

function riskOf(report: MediaReport): Risk {
  const kinds = new Set(report.findings.map((finding) => finding.kind));
  if (kinds.has("location")) return "high";
  if (MEDIUM_RISK.some((kind) => kinds.has(kind))) return "medium";
  return report.findings.length > 0 ? "low" : "none";
}

/** A picture, video or audio file, read by ExifTool: what it reveals, its dates, its tags, and Strip and Edit. */
export function MediaInspector({ file, onFileReplaced, onBusyChange, onRisk }: InspectorProps) {
  const { inspection, key, refresh, allowDownload, allowCloudRecall, readDeeply } = useInspection(file, ipc.inspectMedia);
  const dates = useDatesApplied(onFileReplaced, refresh);
  const [tab, setTab] = useState<Tab>("overview");
  const [mode, setMode] = useState<Mode>("strip");
  const [stripRequest, setStripRequest] = useState<MediaStripRequest | null>(null);
  const [editRequest, setEditRequest] = useState<MediaEditRequest | null>(null);
  const [busy, setBusy] = useState(false);

  const done = inspection.state === "done" ? inspection : null;
  const report = done?.report ?? null;
  useEffect(() => {
    if (report) onRisk(riskOf(report));
  }, [report, onRisk]);

  const busyChange = useCallback(
    (next: boolean) => {
      setBusy(next);
      onBusyChange(next);
    },
    [onBusyChange],
  );

  const canStrip = report?.capability.canStrip ?? false;
  const canEdit = report?.capability.canEdit ?? false;
  const shownMode: Mode = canEdit ? mode : "strip";
  const video = report?.capability.kind === "video";
  // Once the file could be changed, the save area stays, so a save's result stays shown while the file is
  // read again after it.
  const [saveShown, setSaveShown] = useState(false);
  if ((canStrip || canEdit) && !saveShown) setSaveShown(true);

  let action: PendingAction | null = null;
  if (report && shownMode === "strip" && canStrip && stripRequest) {
    const request = stripRequest;
    action = {
      title: video ? "Strip container tags" : "Strip metadata",
      signature: `strip:${JSON.stringify(request)}`,
      prepare: (answers, job) => ipc.prepareStripMedia(file.id, request, allowCloudRecall || answers.cloudRecall, job),
      cancellable: true,
    };
  } else if (report && shownMode === "edit" && canEdit && editRequest) {
    const request = editRequest;
    action = {
      title: "Edit fields",
      signature: `edit:${JSON.stringify(request)}`,
      prepare: (answers, job) => ipc.prepareEditMedia(file.id, request, allowCloudRecall || answers.cloudRecall, job),
      cancellable: true,
    };
  }

  const tabs = [
    { value: "overview" as const, label: "Overview & Privacy" },
    { value: "timestamps" as const, label: "Timestamps" },
    {
      value: "tags" as const,
      label: "All tags",
      hint: report ? <span className="text-xs text-muted-foreground tabular-nums">{report.tags.length}</span> : undefined,
    },
  ];

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <Tabs label="Inspector" items={tabs} value={tab} onChange={setTab}>
        {tab === "timestamps" && inspection.state === "failed" ? (
          // Without ExifTool's reading, the file system's dates can still be shown.
          <OsTimestamps file={file} busy={busy} onFileReplaced={onFileReplaced} />
        ) : inspection.state !== "done" ? (
          <InspectionStatus
            state={inspection.state}
            what="the file"
            code={inspection.state === "failed" ? inspection.code : null}
            message={inspection.state === "failed" ? inspection.message : undefined}
            onAllowDownload={allowDownload}
            onRetry={refresh}
          />
        ) : (
          // The panels stay mounted, so a change set up on Overview is still there after a look elsewhere.
          <>
            <div hidden={tab !== "overview"} className="space-y-6 p-4">
              <div className="flex justify-end">
                <CoverageButton
                  coverage={
                    inspection.report.capability.kind === "video" && canStrip
                      ? VIDEO_COVERAGE
                      : inspection.report.capability.kind === "image" && canStrip
                        ? IMAGE_COVERAGE
                        : INSPECT_ONLY_COVERAGE
                  }
                />
              </div>
              <MediaOverview report={inspection.report} onDeepScan={readDeeply} />
              {canStrip || canEdit ? (
                <section className="space-y-3 border-t pt-4" aria-label="Change">
                  <div className="flex flex-wrap items-center gap-3">
                    <h3 className="text-sm font-semibold">Change</h3>
                    {canEdit ? (
                      <Segmented
                        label="What to do"
                        items={[
                          { value: "strip", label: "Strip metadata" },
                          { value: "edit", label: "Edit fields" },
                        ]}
                        value={shownMode}
                        onChange={setMode}
                        disabled={busy}
                      />
                    ) : null}
                  </div>
                  {shownMode === "strip" ? (
                    <MediaStripForm key={inspection.key} report={inspection.report} busy={busy} onRequest={setStripRequest} />
                  ) : (
                    <MediaEditForm key={inspection.key} report={inspection.report} busy={busy} onRequest={setEditRequest} />
                  )}
                </section>
              ) : null}
            </div>
            <div hidden={tab !== "timestamps"}>
              <TimestampsTab
                file={file}
                report={inspection.report.timestamps}
                insideChange={
                  canEdit
                    ? "To change these, use Edit fields or Strip metadata on the Overview tab."
                    : canStrip
                      ? `To change these, strip the ${video ? "container tags" : "metadata"} on the Overview tab.`
                      : null
                }
                officeChangeable={false}
                busy={busy}
                dates={dates}
              />
            </div>
            <div hidden={tab !== "tags"} className="p-4">
              <TagTable rows={inspection.report.tags} truncated={inspection.report.tagsTruncated} />
            </div>
          </>
        )}
      </Tabs>
      {saveShown ? (
        <SaveArea
          key={file.id}
          file={file}
          readingKey={key}
          action={action}
          blocked={
            report && !canStrip && !canEdit
              ? "MetaForge does not change this file (see above)."
              : report && shownMode === "edit" && !editRequest
                ? "Change at least one field (with a value MetaForge can write) to review an edit."
                : null
          }
          onFileReplaced={onFileReplaced}
          onReplacedOriginal={refresh}
          onBusyChange={busyChange}
        />
      ) : null}
    </div>
  );
}
