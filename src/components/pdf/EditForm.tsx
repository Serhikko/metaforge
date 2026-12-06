import { useId, useState } from "react";
import { Save } from "lucide-react";
import { Button } from "@/components/ui/button";
import { hasHiddenCharacters } from "@/lib/visible-text";
import type { FieldEdit, PdfEditRequest, PdfReport, TypedTime } from "@/types/ipc";

/** Edit's request without the signature permission, which the panel adds. */
export type EditChanges = Omit<PdfEditRequest, "allowBreakingSignature">;

type Op = "leave" | "set" | "clear";

interface FieldState {
  op: Op;
  value: string;
}

const TEXT_FIELDS = [
  { field: "title", key: "Title", label: "Title" },
  { field: "author", key: "Author", label: "Author" },
  { field: "subject", key: "Subject", label: "Subject" },
  { field: "keywords", key: "Keywords", label: "Keywords" },
  { field: "creator", key: "Creator", label: "Creating application" },
  { field: "producer", key: "Producer", label: "PDF producer" },
] as const;

const DATE_FIELDS = [
  { field: "created", key: "CreationDate", label: "Created" },
  { field: "modified", key: "ModDate", label: "Modified" },
] as const;

type TextField = (typeof TEXT_FIELDS)[number]["field"];
type DateField = (typeof DATE_FIELDS)[number]["field"];
type Fields = Record<TextField | DateField, FieldState>;

/** Most characters Rust accepts for a value (MAX_VALUE_CHARS in engines/pdf/edit.rs). */
const MAX_VALUE_CHARS = 4096;

/**
 * Characters as Rust counts them (code points). `length`, and an input's maxLength, count UTF-16 units, in
 * which an emoji is two; maxLength would also cut a long paste short without saying so.
 */
function characterCount(text: string): number {
  return Array.from(text).length;
}

/**
 * A date the form can send: what a datetime-local input gives (without seconds when they are zero), for a
 * year from 1 to 9999, the range Rust accepts. The input itself lets longer years through.
 */
const DATE_VALUE = /^(\d{4})-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?$/;

function dateInRange(value: string): boolean {
  const year = DATE_VALUE.exec(value)?.[1];
  return year !== undefined && Number(year) >= 1;
}

/**
 * The value a "Change" box starts with: the current text, when the report holds all of it and it has no
 * hidden characters (an invisible or reordering character would be copied into the box unseen).
 */
function currentText(report: PdfReport, key: string): string {
  const entry = report.info.find((candidate) => candidate.key === key);
  if (entry?.value.kind !== "text" || entry.value.truncated || hasHiddenCharacters(entry.value.text)) return "";
  return entry.value.text;
}

function initialFields(report: PdfReport): Fields {
  const leave = (value: string): FieldState => ({ op: "leave", value });
  return {
    title: leave(currentText(report, "Title")),
    author: leave(currentText(report, "Author")),
    subject: leave(currentText(report, "Subject")),
    keywords: leave(currentText(report, "Keywords")),
    creator: leave(currentText(report, "Creator")),
    producer: leave(currentText(report, "Producer")),
    created: leave(""),
    modified: leave(""),
  };
}

function textEdit({ op, value }: FieldState): FieldEdit<string> {
  return op === "set" ? { op, value } : { op };
}

/**
 * A datetime-local value as a zone-less time, which Edit writes without a time zone. The input leaves out
 * the seconds when they are zero, and Rust wants them.
 */
function dateEdit({ op, value }: FieldState): FieldEdit<TypedTime> {
  if (op !== "set") return { op };
  return { op, value: { kind: "local", iso: value.length === 16 ? `${value}:00` : value } };
}

const controlClass = "h-8 rounded-md border bg-background px-2 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50";

interface FieldRowProps {
  label: string;
  state: FieldState;
  onChange: (state: FieldState) => void;
  disabled: boolean;
  kind: "text" | "date";
}

function FieldRow({ label, state, onChange, disabled, kind }: FieldRowProps) {
  const id = useId();
  return (
    <div className="grid grid-cols-[9rem_6.5rem_minmax(0,1fr)] items-center gap-2">
      <label htmlFor={`${id}-op`} className="text-sm">
        {label}
      </label>
      <select
        id={`${id}-op`}
        className={controlClass}
        value={state.op}
        disabled={disabled}
        onChange={(event) => onChange({ ...state, op: event.target.value as Op })}
      >
        <option value="leave">Keep</option>
        <option value="set">Change</option>
        <option value="clear">Remove</option>
      </select>
      {state.op === "set" ? (
        kind === "text" ? (
          <input
            type="text"
            className={`${controlClass} selectable min-w-0`}
            aria-label={`New ${label.toLowerCase()}`}
            value={state.value}
            autoComplete="off"
            disabled={disabled}
            onChange={(event) => onChange({ ...state, value: event.target.value })}
          />
        ) : (
          <input
            type="datetime-local"
            step={1}
            max="9999-12-31T23:59:59"
            className={`${controlClass} selectable min-w-0`}
            aria-label={`New ${label.toLowerCase()} date and time`}
            value={state.value}
            disabled={disabled}
            onChange={(event) => onChange({ ...state, value: event.target.value })}
          />
        )
      ) : (
        <span className="text-xs text-muted-foreground">{state.op === "leave" ? "Kept as it is" : "Removed"}</span>
      )}
    </div>
  );
}

interface EditFormProps {
  report: PdfReport;
  /** A save is running: nothing can be changed. */
  busy: boolean;
  /** The destination and any confirmations allow a save. */
  canSave: boolean;
  onEdit: (changes: EditChanges) => void;
}

/** Edit (PLAN §5.2). Mount it anew for each reading of the file (key it by the reading's key), so it starts from the report. */
export function EditForm({ report, busy, canSave, onEdit }: EditFormProps) {
  const [fields, setFields] = useState<Fields>(() => initialFields(report));
  const [removeOtherEntries, setRemoveOtherEntries] = useState(false);
  const [newDocumentId, setNewDocumentId] = useState(false);

  const update = (field: TextField | DateField) => (state: FieldState) => setFields((current) => ({ ...current, [field]: state }));
  const changesSomething = removeOtherEntries || newDocumentId || Object.values(fields).some((state) => state.op !== "leave");
  const datesSet = DATE_FIELDS.map(({ field }) => fields[field]).filter((state) => state.op === "set");
  const dateMissing = datesSet.some((state) => state.value === "");
  const dateOutOfRange = datesSet.some((state) => state.value !== "" && !dateInRange(state.value));
  const tooLong = TEXT_FIELDS.filter(({ field }) => fields[field].op === "set" && characterCount(fields[field].value) > MAX_VALUE_CHARS);

  const submit = () =>
    onEdit({
      title: textEdit(fields.title),
      author: textEdit(fields.author),
      subject: textEdit(fields.subject),
      keywords: textEdit(fields.keywords),
      creator: textEdit(fields.creator),
      producer: textEdit(fields.producer),
      created: dateEdit(fields.created),
      modified: dateEdit(fields.modified),
      removeOtherEntries,
      newDocumentId,
    });

  return (
    <section className="space-y-3 rounded-md border p-3">
      <div className="space-y-1">
        <h3 className="text-sm font-semibold">Edit document information</h3>
        <p className="text-sm text-muted-foreground">
          Changes the fields below. A field set to an empty value is removed. Dates are saved without a time zone.
        </p>
        {report.hasXmp ? (
          <p className="text-sm text-muted-foreground">
            This file also has XMP metadata. It is replaced by a short version that holds only these fields (and the
            file&apos;s PDF/A claim, if it makes one). Everything else in it, such as editing history, document IDs, rights
            statements and an accessibility (PDF/UA) mark, is removed.
          </p>
        ) : null}
      </div>
      <div className="space-y-2">
        {TEXT_FIELDS.map(({ field, label }) => (
          <FieldRow key={field} label={label} kind="text" state={fields[field]} onChange={update(field)} disabled={busy} />
        ))}
        {DATE_FIELDS.map(({ field, label }) => (
          <FieldRow key={field} label={label} kind="date" state={fields[field]} onChange={update(field)} disabled={busy} />
        ))}
      </div>
      <label className="flex items-start gap-2 text-sm">
        <input
          type="checkbox"
          className="mt-1"
          checked={removeOtherEntries}
          disabled={busy}
          onChange={(event) => setRemoveOtherEntries(event.target.checked)}
        />
        <span>Remove every other document information entry (all but the fields above and /Trapped).</span>
      </label>
      {report.hasDocumentId ? (
        <label className="flex items-start gap-2 text-sm">
          <input type="checkbox" className="mt-1" checked={newDocumentId} disabled={busy} onChange={(event) => setNewDocumentId(event.target.checked)} />
          <span>Give the file a new permanent identifier. Otherwise it keeps the original&apos;s, which can link the two.</span>
        </label>
      ) : null}
      {dateMissing ? <p className="text-xs text-warning">Choose a date and time for each date you change.</p> : null}
      {dateOutOfRange ? <p className="text-xs text-warning">Choose dates between the years 1 and 9999.</p> : null}
      {tooLong.map(({ field, label }) => (
        <p key={field} className="text-xs text-warning">
          {label} is too long: it may have at most 4,096 characters.
        </p>
      ))}
      <Button
        onClick={submit}
        disabled={busy || !canSave || !changesSomething || dateMissing || dateOutOfRange || tooLong.length > 0}
      >
        <Save /> Save the changes
      </Button>
    </section>
  );
}
