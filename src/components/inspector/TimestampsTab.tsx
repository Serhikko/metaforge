import { useState, type ReactNode } from "react";
import { CalendarClock } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { errorMessage, ipc } from "@/lib/ipc";
import { formatTypedTime, localHint, localInputToTypedTime } from "@/lib/time";
import { visibleText } from "@/lib/visible-text";
import type { DatesApplied } from "@/hooks/useDatesApplied";
import type { FileSummary, InternalTimestamp, TimestampKind, TimestampReport, TimestampSeverity, TypedTime, VolumeFs } from "@/types/ipc";

const SEVERITY: Record<TimestampSeverity, { label: string; tone: "neutral" | "warning" | "danger" }> = {
  info: { label: "Info", tone: "neutral" },
  notable: { label: "Worth a look", tone: "warning" },
  anomaly: { label: "Inconsistent", tone: "danger" },
};

const KIND_LABELS: Record<TimestampKind, string> = {
  created: "Created",
  modified: "Modified",
  lastPrinted: "Last printed",
  digitized: "Digitised",
  metadataModified: "Metadata changed",
  other: "Other date",
};

function volumeName(volume: VolumeFs): string {
  if (typeof volume === "object") return visibleText(volume.other, 40);
  return { ntfs: "NTFS", refs: "ReFS", fat32: "FAT32", exfat: "exFAT", unknown: "an unknown file system" }[volume];
}

function TimeValue({ time }: { time: TypedTime | null }) {
  if (time === null) return <span className="text-muted-foreground">Not kept</span>;
  const hint = localHint(time);
  return (
    <span className="selectable tabular-nums">
      {formatTypedTime(time)}
      {hint ? <span className="block text-xs text-muted-foreground">{hint} on this computer</span> : null}
    </span>
  );
}

function Card({ title, subtitle, children }: { title: string; subtitle: string; children: ReactNode }) {
  return (
    <section className="space-y-3 rounded-lg border p-4">
      <div>
        <h3 className="text-sm font-semibold">{title}</h3>
        <p className="text-xs text-muted-foreground">{subtitle}</p>
      </div>
      {children}
    </section>
  );
}

/** The internal Created and Modified dates the file system's dates can be set from. */
function syncSource(internal: InternalTimestamp[]): { created: TypedTime | null; modified: TypedTime | null } {
  const first = (kind: TimestampKind) => internal.find((entry) => entry.kind === kind)?.value ?? null;
  return { created: first("created"), modified: first("modified") };
}

interface OsDateEditorProps {
  file: FileSummary;
  report: TimestampReport;
  dates: DatesApplied;
  disabled: boolean;
}

/** Sets the original's Created and Modified dates in place (N7), after the user confirms. */
function OsDateEditor({ file, report, dates, disabled }: OsDateEditorProps) {
  const [created, setCreated] = useState("");
  const [modified, setModified] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const source = syncSource(report.internal);

  const apply = (createdTime: TypedTime | null, modifiedTime: TypedTime | null) => {
    setBusy(true);
    setError(null);
    dates.starting();
    ipc
      .setOsTimestamps(file.id, createdTime, modifiedTime)
      .then((result) => {
        setConfirmed(false);
        dates.applied(result.file, result.applied);
      })
      .catch((cause: unknown) => setError(errorMessage(cause)))
      .finally(() => setBusy(false));
  };
  const message: { tone: "ok" | "error"; lines: string[] } | null =
    error !== null ? { tone: "error", lines: [error] } : dates.message ? { tone: "ok", lines: dates.message } : null;

  const createdTime = created === "" ? null : localInputToTypedTime(created);
  const modifiedTime = modified === "" ? null : localInputToTypedTime(modified);
  const invalid = (created !== "" && createdTime === null) || (modified !== "" && modifiedTime === null);
  const nothing = createdTime === null && modifiedTime === null;
  const locked = disabled || busy || !confirmed;

  return (
    <div className="space-y-3 border-t pt-3">
      <h4 className="text-sm font-medium">Change the original&apos;s Created and Modified dates</h4>
      <div className="grid gap-2 sm:grid-cols-2">
        <label className="space-y-1 text-sm">
          <span className="text-muted-foreground">New Created (this computer&apos;s time)</span>
          <input
            type="datetime-local"
            step={1}
            max="9999-12-31T23:59:59"
            className="selectable h-8 w-full rounded-md border bg-background px-2 text-sm"
            value={created}
            disabled={disabled || busy}
            onChange={(event) => setCreated(event.target.value)}
          />
        </label>
        <label className="space-y-1 text-sm">
          <span className="text-muted-foreground">New Modified (this computer&apos;s time)</span>
          <input
            type="datetime-local"
            step={1}
            max="9999-12-31T23:59:59"
            className="selectable h-8 w-full rounded-md border bg-background px-2 text-sm"
            value={modified}
            disabled={disabled || busy}
            onChange={(event) => setModified(event.target.value)}
          />
        </label>
      </div>
      <label className="flex items-start gap-2 text-sm">
        <input type="checkbox" className="mt-1" checked={confirmed} disabled={disabled || busy} onChange={(event) => setConfirmed(event.target.checked)} />
        <span>
          Change the original file&apos;s dates. Its content is not touched. MetaForge does not keep the old dates, so note them
          above if you may want them back.
        </span>
      </label>
      <div className="flex flex-wrap gap-2">
        <Button size="sm" onClick={() => apply(createdTime, modifiedTime)} disabled={locked || invalid || nothing}>
          <CalendarClock /> Set these dates
        </Button>
        {source.created || source.modified ? (
          <Button size="sm" variant="outline" onClick={() => apply(source.created, source.modified)} disabled={locked}>
            Use the file&apos;s own Created and Modified dates
          </Button>
        ) : null}
      </div>
      {invalid ? <p className="text-xs text-warning">Give a full date and time, between the years 1 and 9999.</p> : null}
      {message ? (
        <div className={message.tone === "ok" ? "text-sm text-success" : "text-sm text-warning"} role="status">
          {message.lines.map((line, index) => (
            <p key={index}>{visibleText(line, 600)}</p>
          ))}
        </div>
      ) : null}
    </div>
  );
}

interface TimestampsTabProps {
  file: FileSummary;
  report: TimestampReport;
  /** What changes the dates inside the file, said under them; null when MetaForge does not change this file. */
  insideChange: string | null;
  /** An Office file MetaForge can change, whose archive entries a clean-up can store as Office does. */
  officeChangeable: boolean;
  /** A save is running: the original's dates cannot be changed meanwhile. */
  busy: boolean;
  /** What the last change of dates reported, kept by the inspector (useDatesApplied). */
  dates: DatesApplied;
}

/** The three layers of a file's dates (ADR-002), the rules' explanations, and the actions on them. */
export function TimestampsTab({ file, report, insideChange, officeChangeable, busy, dates }: TimestampsTabProps) {
  const { os } = report;
  return (
    <div className="space-y-4 p-4">
      {report.findings.length > 0 ? (
        <section className="space-y-2" aria-label="What the dates say">
          {report.findings.map((finding) => (
            <div key={finding.id + finding.title} className="space-y-1 rounded-md border p-3">
              <div className="flex items-center gap-2">
                <Badge tone={SEVERITY[finding.severity].tone}>{SEVERITY[finding.severity].label}</Badge>
                <span className="text-sm font-medium">{visibleText(finding.title, 300)}</span>
              </div>
              <p className="text-sm text-muted-foreground">{visibleText(finding.explanation, 1200)}</p>
            </div>
          ))}
        </section>
      ) : (
        <p className="text-sm text-muted-foreground">Nothing about these dates needs explaining.</p>
      )}

      <Card title="Inside the file" subtitle="Dates the file's own metadata records. They travel with the file wherever it goes.">
        {report.internal.length === 0 ? (
          <p className="text-sm text-muted-foreground">The file&apos;s metadata records no dates MetaForge reads.</p>
        ) : (
          <table className="w-full table-fixed text-sm">
            <tbody className="divide-y">
              {report.internal.map((entry, index) => (
                <tr key={`${index}-${entry.group}-${entry.tag}`}>
                  <th scope="row" className="w-2/5 py-1.5 pr-3 text-left align-top font-normal">
                    <span className="font-medium">{KIND_LABELS[entry.kind]}</span>
                    <span className="block text-xs break-words text-muted-foreground">
                      {visibleText(entry.group, 60)} · {visibleText(entry.tag, 80)}
                    </span>
                  </th>
                  <td className="py-1.5 align-top">
                    <TimeValue time={entry.value} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
        {report.internal.length > 0 ? (
          <p className="text-xs text-muted-foreground">
            {insideChange ??
              "MetaForge does not change these in this version: only the Created and Modified dates Windows keeps (below) can be changed."}
          </p>
        ) : null}
      </Card>

      {report.archive ? (
        <Card title="Office archive" subtitle="An Office file is a ZIP archive; each entry in it has a date too.">
          <dl className="grid grid-cols-[10rem_minmax(0,1fr)] gap-x-4 gap-y-1 text-sm">
            <dt className="text-muted-foreground">Entries</dt>
            <dd>{report.archive.entryCount}</dd>
            <dt className="text-muted-foreground">Earliest</dt>
            <dd>
              <TimeValue time={report.archive.min} />
            </dd>
            <dt className="text-muted-foreground">Latest</dt>
            <dd>
              <TimeValue time={report.archive.max} />
            </dd>
          </dl>
          <p className="text-sm text-muted-foreground">
            {report.archive.allOffice1980
              ? "Every entry is dated 1980-01-01 00:00:00, as Microsoft 365 writes them: the archive gives nothing away."
              : "Microsoft 365 dates every entry 1980-01-01 00:00:00. Other dates show when, and on what kind of system, the file was last written."}
          </p>
          {officeChangeable && !report.archive.allOffice1980 ? (
            <p className="text-xs text-muted-foreground">
              Corporate Clean and Fresh Document store the entries as Office does; so does Edit with &quot;Store archive dates
              as Office does&quot;.
            </p>
          ) : null}
        </Card>
      ) : null}

      <Card
        title="On this computer"
        subtitle={`The file system's dates (${volumeName(os.volumeFs)}, ${visibleText(os.precisionLabel, 80)}). They stay on this computer: email and uploads do not carry them.`}
      >
        <dl className="grid grid-cols-[10rem_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
          <dt className="text-muted-foreground">Created</dt>
          <dd>
            <TimeValue time={os.created} />
          </dd>
          <dt className="text-muted-foreground">Modified</dt>
          <dd>
            <TimeValue time={os.modified} />
          </dd>
          <dt className="text-muted-foreground">Accessed</dt>
          <dd>
            <TimeValue time={os.accessed} />
          </dd>
          <dt className="text-muted-foreground">Changed (entry)</dt>
          <dd>
            <TimeValue time={os.changed} />
          </dd>
        </dl>
        {os.cloudSync ? (
          <p className="text-sm text-muted-foreground">
            {visibleText(os.cloudSync.provider, 60)} may sync this file
            {os.cloudSync.evidence === "folderName" ? " (only a folder name suggests it)" : ""}. A sync service can keep earlier
            versions and may set its own dates.
          </p>
        ) : null}
        <OsDateEditor file={file} report={report} dates={dates} disabled={busy} />
        <p className="text-xs text-muted-foreground">
          Changing these dates changes what Explorer and most programs show. It does not hide anything from a forensic
          examination: Windows keeps other records of when files change (such as the change time above, the file&apos;s
          directory entry and the change journal).
        </p>
      </Card>
    </div>
  );
}
