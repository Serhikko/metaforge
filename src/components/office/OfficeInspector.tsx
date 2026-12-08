import { useCallback, useEffect, useState } from "react";
import { InspectionStatus } from "@/components/inspector/InspectionStatus";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import type { InspectorProps, Risk } from "@/components/inspector/types";
import { OfficeActions } from "@/components/office/OfficeActions";
import { withAnswer } from "@/components/office/answers";
import { CoverageButton } from "@/components/inspector/Inspector";
import { OFFICE_KIND_LABELS, OfficeOverview } from "@/components/office/OfficeOverview";
import { SaveArea, type PendingAction } from "@/components/save/SaveArea";
import { Tabs } from "@/components/ui/tabs";
import { useDatesApplied } from "@/hooks/useDatesApplied";
import { useInspection } from "@/hooks/useInspection";
import { ipc } from "@/lib/ipc";
import type { OfficeReport, OfficeSaveRequest } from "@/types/ipc";

type Tab = "overview" | "timestamps";

function riskOf(report: OfficeReport): Risk {
  if (report.findings.some((finding) => finding.severity === "high") || report.trackedChanges.revisionCount > 0) return "high";
  if (report.findings.some((finding) => finding.severity === "medium")) return "medium";
  return report.findings.length > 0 ? "low" : "none";
}

/** One Word, Excel or PowerPoint file: what it carries, its dates in three layers, presets and an edit. */
export function OfficeInspector({ file, onFileReplaced, onBusyChange, onRisk }: InspectorProps) {
  const { inspection, key, refresh, allowDownload, allowCloudRecall } = useInspection(file, ipc.inspectOffice);
  const dates = useDatesApplied(onFileReplaced, refresh);
  const [tab, setTab] = useState<Tab>("overview");
  const [pending, setPending] = useState<{ request: OfficeSaveRequest | null; title: string; problem: string | null }>({
    request: null,
    title: "",
    problem: null,
  });
  const [busy, setBusy] = useState(false);

  const report = inspection.state === "done" ? inspection.report : null;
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
  const onRequest = useCallback(
    (request: OfficeSaveRequest | null, title: string, problem: string | null) => setPending({ request, title, problem }),
    [],
  );

  const changeable = report?.support.mode === "supported";
  const [saveShown, setSaveShown] = useState(false);
  if (changeable && !saveShown) setSaveShown(true);

  let action: PendingAction | null = null;
  if (changeable && pending.request) {
    const request = pending.request;
    action = {
      title: pending.title,
      signature: JSON.stringify(request),
      prepare: (answers) => ipc.prepareOfficeSave(file.id, withAnswer(request, answers.anonymiseTrackedChanges), allowCloudRecall || answers.cloudRecall),
      cancellable: false,
    };
  }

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
        {inspection.state !== "done" ? (
          <InspectionStatus
            state={inspection.state}
            what="the Office file"
            code={inspection.state === "failed" ? inspection.code : null}
            message={inspection.state === "failed" ? inspection.message : undefined}
            onAllowDownload={allowDownload}
            onRetry={refresh}
          />
        ) : (
          // Both panels stay mounted, so a change set up on Overview is still there after a look at the dates.
          <>
            <div hidden={tab !== "overview"} className="space-y-6 p-4">
              <div className="flex justify-end">
                <CoverageButton
                  coverage={{
                    title: OFFICE_KIND_LABELS[inspection.report.coverage.format],
                    removed: inspection.report.coverage.removed,
                    detectedOnly: inspection.report.coverage.detectedOnly,
                    notExamined: inspection.report.coverage.notExamined,
                  }}
                />
              </div>
              <OfficeOverview report={inspection.report} />
              {changeable ? (
                <section className="space-y-3 border-t pt-4" aria-label="Change">
                  <h3 className="text-sm font-semibold">Change</h3>
                  <OfficeActions key={inspection.key} report={inspection.report} busy={busy} onRequest={onRequest} />
                </section>
              ) : null}
            </div>
            <div hidden={tab !== "timestamps"}>
              <TimestampsTab
                file={file}
                report={inspection.report.timestamps}
                insideChange={changeable ? "To change these, use Edit properties or Fresh Document on the Overview tab." : null}
                officeChangeable={changeable}
                busy={busy}
                dates={dates}
              />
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
          blocked={report && !changeable ? "MetaForge does not change this file (see above)." : report ? pending.problem : null}
          onFileReplaced={onFileReplaced}
          onReplacedOriginal={refresh}
          onBusyChange={busyChange}
        />
      ) : null}
    </div>
  );
}
