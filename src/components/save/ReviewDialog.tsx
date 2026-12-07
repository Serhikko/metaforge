import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowRight, Loader2, Save } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { Destination, OverwriteAnswers } from "@/components/save/destination";
import { formatBytes } from "@/lib/utils";
import { visibleText } from "@/lib/visible-text";
import type { DiffRow, NamedStream, PreparedSave } from "@/types/ipc";

/** How many streams are named before "and N more". */
const STREAMS_NAMED = 5;

function describeStreams(streams: NamedStream[]): string {
  const named = streams
    .slice(0, STREAMS_NAMED)
    .map((stream) => `${visibleText(stream.name, 80)} (${formatBytes(stream.size)})`)
    .join(", ");
  const more = streams.length > STREAMS_NAMED ? `, and ${streams.length - STREAMS_NAMED} more` : "";
  return `${streams.length === 1 ? "1 named data stream" : `${streams.length} named data streams`}: ${named}${more}`;
}

const DESTINATION_TEXT: Record<Destination, string> = {
  copy: 'Saved as a copy beside the original, with "_clean" added to its name. The original is not changed.',
  saveAs: "Saved where you choose in the Windows dialog that opens next. The original is not changed.",
  overwrite: "Saved over the original, which is gone for good.",
};

function Value({ value, tone }: { value: string | null; tone: "before" | "after" }) {
  if (value === null) {
    return <span className={tone === "after" ? "text-danger" : "text-muted-foreground"}>{tone === "after" ? "Removed" : "Not there"}</span>;
  }
  return <span className="selectable break-words">{visibleText(value, 1000)}</span>;
}

/** The changed values, grouped by where the file keeps them. */
function DiffTable({ rows }: { rows: DiffRow[] }) {
  const sections = useMemo(() => {
    const grouped = new Map<string, DiffRow[]>();
    for (const row of rows) grouped.set(row.section, [...(grouped.get(row.section) ?? []), row]);
    return [...grouped.entries()];
  }, [rows]);
  return (
    <div className="space-y-3">
      {sections.map(([section, sectionRows]) => (
        <section key={section} className="space-y-1">
          <h3 className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{visibleText(section, 120)}</h3>
          <table className="relative w-full table-fixed text-sm">
            <thead className="sr-only">
              <tr>
                <th>Value</th>
                <th>Before</th>
                <th>After</th>
              </tr>
            </thead>
            <tbody className="divide-y">
              {sectionRows.map((row, index) => (
                <tr key={`${index}-${row.name}`} className="align-top">
                  <th scope="row" className="w-1/4 py-1 pr-3 text-left font-medium break-words">
                    {visibleText(row.name, 200)}
                  </th>
                  <td className="w-[36%] py-1 pr-2">
                    <Value value={row.before} tone="before" />
                  </td>
                  <td className="w-6 py-1 text-muted-foreground" aria-hidden="true">
                    <ArrowRight className="mt-0.5 size-3.5" />
                  </td>
                  <td className="py-1">
                    <Value value={row.after} tone="after" />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      ))}
    </div>
  );
}

interface ReviewDialogProps {
  /** What the change is called, and the file's name (from Rust: shown through visibleText()). */
  action: string;
  fileName: string;
  prepared: PreparedSave;
  destination: Destination;
  /** The original's other named data streams, once listed (only for a replacement). */
  otherStreams: NamedStream[] | null;
  committing: boolean;
  /** A save that failed and can be tried again. */
  error: { code: string | null; message: string } | null;
  onSave: (answers: OverwriteAnswers) => void;
  onCancel: () => void;
}

/**
 * The staged Before/After review (F3): what the prepared file changes, what the checks noted, and where it
 * will be saved. Saving commits exactly the file shown here; Cancel deletes it.
 */
export function ReviewDialog({ action, fileName, prepared, destination, otherStreams, committing, error, onSave, onCancel }: ReviewDialogProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [confirmed, setConfirmed] = useState(false);
  const [removeStreams, setRemoveStreams] = useState(false);
  const [allowReadonly, setAllowReadonly] = useState(false);
  const overwrite = destination === "overwrite";
  const readOnlyRefused = error?.code === "read_only_file";

  const latest = useRef({ committing, onCancel });
  useEffect(() => {
    latest.current = { committing, onCancel };
  });

  useEffect(() => {
    const element = dialog.current;
    if (!element) return;
    if (!element.open) element.showModal();
    // Enter right away saves a copy (or ticks nothing for a replacement): focus starts on the main control.
    element.querySelector<HTMLElement>("[data-initial-focus]")?.focus();
    // A second Escape with no click between closes a modal dialog whatever its cancel handler does. While
    // the file is being saved the dialog opens again; otherwise that Escape cancels, as the first one does.
    const closed = () => {
      if (latest.current.committing) element.showModal();
      else latest.current.onCancel();
    };
    element.addEventListener("close", closed);
    return () => {
      element.removeEventListener("close", closed);
      element.close();
    };
  }, []);

  const { diff } = prepared;
  const changed = diff.rows.length + diff.omitted;
  const canSave = !committing && (!overwrite || confirmed) && (!readOnlyRefused || allowReadonly);

  return (
    <dialog
      ref={dialog}
      aria-labelledby="review-title"
      className="m-auto flex max-h-[85vh] w-[min(56rem,92vw)] flex-col rounded-xl border bg-card p-0 text-card-foreground shadow-2xl backdrop:bg-black/60"
      onCancel={(event) => {
        // Escape cancels, except while the file is being saved.
        event.preventDefault();
        if (!committing) onCancel();
      }}
    >
      <header className="shrink-0 space-y-1 border-b px-5 py-4">
        <h2 id="review-title" className="text-base font-semibold">
          Review changes: {visibleText(action, 120)}
        </h2>
        <p className="truncate text-sm text-muted-foreground" title={visibleText(fileName)}>
          {visibleText(fileName, 300)}
        </p>
      </header>

      <div className="relative min-h-0 flex-1 space-y-4 overflow-y-auto px-5 py-4">
        <p className="text-sm">
          {changed === 0 ? "No value changes" : `${changed} ${changed === 1 ? "value changes" : "values change"}`}
          {diff.unchanged > 0 ? `; ${diff.unchanged} stay as they were` : ""}. The checked file is {formatBytes(prepared.preparedBytes)} (the
          original is {formatBytes(prepared.originalBytes)}).
        </p>
        {diff.rows.length > 0 ? <DiffTable rows={diff.rows} /> : null}
        {diff.omitted > 0 ? <p className="text-xs text-muted-foreground">{diff.omitted} more changed values are not listed.</p> : null}

        {prepared.notes.length > 0 ? (
          <section className="space-y-1 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" aria-label="What the checks found">
            <h3 className="font-medium">What the checks found</h3>
            <ul className="list-disc space-y-1 pl-5">
              {prepared.notes.map((note, index) => (
                <li key={index}>{visibleText(note, 1200)}</li>
              ))}
            </ul>
          </section>
        ) : null}

        <section className="space-y-2 text-sm" aria-label="Where it is saved">
          <p>{DESTINATION_TEXT[destination]}</p>
          {overwrite ? (
            <label className="flex items-start gap-2 rounded-md border border-danger/30 bg-danger/10 p-2">
              <input
                type="checkbox"
                className="mt-1"
                data-initial-focus
                checked={confirmed}
                disabled={committing}
                onChange={(event) => setConfirmed(event.target.checked)}
              />
              <span>I understand that the original file will be replaced and that this cannot be undone.</span>
            </label>
          ) : null}
          {overwrite && otherStreams && otherStreams.length > 0 ? (
            <label className="flex items-start gap-2 rounded-md border p-2">
              <input type="checkbox" className="mt-1" checked={removeStreams} disabled={committing} onChange={(event) => setRemoveStreams(event.target.checked)} />
              <span>
                Also remove the other hidden data Windows keeps with this file ({describeStreams(otherStreams)}). Programs can attach such
                data; MetaForge does not read or clean it, and replacing the original keeps it unless this is ticked. Windows&apos; mark
                that the file came from the internet is kept either way.
              </span>
            </label>
          ) : null}
          {overwrite && readOnlyRefused ? (
            <label className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/10 p-2">
              <input type="checkbox" className="mt-1" checked={allowReadonly} disabled={committing} onChange={(event) => setAllowReadonly(event.target.checked)} />
              <span>Replace the read-only original anyway (it stays read-only afterwards).</span>
            </label>
          ) : null}
        </section>

        {error ? (
          <p className="rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
            {visibleText(error.message, 600)}
          </p>
        ) : null}
      </div>

      <footer className="flex shrink-0 items-center justify-end gap-2 border-t px-5 py-3">
        <Button variant="ghost" onClick={onCancel} disabled={committing}>
          Cancel
        </Button>
        <Button
          data-initial-focus={overwrite ? undefined : true}
          onClick={() => onSave({ confirmedIrreversible: confirmed, allowReadonly, removeOtherStreams: removeStreams && (otherStreams?.length ?? 0) > 0 })}
          disabled={!canSave}
        >
          {committing ? <Loader2 className="animate-spin" /> : <Save />}
          {committing ? "Saving…" : overwrite ? "Replace the original" : destination === "saveAs" ? "Save as…" : "Save the copy"}
        </Button>
      </footer>
    </dialog>
  );
}
