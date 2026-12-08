import { useCallback, useEffect, useState } from "react";
import { PDF_COVERAGE } from "@/components/inspector/CoverageDrawer";
import { CoverageButton } from "@/components/inspector/Inspector";
import { InspectionStatus } from "@/components/inspector/InspectionStatus";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import type { InspectorProps, Risk } from "@/components/inspector/types";
import { EditForm, type EditChanges } from "@/components/pdf/EditForm";
import { PdfReportView } from "@/components/pdf/PdfReportView";
import { StripForm, type StripChoices } from "@/components/pdf/StripForm";
import { SaveArea, type PendingAction } from "@/components/save/SaveArea";
import { Segmented, Tabs } from "@/components/ui/tabs";
import { useDatesApplied } from "@/hooks/useDatesApplied";
import { useInspection } from "@/hooks/useInspection";
import { ipc } from "@/lib/ipc";
import type { PdfReport } from "@/types/ipc";

type Tab = "overview" | "timestamps";
type Mode = "strip" | "edit";

/** Why a file can be shown but not changed, or null when it can be changed. */
function unchangeable(report: PdfReport): string | null {
  if (report.encrypted) {
    return "This PDF is encrypted (it has a password or permission restrictions). MetaForge does not change encrypted PDFs; remove the protection in a PDF program first.";
  }
  if (report.needsRepair) {
    return "This PDF is damaged: it had to be repaired to be read. MetaForge shows what it could read, but does not save changes to it. Saving it again from a PDF program may fix this.";
  }
  return null;
}

function riskOf(report: PdfReport): Risk {
  const names = report.info.some((entry) => entry.key === "Author") || report.annotationAuthorCount > 0;
  if (names) return "high";
  if (report.hasXmp || report.pieceInfoCount > 0 || report.thumbnailCount > 0 || report.producerInfoCount > 0 || report.objectMetadataCount > 0) {
    return "medium";
  }
  return report.info.length + report.infoOmitted > 0 ? "low" : "none";
}

/** One PDF: what it carries, its dates, and Strip and Edit. */
export function PdfInspector({ file, onFileReplaced, onBusyChange, onRisk }: InspectorProps) {
  const { inspection, key, refresh, allowDownload, allowCloudRecall } = useInspection(file, ipc.inspectPdf);
  const dates = useDatesApplied(onFileReplaced, refresh);
  const [tab, setTab] = useState<Tab>("overview");
  const [mode, setMode] = useState<Mode>("strip");
  const [strip, setStrip] = useState<StripChoices | null>(null);
  const [edit, setEdit] = useState<EditChanges | null>(null);
  // The signature box holds for the file as it was read when it was ticked (the reading's key).
  const [signatureAcceptedFor, setSignatureAcceptedFor] = useState<string | null>(null);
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

  const blockedFile = report ? unchangeable(report) : null;
  const changeable = report !== null && blockedFile === null;
  const signatureAccepted = signatureAcceptedFor === key;
  // Once the file could be changed, the save area stays, so a save's result stays shown while the file is
  // read again after it.
  const [saveShown, setSaveShown] = useState(false);
  if (changeable && !saveShown) setSaveShown(true);

  let action: PendingAction | null = null;
  if (changeable && mode === "strip" && strip) {
    const choices = strip;
    const accepted = signatureAccepted;
    action = {
      title: "Strip metadata",
      signature: `strip:${JSON.stringify(choices)}:${accepted}`,
      prepare: (answers) =>
        ipc.prepareStripPdf(file.id, { ...choices, allowBreakingSignature: accepted || answers.breakSignature }, allowCloudRecall || answers.cloudRecall),
      cancellable: false,
    };
  } else if (changeable && mode === "edit" && edit) {
    const changes = edit;
    const accepted = signatureAccepted;
    action = {
      title: "Edit document information",
      signature: `edit:${JSON.stringify(changes)}:${accepted}`,
      prepare: (answers) =>
        ipc.prepareEditPdf(file.id, { ...changes, allowBreakingSignature: accepted || answers.breakSignature }, allowCloudRecall || answers.cloudRecall),
      cancellable: false,
    };
  }

  let blocked: string | null = null;
  if (blockedFile) blocked = "MetaForge does not change this PDF (see above).";
  else if (report?.isSigned && !signatureAccepted) blocked = "This PDF is digitally signed: tick the box about its signature first.";
  else if (report && mode === "edit" && !edit) blocked = "Change at least one field to review an edit.";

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
            what="the PDF"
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
                <CoverageButton coverage={PDF_COVERAGE} />
              </div>
              <PdfReportView report={inspection.report} />
              {blockedFile ? <p className="rounded-md border border-warning/30 bg-warning/10 p-3 text-sm">{blockedFile}</p> : null}
              {changeable ? (
                <section className="space-y-3 border-t pt-4" aria-label="Change">
                  <div className="flex flex-wrap items-center gap-3">
                    <h3 className="text-sm font-semibold">Change</h3>
                    <Segmented
                      label="What to do"
                      items={[
                        { value: "strip", label: "Strip metadata" },
                        { value: "edit", label: "Edit document information" },
                      ]}
                      value={mode}
                      onChange={setMode}
                      disabled={busy}
                    />
                  </div>
                  {inspection.report.isSigned ? (
                    <label className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
                      <input
                        type="checkbox"
                        className="mt-1"
                        checked={signatureAccepted}
                        disabled={busy}
                        onChange={(event) => setSignatureAcceptedFor(event.target.checked ? key : null)}
                      />
                      <span>This PDF is digitally signed. I understand that the saved file&apos;s signature will no longer be valid.</span>
                    </label>
                  ) : null}
                  {mode === "strip" ? (
                    <StripForm key={inspection.key} busy={busy} infoShared={inspection.report.infoShared} onRequest={setStrip} />
                  ) : (
                    <EditForm key={inspection.key} report={inspection.report} busy={busy} onRequest={setEdit} />
                  )}
                </section>
              ) : null}
            </div>
            <div hidden={tab !== "timestamps"}>
              <TimestampsTab
                file={file}
                report={inspection.report.timestamps}
                insideChange={changeable ? "To change these, use Edit on the Overview tab." : null}
                officeChangeable={false}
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
          blocked={blocked}
          onFileReplaced={onFileReplaced}
          onReplacedOriginal={refresh}
          onBusyChange={busyChange}
        />
      ) : null}
    </div>
  );
}
