import { useEffect, useId, useMemo, useState } from "react";
import { FIELD_LABELS } from "@/components/media/MediaOverview";
import { hasHiddenCharacters } from "@/lib/visible-text";
import type { FieldChange, MediaEditRequest, MediaField, MediaReport } from "@/types/ipc";

// The limits Rust checks again (engines/exiftool/catalog.rs): characters are counted as code points.
const MAX_TEXT_CHARS = 2000;
const MAX_KEYWORDS = 100;
const MAX_KEYWORD_CHARS = 256;

export type Op = "leave" | "set" | "clear";
export type Zone = "none" | "utc" | "offset";

export interface FieldState {
  op: Op;
  /** Text, keywords one per line, or a datetime-local value. */
  value: string;
}

export interface DateZone {
  zone: Zone;
  /** "+02:00" or "-05:30" when zone is "offset". */
  offset: string;
}

const TEXT_FIELDS: { field: MediaField; multiLine: boolean }[] = [
  { field: "title", multiLine: true },
  { field: "description", multiLine: true },
  { field: "creator", multiLine: true },
  { field: "copyright", multiLine: false },
];

function characterCount(text: string): number {
  return Array.from(text).length;
}

/** Control characters other than tab (and, where allowed, CR and LF), line and paragraph separators, and noncharacters. */
function hasForbiddenCharacters(text: string, lineBreaks: boolean): boolean {
  for (const character of text) {
    const code = character.codePointAt(0) ?? 0;
    const control = code < 0x20 || (code >= 0x7f && code <= 0x9f);
    const allowed = code === 0x09 || (lineBreaks && (code === 0x0a || code === 0x0d));
    if ((control && !allowed) || code === 0x2028 || code === 0x2029) return true;
    if ((code >= 0xfdd0 && code <= 0xfdef) || (code & 0xfffe) === 0xfffe) return true;
  }
  return false;
}

/** What a field currently holds, when it can be put in a box as it is (no hidden characters). */
function currentValues(report: MediaReport, field: MediaField): string[] {
  const values = report.fields.find((candidate) => candidate.field === field)?.values ?? [];
  return values.some((value) => hasHiddenCharacters(value)) ? [] : values;
}

/** ExifTool's "2024:05:31 14:30:00+02:00" as a datetime-local value and a zone. */
export function parseExifDate(value: string): { local: string; zone: DateZone } | null {
  const match = /^(\d{4}):(\d{2}):(\d{2}) (\d{2}):(\d{2}):(\d{2})(Z|[+-]\d{2}:\d{2})?$/.exec(value);
  if (!match) return null;
  const [, year, month, day, hour, minute, second, zone] = match;
  const local = `${year}-${month}-${day}T${hour}:${minute}:${second}`;
  if (zone === undefined) return { local, zone: { zone: "none", offset: "" } };
  if (zone === "Z") return { local, zone: { zone: "utc", offset: "" } };
  return { local, zone: { zone: "offset", offset: zone } };
}

const OFFSET = /^[+-](\d{2}):(\d{2})$/;
const LOCAL = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/;

/** The date as Rust takes it, or null when it is not complete or not allowed. */
export function exifDate(local: string, zone: DateZone): string | null {
  const parts = LOCAL.exec(local);
  if (!parts) return null;
  const [, year, month, day, hour, minute, second = "00"] = parts;
  if (Number(year) < 1) return null;
  const base = `${year}:${month}:${day} ${hour}:${minute}:${second}`;
  if (zone.zone === "none") return base;
  if (zone.zone === "utc") return `${base}Z`;
  const offset = OFFSET.exec(zone.offset);
  if (!offset) return null;
  // As Rust allows: up to 14 hours, and minutes only below that.
  const [hours, minutes] = [Number(offset[1]), Number(offset[2])];
  if (minutes > 59 || hours > 14 || (hours === 14 && minutes !== 0)) return null;
  return `${base}${zone.offset}`;
}

function keywordList(text: string): string[] {
  return text
    .split(/\r?\n/)
    .map((keyword) => keyword.trim())
    .filter((keyword) => keyword !== "");
}

interface Built {
  request: MediaEditRequest | null;
  problems: string[];
}

export function build(fields: Record<MediaField, FieldState>, zone: DateZone): Built {
  const changes: FieldChange[] = [];
  const problems: string[] = [];
  for (const { field, multiLine } of TEXT_FIELDS) {
    const state = fields[field];
    const label = FIELD_LABELS[field];
    if (state.op === "clear") changes.push({ action: "clear", field });
    if (state.op !== "set") continue;
    if (state.value === "") problems.push(`${label} is empty. To remove it, choose Remove.`);
    else if (characterCount(state.value) > MAX_TEXT_CHARS) problems.push(`${label} may have at most 2,000 characters.`);
    else if (hasForbiddenCharacters(state.value, multiLine))
      problems.push(multiLine ? `${label} holds a control character.` : `${label} must be on one line.`);
    else if (field === "copyright" && state.value.endsWith(" ")) problems.push("A copyright notice cannot end with a space.");
    else changes.push({ action: "set", field, value: state.value });
  }
  const keywords = fields.keywords;
  if (keywords.op === "clear") changes.push({ action: "clear", field: "keywords" });
  if (keywords.op === "set") {
    const list = keywordList(keywords.value);
    if (list.length === 0) problems.push("Give at least one keyword, one per line. To remove them all, choose Remove.");
    else if (list.length > MAX_KEYWORDS) problems.push("A file can be given at most 100 keywords here.");
    else if (list.some((keyword) => characterCount(keyword) > MAX_KEYWORD_CHARS)) problems.push("Each keyword may have at most 256 characters.");
    else if (list.some((keyword) => hasForbiddenCharacters(keyword, false))) problems.push("A keyword holds a control character.");
    else changes.push({ action: "setList", field: "keywords", values: list });
  }
  const date = fields.dateTaken;
  if (date.op === "clear") changes.push({ action: "clear", field: "dateTaken" });
  if (date.op === "set") {
    const value = exifDate(date.value, zone);
    if (value === null) problems.push("Choose a full date and time taken (and a time zone like +02:00, if you give one).");
    else changes.push({ action: "set", field: "dateTaken", value });
  }
  return { request: problems.length === 0 && changes.length > 0 ? { changes } : null, problems };
}

function initialFields(report: MediaReport): { fields: Record<MediaField, FieldState>; zone: DateZone } {
  const leave = (value: string): FieldState => ({ op: "leave", value });
  const first = (field: MediaField) => currentValues(report, field)[0] ?? "";
  const date = parseExifDate(first("dateTaken"));
  return {
    fields: {
      title: leave(first("title")),
      description: leave(first("description")),
      creator: leave(first("creator")),
      copyright: leave(first("copyright")),
      keywords: leave(currentValues(report, "keywords").join("\n")),
      dateTaken: leave(date?.local ?? ""),
    },
    zone: date?.zone ?? { zone: "none", offset: "" },
  };
}

const controlClass = "rounded-md border bg-background px-2 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50";

function OpSelect({ id, op, disabled, onChange }: { id: string; op: Op; disabled: boolean; onChange: (op: Op) => void }) {
  return (
    <select id={id} className={`${controlClass} h-8`} value={op} disabled={disabled} onChange={(event) => onChange(event.target.value as Op)}>
      <option value="leave">Keep</option>
      <option value="set">Change</option>
      <option value="clear">Remove</option>
    </select>
  );
}

interface MediaEditFormProps {
  report: MediaReport;
  /** A save is being prepared or committed: nothing can be changed. */
  busy: boolean;
  /** The request the form holds, or null when there is nothing (valid) to change. */
  onRequest: (request: MediaEditRequest | null) => void;
}

/**
 * Edit of an image's six fields (PLAN §5.3). Mount it anew for each reading of the file (key it by the
 * reading's key), so it starts from the report. Rust checks every value again.
 */
export function MediaEditForm({ report, busy, onRequest }: MediaEditFormProps) {
  const [initial] = useState(() => initialFields(report));
  const [fields, setFields] = useState(initial.fields);
  const [zone, setZone] = useState<DateZone>(initial.zone);
  const id = useId();
  const built = useMemo(() => build(fields, zone), [fields, zone]);

  useEffect(() => onRequest(built.request), [built.request, onRequest]);

  const update = (field: MediaField, next: Partial<FieldState>) => setFields((current) => ({ ...current, [field]: { ...current[field], ...next } }));

  return (
    <div className="space-y-3">
      <p className="text-sm text-muted-foreground">
        Each field is written to every place the file keeps it (XMP, EXIF and IPTC), and copies Windows and other programs
        keep elsewhere are removed, so none keeps the old value. MetaForge reads every copy back before it saves.
      </p>
      <div className="space-y-2">
        {TEXT_FIELDS.map(({ field, multiLine }) => {
          const state = fields[field];
          const fieldId = `${id}-${field}`;
          return (
            <div key={field} className="grid grid-cols-[8rem_6.5rem_minmax(0,1fr)] items-start gap-2">
              <label htmlFor={`${fieldId}-op`} className="pt-1.5 text-sm">
                {FIELD_LABELS[field]}
              </label>
              <OpSelect id={`${fieldId}-op`} op={state.op} disabled={busy} onChange={(op) => update(field, { op })} />
              {state.op === "set" ? (
                multiLine ? (
                  <textarea
                    className={`${controlClass} selectable min-h-8 py-1`}
                    rows={field === "description" ? 3 : 1}
                    aria-label={`New ${FIELD_LABELS[field].toLowerCase()}`}
                    value={state.value}
                    disabled={busy}
                    onChange={(event) => update(field, { value: event.target.value })}
                  />
                ) : (
                  <input
                    type="text"
                    className={`${controlClass} selectable h-8 min-w-0`}
                    aria-label={`New ${FIELD_LABELS[field].toLowerCase()}`}
                    value={state.value}
                    autoComplete="off"
                    disabled={busy}
                    onChange={(event) => update(field, { value: event.target.value })}
                  />
                )
              ) : (
                <span className="pt-1.5 text-xs text-muted-foreground">{state.op === "leave" ? "Kept as it is" : "Removed everywhere"}</span>
              )}
            </div>
          );
        })}
        <div className="grid grid-cols-[8rem_6.5rem_minmax(0,1fr)] items-start gap-2">
          <label htmlFor={`${id}-keywords-op`} className="pt-1.5 text-sm">
            {FIELD_LABELS.keywords}
          </label>
          <OpSelect id={`${id}-keywords-op`} op={fields.keywords.op} disabled={busy} onChange={(op) => update("keywords", { op })} />
          {fields.keywords.op === "set" ? (
            <textarea
              className={`${controlClass} selectable min-h-8 py-1`}
              rows={3}
              aria-label="New keywords, one per line"
              placeholder="One keyword per line"
              value={fields.keywords.value}
              disabled={busy}
              onChange={(event) => update("keywords", { value: event.target.value })}
            />
          ) : (
            <span className="pt-1.5 text-xs text-muted-foreground">{fields.keywords.op === "leave" ? "Kept as they are" : "All removed"}</span>
          )}
        </div>
        <div className="grid grid-cols-[8rem_6.5rem_minmax(0,1fr)] items-start gap-2">
          <label htmlFor={`${id}-date-op`} className="pt-1.5 text-sm">
            {FIELD_LABELS.dateTaken}
          </label>
          <OpSelect id={`${id}-date-op`} op={fields.dateTaken.op} disabled={busy} onChange={(op) => update("dateTaken", { op })} />
          {fields.dateTaken.op === "set" ? (
            <div className="flex flex-wrap items-center gap-2">
              <input
                type="datetime-local"
                step={1}
                max="9999-12-31T23:59:59"
                className={`${controlClass} selectable h-8`}
                aria-label="New date and time taken"
                value={fields.dateTaken.value}
                disabled={busy}
                onChange={(event) => update("dateTaken", { value: event.target.value })}
              />
              <select
                className={`${controlClass} h-8`}
                aria-label="Time zone of the date taken"
                value={zone.zone}
                disabled={busy}
                onChange={(event) => setZone((current) => ({ ...current, zone: event.target.value as Zone }))}
              >
                <option value="none">No time zone</option>
                <option value="utc">UTC</option>
                <option value="offset">Offset from UTC</option>
              </select>
              {zone.zone === "offset" ? (
                <input
                  type="text"
                  className={`${controlClass} selectable h-8 w-24`}
                  aria-label="Offset from UTC, such as +02:00"
                  placeholder="+02:00"
                  value={zone.offset}
                  autoComplete="off"
                  disabled={busy}
                  onChange={(event) => setZone((current) => ({ ...current, offset: event.target.value.trim() }))}
                />
              ) : null}
            </div>
          ) : (
            <span className="pt-1.5 text-xs text-muted-foreground">{fields.dateTaken.op === "leave" ? "Kept as it is" : "Removed everywhere"}</span>
          )}
        </div>
      </div>
      {fields.dateTaken.op === "set" && zone.zone === "none" ? (
        <p className="text-xs text-muted-foreground">
          Without a time zone, MetaForge also removes the IPTC time of day, which ExifTool would otherwise write with this
          computer&apos;s own time zone.
        </p>
      ) : null}
      {built.problems.map((problem) => (
        <p key={problem} className="text-xs text-warning">
          {problem}
        </p>
      ))}
    </div>
  );
}
