import { useDeferredValue, useMemo, useState, type UIEvent } from "react";
import { Search } from "lucide-react";
import { cn } from "@/lib/utils";
import { hasHiddenCharacters, visibleText } from "@/lib/visible-text";
import type { TagRow } from "@/types/ipc";

/** Height of one row, in pixels: rows are drawn only where the list is scrolled to (W2). */
const ROW_HEIGHT = 32;
/** Height of the list, in pixels. */
const VIEW_HEIGHT = 448;
/** Rows drawn above and below the visible ones, so scrolling does not show gaps. */
const OVERSCAN = 8;
/** Characters of a value shown in its row; the whole value (up to what Rust sent) is shown when selected. */
const ROW_VALUE_CHARS = 200;

interface TagTableProps {
  rows: TagRow[];
  /** More tags were read than Rust lists. */
  truncated: boolean;
}

/** What the search looks at: every text of the row, in lower case. */
function haystack(row: TagRow): string {
  return `${row.group}\u0000${row.location}\u0000${row.name}\u0000${row.description}\u0000${row.value}\u0000${row.document}`.toLowerCase();
}

/**
 * Every tag ExifTool read, read-only (E2): searchable, drawn a screenful at a time, every text through
 * visibleText(). Selecting a row shows its whole value below the list.
 */
export function TagTable({ rows, truncated }: TagTableProps) {
  const [query, setQuery] = useState("");
  const deferredQuery = useDeferredValue(query);
  const [scrollTop, setScrollTop] = useState(0);
  const [selected, setSelected] = useState<number | null>(null);
  const index = useMemo(() => rows.map(haystack), [rows]);
  const matches = useMemo(() => {
    const needle = deferredQuery.trim().toLowerCase();
    if (needle === "") return rows.map((_, position) => position);
    const found: number[] = [];
    index.forEach((text, position) => {
      if (text.includes(needle)) found.push(position);
    });
    return found;
  }, [rows, index, deferredQuery]);

  const first = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const last = Math.min(matches.length, Math.ceil((scrollTop + VIEW_HEIGHT) / ROW_HEIGHT) + OVERSCAN);
  const shown = matches.slice(first, last);
  const selectedRow = selected === null ? null : (rows[selected] ?? null);

  const onScroll = (event: UIEvent<HTMLDivElement>) => setScrollTop(event.currentTarget.scrollTop);

  return (
    <div className="space-y-2">
      <div className="flex items-center gap-2">
        <label className="flex min-w-0 flex-1 items-center gap-2 rounded-md border px-2 py-1 text-sm">
          <Search className="size-4 shrink-0 text-muted-foreground" />
          <input
            type="search"
            className="min-w-0 flex-1 bg-transparent outline-none"
            placeholder="Search tags and values"
            value={query}
            onChange={(event) => {
              setQuery(event.target.value);
              setScrollTop(0);
            }}
            aria-label="Search tags and values"
          />
        </label>
        <p className="shrink-0 text-xs text-muted-foreground" role="status">
          {matches.length === rows.length ? `${rows.length} tags` : `${matches.length} of ${rows.length} tags`}
        </p>
      </div>
      {truncated ? (
        <p className="text-xs text-muted-foreground">More than {rows.length.toLocaleString()} tags were read; the rest are not listed.</p>
      ) : null}

      <div
        className="relative overflow-y-auto rounded-md border font-mono text-xs"
        style={{ height: Math.min(VIEW_HEIGHT, Math.max(matches.length, 1) * ROW_HEIGHT) }}
        onScroll={onScroll}
        role="table"
        aria-label="All tags"
        aria-rowcount={matches.length}
      >
        <div style={{ height: matches.length * ROW_HEIGHT, position: "relative" }}>
          {shown.map((position, offset) => {
            const row = rows[position];
            if (!row) return null;
            const place = row.document && row.document !== "Main" ? `${row.location} · ${row.document}` : row.location;
            return (
              <button
                type="button"
                key={position}
                role="row"
                aria-rowindex={first + offset + 1}
                aria-selected={selected === position}
                className={cn(
                  "absolute inset-x-0 grid grid-cols-[minmax(0,10rem)_minmax(0,14rem)_minmax(0,1fr)] items-center gap-3 border-b px-2 text-left hover:bg-muted/60",
                  selected === position && "bg-muted",
                )}
                style={{ top: (first + offset) * ROW_HEIGHT, height: ROW_HEIGHT }}
                onClick={() => setSelected((current) => (current === position ? null : position))}
              >
                <span role="cell" className="truncate text-muted-foreground" title={visibleText(place, 200)}>
                  {visibleText(place, 80)}
                </span>
                <span role="cell" className="truncate" title={visibleText(row.description || row.name, 200)}>
                  {visibleText(row.description || row.name, 80)}
                </span>
                <span role="cell" className={cn("truncate", hasHiddenCharacters(row.value) && "text-warning")}>
                  {visibleText(row.value, ROW_VALUE_CHARS)}
                </span>
              </button>
            );
          })}
        </div>
      </div>

      {selectedRow ? (
        <div className="space-y-1 rounded-md border bg-muted/40 p-3 text-sm" aria-live="polite">
          <p className="font-medium">
            {visibleText(selectedRow.description || selectedRow.name, 200)}{" "}
            <span className="font-mono text-xs text-muted-foreground">
              {visibleText(`${selectedRow.group}:${selectedRow.location}:${selectedRow.name}`, 300)}
              {selectedRow.document && selectedRow.document !== "Main" ? ` (${visibleText(selectedRow.document, 40)})` : ""}
            </span>
          </p>
          <p className="selectable whitespace-pre-wrap break-all font-mono text-xs">{visibleText(selectedRow.value, 4096)}</p>
          {selectedRow.number !== null ? (
            <p className="font-mono text-xs text-muted-foreground">Stored as {visibleText(selectedRow.number, 200)}</p>
          ) : null}
          {selectedRow.valueTruncated ? (
            <p className="text-xs text-muted-foreground">This value is longer than 2,000 characters; only its start is shown.</p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
