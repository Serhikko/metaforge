import { Badge } from "@/components/ui/badge";
import { formatTypedTime } from "@/lib/time";
import { visibleText } from "@/lib/visible-text";
import type { OfficeDate, OfficeKind, OfficeReport, PrivacySeverity } from "@/types/ipc";

export const OFFICE_KIND_LABELS: Record<OfficeKind, string> = {
  docx: "Word document",
  xlsx: "Excel workbook",
  pptx: "PowerPoint presentation",
  macroEnabledDoc: "Word document with macros",
  macroEnabledSheet: "Excel workbook with macros",
  macroEnabledDeck: "PowerPoint presentation with macros",
  template: "Office template or slide show",
  binaryWorkbook: "Excel binary workbook",
  strictOoxml: "Office file in Strict Open XML",
  unknownOoxml: "Office file",
};

const SEVERITY: Record<PrivacySeverity, { label: string; tone: "danger" | "warning" | "neutral" }> = {
  high: { label: "High", tone: "danger" },
  medium: { label: "Medium", tone: "warning" },
  low: { label: "Low", tone: "neutral" },
};

function dateText(date: OfficeDate | null): string | null {
  return date ? formatTypedTime(date.typed) : null;
}

function PropertyList({ title, rows }: { title: string; rows: [string, string | number | null][] }) {
  const shown = rows.filter((row): row is [string, string | number] => row[1] !== null && row[1] !== "");
  return (
    <section className="space-y-1">
      <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h3>
      {shown.length === 0 ? (
        <p className="text-sm text-muted-foreground">None.</p>
      ) : (
        <dl className="grid grid-cols-[9rem_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
          {shown.map(([label, value]) => (
            <div key={label} className="contents">
              <dt className="text-muted-foreground">{label}</dt>
              <dd className="selectable break-words">{typeof value === "number" ? value : visibleText(value, 1000)}</dd>
            </div>
          ))}
        </dl>
      )}
    </section>
  );
}

/**
 * True for a workbook that keeps a change history from Excel's legacy Track Changes, which stops the presets and the
 * clean-ups other than removing unused files and storing archive dates as Office does (ADR-026).
 */
export function keepsChangeHistory(report: OfficeReport): boolean {
  return report.findings.some((finding) => finding.id === "ooxml_excel_change_history");
}

/** What an Office file carries. Every value from the file goes through visibleText(). */
export function OfficeOverview({ report }: { report: OfficeReport }) {
  const core = report.core;
  const app = report.app;
  const custom = report.custom?.properties ?? [];
  const findings = [...report.findings].sort((a, b) => ["high", "medium", "low"].indexOf(a.severity) - ["high", "medium", "low"].indexOf(b.severity));
  const supported = report.support.mode === "supported";
  const changeHistory = keepsChangeHistory(report);
  // A change history stops the clean-ups of the file's parts, so none of them is promised.
  const cleanable = supported && !changeHistory;
  return (
    <div className="space-y-5">
      <div className="space-y-1">
        <p className="text-sm font-medium">{OFFICE_KIND_LABELS[report.kind]}</p>
        {report.support.mode === "inspectOnly" ? (
          <p className="rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
            MetaForge shows what this file carries but does not change it: {visibleText(report.support.reason, 600)}
          </p>
        ) : changeHistory ? (
          <p className="text-sm text-muted-foreground">
            MetaForge can change its properties, but its change history (below) stops the presets and most clean-ups, so what
            only they remove is marked &quot;Reported only&quot; until change tracking is turned off in Excel.
          </p>
        ) : (
          <p className="text-sm text-muted-foreground">MetaForge can clean it with a preset or change its properties.</p>
        )}
      </div>

      {report.trackedChanges.revisionCount > 0 ? (
        <p className="rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
          This document has {report.trackedChanges.revisionCount} tracked {report.trackedChanges.revisionCount === 1 ? "change" : "changes"}
          {report.trackedChanges.deletedTextCount > 0 ? `, ${report.trackedChanges.deletedTextCount} with deleted text that is still in the file` : ""}.
          Each names its author and date. Accept or reject them in Word
          {report.support.mode === "supported" ? <>, or let a clean-up keep them with &quot;Author&quot; as their author</> : null}.
        </p>
      ) : null}

      {changeHistory ? (
        <p className="rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
          {"This workbook keeps a change history from Excel's legacy Track Changes: who changed each cell, when, and what it held before. Turning off change tracking in Excel deletes it"}
          {supported
            ? "; until then, Corporate Clean and Fresh Document stop, and so do the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does"
            : ""}
          .
        </p>
      ) : null}

      <section className="space-y-2" aria-label="What this file reveals">
        <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">What it reveals</h3>
        {findings.length === 0 ? (
          <p className="text-sm text-muted-foreground">Nothing of the kinds MetaForge looks for.</p>
        ) : (
          <ul className="space-y-2">
            {findings.map((finding, index) => (
              <li key={`${finding.id}-${index}`} className="space-y-1 rounded-md border p-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Badge tone={SEVERITY[finding.severity].tone}>{SEVERITY[finding.severity].label}</Badge>
                  <span className="text-sm font-medium">{visibleText(finding.title, 300)}</span>
                  <Badge tone="neutral">{finding.action === "removable" ? "MetaForge can remove it" : "Reported only"}</Badge>
                </div>
                <p className="text-sm text-muted-foreground">{visibleText(finding.explanation, 1200)}</p>
                {finding.location ? <p className="selectable text-xs break-all text-muted-foreground">{visibleText(finding.location, 300)}</p> : null}
              </li>
            ))}
          </ul>
        )}
      </section>

      <div className="grid gap-5 lg:grid-cols-2">
        <PropertyList
          title="Document properties"
          rows={[
            ["Title", core?.title ?? null],
            ["Subject", core?.subject ?? null],
            ["Author", core?.creator ?? null],
            ["Keywords", core?.keywords ?? null],
            ["Comments", core?.description ?? null],
            ["Last saved by", core?.lastModifiedBy ?? null],
            ["Revision", core?.revision ?? null],
            ["Created", dateText(core?.created ?? null)],
            ["Modified", dateText(core?.modified ?? null)],
            ["Last printed", dateText(core?.lastPrinted ?? null)],
            ["Category", core?.category ?? null],
            ["Status", core?.contentStatus ?? null],
            ["Identifier", core?.identifier ?? null],
            ["Language", core?.language ?? null],
            ["Version", core?.version ?? null],
          ]}
        />
        <PropertyList
          title="Application properties"
          rows={[
            ["Company", app?.company ?? null],
            ["Manager", app?.manager ?? null],
            ["Template", app?.template ?? null],
            ["Editing time (minutes)", app?.totalTime ?? null],
            ["Application", app?.application ?? null],
            ["Application version", app?.appVersion ?? null],
            ["Hyperlink base", app?.hyperlinkBase ?? null],
          ]}
        />
      </div>

      {custom.length > 0 ? (
        <section className="space-y-1">
          <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">Custom properties</h3>
          <table className="w-full table-fixed text-sm">
            <tbody className="divide-y">
              {custom.map((property, index) => (
                <tr key={`${index}-${property.name}`}>
                  <th scope="row" className="w-1/3 py-1 pr-3 text-left align-top font-medium break-words">
                    {visibleText(property.name, 200)}
                    {property.isSensitivityLabel ? <span className="block text-xs font-normal text-muted-foreground">Sensitivity label: kept</span> : null}
                  </th>
                  <td className="selectable py-1 align-top break-words">{visibleText(property.value, 1000)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      ) : null}

      {report.unknownRelationshipTypes.length > 0 ? (
        <section className="space-y-1">
          <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">Parts MetaForge does not know</h3>
          <p className="text-sm text-muted-foreground">
            The file links parts of kinds MetaForge does not recognise. It keeps them: one that holds Word or Excel content is{" "}
            {cleanable ? "examined and cleaned" : "examined"} like the file&apos;s other parts of that kind, and any other is not
            examined{supported ? " and stays unchanged" : ""}.
          </p>
          <ul className="selectable list-disc pl-5 text-xs break-all text-muted-foreground">
            {report.unknownRelationshipTypes.map((type) => (
              <li key={type}>{visibleText(type, 300)}</li>
            ))}
          </ul>
        </section>
      ) : null}
    </div>
  );
}
