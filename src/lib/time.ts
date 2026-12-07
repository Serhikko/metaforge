import type { TypedTime } from "@/types/ipc";

// Rust sends times as exact ISO text (TypedTime). They are shown as that text, never round-tripped through
// Date, which would drop digits below a millisecond and could shift a time without a zone.

const ISO = /^(-?\d{4,})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(\.\d+)?(Z|[+-]\d{2}:\d{2})?$/;

/** "2024-05-31 14:30:00 UTC", "2024-05-31 14:30:00 +02:00" or "2024-05-31 14:30:00 (no time zone)". */
export function formatTypedTime(time: TypedTime): string {
  const match = ISO.exec(time.iso);
  if (!match) return time.iso;
  const [, year, month, day, hour, minute, second, fraction = "", zone] = match;
  const base = `${year}-${month}-${day} ${hour}:${minute}:${second}${fraction}`;
  if (time.kind === "instant") return `${base} UTC`;
  if (time.kind === "withOffset" && zone) return `${base} ${zone}`;
  return `${base} (no time zone)`;
}

/**
 * The same moment in this computer's time zone, for an instant or a time with an offset ("31 May 2024,
 * 16:30:00"), as a hint beside the exact value; null for a time without a zone, which names no moment.
 */
export function localHint(time: TypedTime): string | null {
  if (time.kind === "local") return null;
  const match = ISO.exec(time.iso);
  if (!match) return null;
  const [, year = "", month, day, hour, minute, second, fraction = "", zone = "Z"] = match;
  if (year.length !== 4) return null;
  const millis = fraction.slice(0, 4).padEnd(4, "0");
  const date = new Date(`${year}-${month}-${day}T${hour}:${minute}:${second}${fraction ? millis : ""}${zone}`);
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "medium" });
}

/** A datetime-local input's value (seconds optional) as a time without a zone, which Rust reads as this computer's local time. */
export function localInputToTypedTime(value: string): TypedTime | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})(?::(\d{2}))?$/.exec(value);
  if (!match || Number(match[1]) < 1) return null;
  const [, year, month, day, hour, minute, second = "00"] = match;
  return { kind: "local", iso: `${year}-${month}-${day}T${hour}:${minute}:${second}` };
}
