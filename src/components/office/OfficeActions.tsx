import { useCallback, useEffect, useId, useMemo, useState } from "react";
import { keepsChangeHistory } from "@/components/office/OfficeOverview";
import { Segmented } from "@/components/ui/tabs";
import { localInputToTypedTime } from "@/lib/time";
import { hasHiddenCharacters } from "@/lib/visible-text";
import type { FieldEdit, OfficeEdit, OfficeReport, OfficeSaveRequest, TypedTime } from "@/types/ipc";

type Preset = OfficeSaveRequest["preset"];
type Op = "leave" | "set" | "clear";

interface FieldState {
  op: Op;
  value: string;
}

const TEXT_FIELDS = [
  { field: "title", label: "Title" },
  { field: "subject", label: "Subject" },
  { field: "creator", label: "Author" },
  { field: "keywords", label: "Keywords" },
  { field: "description", label: "Comments" },
  { field: "lastModifiedBy", label: "Last saved by" },
  { field: "company", label: "Company" },
  { field: "manager", label: "Manager" },
] as const;

const DATE_FIELDS = [
  { field: "created", label: "Created" },
  { field: "modified", label: "Modified" },
] as const;

type TextField = (typeof TEXT_FIELDS)[number]["field"];
type DateField = (typeof DATE_FIELDS)[number]["field"];

type Removals = Pick<
  OfficeEdit,
  | "removeCommentsAndAuthors"
  | "removeCustomProperties"
  | "removeThumbnail"
  | "removeRsidsAndDocIds"
  | "removeExcelAbsPath"
  | "removeSharepointCustomXml"
  | "removeUnreferencedParts"
  | "normaliseZipTimestamps1980"
>;

const NO_REMOVALS: Removals = {
  removeCommentsAndAuthors: false,
  removeCustomProperties: false,
  removeThumbnail: false,
  removeRsidsAndDocIds: false,
  removeExcelAbsPath: false,
  removeSharepointCustomXml: false,
  removeUnreferencedParts: false,
  normaliseZipTimestamps1980: false,
};

/** Most characters a property may hold here; Rust checks every value again. */
const MAX_CHARS = 4096;

/** The current text of a property, when it can be put in a box as it is. */
function current(report: OfficeReport, field: TextField): string {
  const value = field === "company" || field === "manager" ? report.app?.[field] : report.core?.[field];
  return value && !hasHiddenCharacters(value) ? value : "";
}

function textEdit({ op, value }: FieldState): FieldEdit<string> {
  return op === "set" ? { op, value } : { op };
}

function dateEdit({ op, value }: FieldState): FieldEdit<TypedTime> | null {
  if (op !== "set") return { op };
  const time = localInputToTypedTime(value);
  return time ? { op, value: time } : null;
}

const controlClass = "h-8 rounded-md border bg-background px-2 text-sm outline-none focus-visible:ring-[3px] focus-visible:ring-ring/50";

interface CustomFormProps {
  report: OfficeReport;
  busy: boolean;
  onEdit: (edit: OfficeEdit | null, problem: string | null) => void;
}

/** Edit of an Office file's properties, with the clean-ups to apply alongside. */
function CustomForm({ report, busy, onEdit }: CustomFormProps) {
  const id = useId();
  const [fields, setFields] = useState<Record<TextField | DateField, FieldState>>(() => ({
    title: { op: "leave", value: current(report, "title") },
    subject: { op: "leave", value: current(report, "subject") },
    creator: { op: "leave", value: current(report, "creator") },
    keywords: { op: "leave", value: current(report, "keywords") },
    description: { op: "leave", value: current(report, "description") },
    lastModifiedBy: { op: "leave", value: current(report, "lastModifiedBy") },
    company: { op: "leave", value: current(report, "company") },
    manager: { op: "leave", value: current(report, "manager") },
    created: { op: "leave", value: "" },
    modified: { op: "leave", value: "" },
  }));
  const [removals, setRemovals] = useState<Removals>(NO_REMOVALS);
  const word = report.kind === "docx";
  const excel = report.kind === "xlsx";
  const tracked = word && (report.trackedChanges.revisionCount > 0 || report.trackedChanges.deletedTextCount > 0);

  const built = useMemo((): { edit: OfficeEdit | null; problem: string | null } => {
    const created = dateEdit(fields.created);
    const modified = dateEdit(fields.modified);
    if (!created || !modified) return { edit: null, problem: "Give a full date and time for each date you change." };
    const tooLong = TEXT_FIELDS.find(({ field }) => fields[field].op === "set" && Array.from(fields[field].value).length > MAX_CHARS);
    if (tooLong) return { edit: null, problem: `${tooLong.label} may have at most 4,096 characters.` };
    const empty = TEXT_FIELDS.find(({ field }) => fields[field].op === "set" && fields[field].value === "");
    if (empty) return { edit: null, problem: `${empty.label} is empty. To remove it, choose Remove.` };
    const edit: OfficeEdit = {
      title: textEdit(fields.title),
      subject: textEdit(fields.subject),
      creator: textEdit(fields.creator),
      keywords: textEdit(fields.keywords),
      description: textEdit(fields.description),
      lastModifiedBy: textEdit(fields.lastModifiedBy),
      company: textEdit(fields.company),
      manager: textEdit(fields.manager),
      created,
      modified,
      ...removals,
      removeRsidsAndDocIds: (word || excel) && removals.removeRsidsAndDocIds,
      removeExcelAbsPath: excel && removals.removeExcelAbsPath,
      anonymiseTrackedChanges: false,
    };
    const changes = Object.values(fields).some((state) => state.op !== "leave") || Object.values(removals).some(Boolean);
    return changes ? { edit, problem: null } : { edit: null, problem: null };
  }, [fields, removals, word, excel]);

  useEffect(() => onEdit(built.edit, built.problem), [built, onEdit]);

  const update = (field: TextField | DateField, next: Partial<FieldState>) => setFields((all) => ({ ...all, [field]: { ...all[field], ...next } }));
  const toggle = (key: keyof Removals, label: string) => (
    <label key={key} className="flex items-start gap-2 text-sm">
      <input type="checkbox" className="mt-1" checked={removals[key]} disabled={busy} onChange={(event) => setRemovals((all) => ({ ...all, [key]: event.target.checked }))} />
      <span>{label}</span>
    </label>
  );

  return (
    <div className="space-y-4">
      <div className="space-y-2">
        {[...TEXT_FIELDS, ...DATE_FIELDS].map(({ field, label }) => {
          const state = fields[field];
          const date = field === "created" || field === "modified";
          return (
            <div key={field} className="grid grid-cols-[8rem_6.5rem_minmax(0,1fr)] items-center gap-2">
              <label htmlFor={`${id}-${field}`} className="text-sm">
                {label}
              </label>
              <select id={`${id}-${field}`} className={controlClass} value={state.op} disabled={busy} onChange={(event) => update(field, { op: event.target.value as Op })}>
                <option value="leave">Keep</option>
                <option value="set">Change</option>
                <option value="clear">Remove</option>
              </select>
              {state.op === "set" ? (
                <input
                  type={date ? "datetime-local" : "text"}
                  step={date ? 1 : undefined}
                  max={date ? "9999-12-31T23:59:59" : undefined}
                  className={`${controlClass} selectable min-w-0`}
                  aria-label={`New ${label.toLowerCase()}`}
                  value={state.value}
                  autoComplete="off"
                  disabled={busy}
                  onChange={(event) => update(field, { value: event.target.value })}
                />
              ) : (
                <span className="text-xs text-muted-foreground">{state.op === "leave" ? "Kept as it is" : "Removed"}</span>
              )}
            </div>
          );
        })}
        <p className="text-xs text-muted-foreground">
          Dates are this computer&apos;s local time. {word ? "Word keeps them to the minute, so seconds are dropped." : "They are kept to the second."}
        </p>
      </div>
      <fieldset className="space-y-1.5">
        <legend className="mb-1 text-xs font-medium tracking-wide text-muted-foreground uppercase">Also remove</legend>
        {toggle("removeCommentsAndAuthors", "Comments and their authors (with the pictures only comments use)")}
        {toggle("removeCustomProperties", "Custom properties, unless they include a sensitivity label (then all of them stay)")}
        {toggle("removeThumbnail", "The thumbnail picture of the first page")}
        {word ? toggle("removeRsidsAndDocIds", "Revision session and document identifiers, which can link versions of a document") : null}
        {excel ? toggle("removeExcelAbsPath", "The folder the workbook was last saved in") : null}
        {excel ? toggle("removeRsidsAndDocIds", "The workbook's document, sheet and window identifiers, which can link a copy to its original") : null}
        {toggle("removeSharepointCustomXml", "SharePoint and document-management data")}
        {toggle("removeUnreferencedParts", "Files inside the document that nothing in it uses")}
        {toggle("normaliseZipTimestamps1980", "Store archive dates as Office does (1980-01-01, without extra fields)")}
        {tracked ? (
          <p className="text-xs text-muted-foreground">
            {"This document's tracked changes stop each of these but the last two, unless you choose to keep them anonymised."}
          </p>
        ) : null}
        {keepsChangeHistory(report) ? (
          <p className="text-xs text-muted-foreground">
            {"This workbook's change history (legacy Track Changes) stops each of these but the last two: turn off change tracking in Excel first, which deletes it."}
          </p>
        ) : null}
      </fieldset>
    </div>
  );
}

interface OfficeActionsProps {
  report: OfficeReport;
  busy: boolean;
  /** The request the user has set up, or null (with what is missing, if anything). */
  onRequest: (request: OfficeSaveRequest | null, title: string, problem: string | null) => void;
  /** The choice shown first: Corporate Clean unless given. */
  initialPreset?: Preset;
}

/** Corporate Clean, Fresh Document (PLAN §5.1, O14) and a custom edit of an Office file. */
export function OfficeActions({ report, busy, onRequest, initialPreset = "corporateClean" }: OfficeActionsProps) {
  const [preset, setPreset] = useState<Preset>(initialPreset);
  const [clearAuthors, setClearAuthors] = useState(true);
  const [removeRsids, setRemoveRsids] = useState(true);
  const [custom, setCustom] = useState<{ edit: OfficeEdit | null; problem: string | null }>({ edit: null, problem: null });
  const word = report.kind === "docx";
  const excel = report.kind === "xlsx";
  const changeHistory = keepsChangeHistory(report);
  const customEdit = useCallback(
    (edit: OfficeEdit | null, problem: string | null) => setCustom((was) => (was.edit === edit && was.problem === problem ? was : { edit, problem })),
    [],
  );

  useEffect(() => {
    if (preset === "corporateClean") onRequest({ preset, anonymiseTrackedChanges: false }, "Corporate Clean", null);
    else if (preset === "freshDocument")
      onRequest({ preset, clearAuthors, removeRsidsAndDocIds: (word || excel) && removeRsids, anonymiseTrackedChanges: false }, "Fresh Document", null);
    else
      onRequest(custom.edit ? { preset, edit: custom.edit } : null, "Edit properties", custom.problem ?? (custom.edit ? null : "Change a property or tick a clean-up to review an edit."));
  }, [preset, clearAuthors, removeRsids, word, excel, custom, onRequest]);

  return (
    <div className="space-y-3">
      <Segmented
        label="What to do"
        items={[
          { value: "corporateClean", label: "Corporate Clean" },
          { value: "freshDocument", label: "Fresh Document" },
          { value: "custom", label: "Edit properties" },
        ]}
        value={preset}
        onChange={setPreset}
        disabled={busy}
      />
      {preset === "corporateClean" ? (
        <p className="text-sm text-muted-foreground">
          For sharing outside your organisation. Removes the author, the last person to save it, company, manager, template,
          hyperlink base and last-printed date; resets the revision number and editing time; removes comments with their
          authors, custom properties unless they include a sensitivity label (then all of them stay), the thumbnail,{" "}
          {word ? "revision session and document identifiers, " : ""}
          {excel ? "the folder it was last saved in, its document, sheet and window identifiers, " : ""}SharePoint data and files
          nothing uses; and stores the archive as Office does. The created and modified dates stay, and so do the name and version
          of the program that saved it.
          {word ? " Tracked changes stop the clean-up, unless you choose to keep them anonymised." : ""}
          {changeHistory
            ? " This workbook's change history (legacy Track Changes) stops the clean-up: turn off change tracking in Excel first, which deletes it."
            : ""}
        </p>
      ) : null}
      {preset === "freshDocument" ? (
        <div className="space-y-2 text-sm">
          <p className="text-muted-foreground">
            Makes the file look newly made: created and modified become now, the revision number and editing time are reset, the
            last-printed date is removed, files nothing uses are removed and the archive is stored as Office does. Comments and
            content stay.
            {word ? " With the identifiers option ticked, tracked changes stop it, unless you choose to keep them anonymised." : ""}
            {changeHistory
              ? " This workbook's change history (legacy Track Changes) stops it: turn off change tracking in Excel first, which deletes it."
              : ""}
          </p>
          <label className="flex items-start gap-2">
            <input type="checkbox" className="mt-1" checked={clearAuthors} disabled={busy} onChange={(event) => setClearAuthors(event.target.checked)} />
            <span>Also remove the author and the last person to save it.</span>
          </label>
          {word || excel ? (
            <label className="flex items-start gap-2">
              <input type="checkbox" className="mt-1" checked={removeRsids} disabled={busy} onChange={(event) => setRemoveRsids(event.target.checked)} />
              <span>
                {word
                  ? "Also remove revision session and document identifiers, which can link this document to its earlier versions."
                  : "Also remove the document, sheet and window identifiers, which can link this workbook to its earlier versions."}
              </span>
            </label>
          ) : null}
        </div>
      ) : null}
      {preset === "custom" ? (
        <CustomForm report={report} busy={busy} onEdit={customEdit} />
      ) : null}
    </div>
  );
}
