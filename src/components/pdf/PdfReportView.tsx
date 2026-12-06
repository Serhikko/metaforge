import { Loader2 } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { visibleText } from "@/lib/visible-text";
import type { Inspection } from "@/hooks/usePdfInspection";
import type { InfoValue, PdfReport } from "@/types/ipc";

function infoValueText(value: InfoValue): string {
  switch (value.kind) {
    case "text":
      return value.truncated ? `${visibleText(value.text)} (cut off)` : visibleText(value.text);
    case "binary":
      return `${value.bytes} bytes that are not text`;
    case "other":
      return visibleText(value.raw, 1000);
  }
}

function Flags({ report }: { report: PdfReport }) {
  const flags: { show: boolean; text: string; tone: "neutral" | "warning" | "danger" }[] = [
    { show: report.encrypted, text: "Encrypted", tone: "danger" },
    { show: report.needsRepair, text: "Damaged", tone: "danger" },
    { show: report.isSigned, text: "Digitally signed", tone: "warning" },
    { show: report.hasEmbeddedFiles, text: "Attached files", tone: "warning" },
    { show: report.hasJavascript, text: "Scripts", tone: "warning" },
    { show: report.hasHiddenLayers, text: "Hidden layers", tone: "warning" },
    { show: report.hasPdfaOutputIntent, text: "PDF/A (archival)", tone: "neutral" },
  ];
  const shown = flags.filter((flag) => flag.show);
  if (shown.length === 0) return null;
  return (
    <div className="flex flex-wrap gap-1.5">
      {shown.map((flag) => (
        <Badge key={flag.text} tone={flag.tone}>
          {flag.text}
        </Badge>
      ))}
    </div>
  );
}

function Findings({ report }: { report: PdfReport }) {
  const rows: [string, string][] = [
    ["Document information entries", `${report.info.length + report.infoOmitted}`],
    ["XMP metadata for the document", report.hasXmp ? "Yes" : "No"],
    ["XMP metadata on pages, pictures or fonts", `${report.objectMetadataCount}`],
    ["Private data of the programs that edited it", `${report.pieceInfoCount}`],
    ["Page thumbnails", `${report.thumbnailCount}`],
    ["Details of included files, merged documents or layers", `${report.producerInfoCount}`],
    ["Comments that name their author", `${report.annotationAuthorCount}`],
    ["Filled-in form fields", `${report.formValueCount}`],
    ["File identifier (/ID), which can link copies", report.hasDocumentId ? "Yes" : "No"],
    ["Objects nothing in the file uses (a saved copy drops them)", `${report.unusedObjectCount}`],
  ];
  return (
    <dl className="grid grid-cols-[1fr_auto] gap-x-4 gap-y-1 text-sm">
      {rows.map(([label, value]) => (
        <div key={label} className="contents">
          <dt className="text-muted-foreground">{label}</dt>
          <dd className="text-right tabular-nums">{value}</dd>
        </div>
      ))}
    </dl>
  );
}

function InfoTable({ report }: { report: PdfReport }) {
  if (report.info.length === 0) {
    return <p className="text-sm text-muted-foreground">No document information (/Info).</p>;
  }
  return (
    <div className="space-y-1">
      <h3 className="text-xs font-medium text-muted-foreground">Document information (/Info)</h3>
      <table className="w-full table-fixed text-sm">
        <tbody className="divide-y">
          {report.info.map((entry, index) => (
            <tr key={`${index}-${entry.key}`}>
              <th scope="row" className="w-1/3 py-1 pr-3 text-left align-top font-medium break-words">
                {visibleText(entry.key, 128)}
              </th>
              <td className="selectable py-1 align-top break-words">{infoValueText(entry.value)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      {report.infoOmitted > 0 ? <p className="text-xs text-muted-foreground">{report.infoOmitted} more entries are not listed.</p> : null}
    </div>
  );
}

interface PdfReportViewProps {
  inspection: Inspection;
  onAllowDownload: () => void;
  onRetry: () => void;
}

/** What the PDF carries, as the engine read it. Every value from the file goes through visibleText(). */
export function PdfReportView({ inspection, onAllowDownload, onRetry }: PdfReportViewProps) {
  switch (inspection.state) {
    case "loading":
      return (
        <p className="flex items-center gap-2 text-sm text-muted-foreground" role="status">
          <Loader2 className="size-4 animate-spin" /> Reading the PDF…
        </p>
      );
    case "failed":
      return (
        <div className="space-y-2 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
          <p>{visibleText(inspection.message, 500)}</p>
          {inspection.code === "cloud_placeholder" ? (
            <Button size="sm" variant="outline" onClick={onAllowDownload}>
              Download the file and read it
            </Button>
          ) : (
            <Button size="sm" variant="outline" onClick={onRetry}>
              Try again
            </Button>
          )}
        </div>
      );
    case "done": {
      const { report } = inspection;
      return (
        <div className="space-y-3">
          <p className="text-sm">
            PDF {visibleText(report.pdfVersion, 16)} · {report.pageCount} {report.pageCount === 1 ? "page" : "pages"}
          </p>
          <Flags report={report} />
          <div className="grid gap-4 md:grid-cols-2">
            <InfoTable report={report} />
            <Findings report={report} />
          </div>
        </div>
      );
    }
  }
}
