import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { visibleText } from "@/lib/visible-text";
import type { FindingKind, MediaField, MediaKind, MediaReport } from "@/types/ipc";

/** Each kind of finding, how it is named and how much it can give away. */
export const FINDING_LABELS: Record<FindingKind, { label: string; hint: string; tone: "danger" | "warning" | "neutral" }> = {
  location: { label: "Location", hint: "GPS coordinates and place names.", tone: "danger" },
  people: { label: "People", hint: "Names of authors, owners and copyright holders.", tone: "warning" },
  device: { label: "Camera or device", hint: "Make, model, serial numbers and settings.", tone: "warning" },
  makerNotes: { label: "Camera maker's notes", hint: "Private data the camera maker stores, often with serial numbers.", tone: "warning" },
  previews: { label: "Previews and thumbnails", hint: "Small copies of the picture, which can show what was cropped or edited out.", tone: "warning" },
  dates: { label: "Dates and times", hint: "When it was taken, changed or saved.", tone: "neutral" },
  descriptions: { label: "Titles and descriptions", hint: "Titles, descriptions, comments and keywords.", tone: "neutral" },
  history: { label: "Editing history", hint: "The programs that edited it and what they did.", tone: "neutral" },
};

export const FIELD_LABELS: Record<MediaField, string> = {
  title: "Title",
  description: "Description",
  creator: "Creator",
  copyright: "Copyright notice",
  keywords: "Keywords",
  dateTaken: "Date taken",
};

const KIND_LABELS: Record<MediaKind, string> = {
  image: "Picture",
  video: "Video",
  audio: "Audio",
  other: "File",
};

/** What MetaForge can do with the file, in a line. */
function capabilityLine(report: MediaReport): string {
  const { capability } = report;
  if (capability.canEdit && capability.canStrip) return "MetaForge can remove its metadata or change its fields.";
  if (capability.canStrip) {
    return capability.kind === "video"
      ? "MetaForge can remove the video's container tags (not metadata inside the video stream)."
      : "MetaForge can remove its metadata.";
  }
  return "MetaForge can show what it carries, but does not change it.";
}

interface MediaOverviewProps {
  report: MediaReport;
  /** Reads the file again with its embedded and timed metadata. */
  onDeepScan: () => void;
}

/** What a picture, video or audio file reveals. Every value from the file goes through visibleText(). */
export function MediaOverview({ report, onDeepScan }: MediaOverviewProps) {
  const { capability } = report;
  const typeName = report.fileType === "" ? "Unrecognised file" : visibleText(report.fileType, 40);
  const fieldsWithValues = report.fields.filter((field) => field.values.length > 0);
  return (
    <div className="space-y-5">
      <div className="space-y-1">
        <p className="text-sm">
          <span className="font-medium">{KIND_LABELS[capability.kind]}</span> · {typeName}
          {report.mimeType ? <span className="text-muted-foreground"> ({visibleText(report.mimeType, 80)})</span> : null}
        </p>
        <p className="text-sm text-muted-foreground">{capabilityLine(report)}</p>
        {capability.reason ? <p className="text-sm text-muted-foreground">{visibleText(capability.reason, 600)}</p> : null}
      </div>

      <section className="space-y-2" aria-label="What this file reveals">
        <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">What it reveals</h3>
        {report.findings.length === 0 ? (
          <p className="text-sm text-muted-foreground">No metadata of these kinds was found.</p>
        ) : (
          <ul className="grid gap-2 sm:grid-cols-2">
            {report.findings.map((finding) => {
              const label = FINDING_LABELS[finding.kind];
              return (
                <li key={finding.kind} className="space-y-1 rounded-md border p-3">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-sm font-medium">{label.label}</span>
                    <Badge tone={label.tone}>
                      {finding.count} {finding.count === 1 ? "tag" : "tags"}
                    </Badge>
                  </div>
                  <p className="text-xs text-muted-foreground">{label.hint}</p>
                  {finding.examples.length > 0 ? (
                    <p className="selectable truncate text-xs" title={finding.examples.map((example) => visibleText(example, 200)).join(", ")}>
                      {finding.examples.map((example) => visibleText(example, 80)).join(", ")}
                    </p>
                  ) : null}
                </li>
              );
            })}
          </ul>
        )}
      </section>

      {capability.canEdit ? (
        <section className="space-y-2" aria-label="Fields">
          <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">Fields</h3>
          {fieldsWithValues.length === 0 ? (
            <p className="text-sm text-muted-foreground">None of the fields MetaForge can change has a value.</p>
          ) : (
            <dl className="grid grid-cols-[9rem_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
              {fieldsWithValues.map((field) => (
                <div key={field.field} className="contents">
                  <dt className="text-muted-foreground">{FIELD_LABELS[field.field]}</dt>
                  <dd className="selectable break-words">{field.values.map((value) => visibleText(value, 600)).join("; ")}</dd>
                </div>
              ))}
            </dl>
          )}
        </section>
      ) : null}

      {report.warnings.length > 0 ? (
        <section className="space-y-1 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" aria-label="ExifTool's warnings">
          <h3 className="font-medium">ExifTool&apos;s warnings about this file</h3>
          <ul className="list-disc space-y-1 pl-5">
            {report.warnings.map((warning, index) => (
              <li key={index}>{visibleText(warning, 600)}</li>
            ))}
          </ul>
        </section>
      ) : null}

      {report.deepScan ? (
        <p className="text-xs text-muted-foreground">Embedded and timed metadata was read too (deep scan).</p>
      ) : (
        <div className="flex flex-wrap items-center gap-3 text-sm">
          <Button variant="outline" size="sm" onClick={onDeepScan}>
            Read embedded and timed metadata too
          </Button>
          <span className="text-xs text-muted-foreground">
            Slower. Finds metadata stored inside the content, such as a video&apos;s GPS track or a picture embedded in another.
          </span>
        </div>
      )}
    </div>
  );
}
