import { useId, useRef, type KeyboardEvent, type ReactNode } from "react";
import { cn } from "@/lib/utils";

export interface TabItem<T extends string> {
  value: T;
  label: string;
  /** A small count or mark after the label. */
  hint?: ReactNode;
}

interface TabsProps<T extends string> {
  label: string;
  items: TabItem<T>[];
  value: T;
  onChange: (value: T) => void;
  children: ReactNode;
}

/** Tabs with the WAI-ARIA keyboard pattern: arrow keys, Home and End move between tabs. */
export function Tabs<T extends string>({ label, items, value, onChange, children }: TabsProps<T>) {
  const id = useId();
  const buttons = useRef<(HTMLButtonElement | null)[]>([]);

  const move = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = items.findIndex((item) => item.value === value);
    const last = items.length - 1;
    const next =
      event.key === "ArrowRight" ? (index === last ? 0 : index + 1) : event.key === "ArrowLeft" ? (index === 0 ? last : index - 1) : event.key === "Home" ? 0 : event.key === "End" ? last : null;
    const target = next === null ? undefined : items[next];
    if (next === null || target === undefined) return;
    event.preventDefault();
    onChange(target.value);
    buttons.current[next]?.focus();
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div role="tablist" aria-label={label} className="flex shrink-0 gap-1 border-b px-4" onKeyDown={move}>
        {items.map((item, index) => {
          const selected = item.value === value;
          return (
            <button
              key={item.value}
              ref={(element) => {
                buttons.current[index] = element;
              }}
              type="button"
              role="tab"
              id={`${id}-tab-${item.value}`}
              aria-selected={selected}
              aria-controls={`${id}-panel`}
              tabIndex={selected ? 0 : -1}
              onClick={() => onChange(item.value)}
              className={cn(
                "-mb-px flex items-center gap-1.5 border-b-2 px-3 py-2 text-sm outline-none transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/50",
                selected ? "border-foreground font-medium text-foreground" : "border-transparent text-muted-foreground hover:text-foreground",
              )}
            >
              {item.label}
              {item.hint}
            </button>
          );
        })}
      </div>
      <div role="tabpanel" id={`${id}-panel`} aria-labelledby={`${id}-tab-${value}`} className="relative min-h-0 flex-1 overflow-y-auto">
        {children}
      </div>
    </div>
  );
}

interface SegmentedProps<T extends string> {
  label: string;
  items: { value: T; label: string }[];
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
}

/** A choice between a few options, shown as joined buttons (a radio group). */
export function Segmented<T extends string>({ label, items, value, onChange, disabled }: SegmentedProps<T>) {
  const name = useId();
  return (
    <div role="radiogroup" aria-label={label} className="inline-flex rounded-md border bg-muted p-0.5">
      {items.map((item) => (
        <label
          key={item.value}
          className={cn(
            "relative cursor-pointer rounded-[5px] px-3 py-1 text-sm transition-colors has-focus-visible:ring-[3px] has-focus-visible:ring-ring/50",
            item.value === value ? "bg-background font-medium shadow-xs" : "text-muted-foreground hover:text-foreground",
            disabled && "cursor-default opacity-50",
          )}
        >
          <input
            type="radio"
            name={name}
            className="sr-only"
            checked={item.value === value}
            disabled={disabled}
            onChange={() => onChange(item.value)}
          />
          {item.label}
        </label>
      ))}
    </div>
  );
}
