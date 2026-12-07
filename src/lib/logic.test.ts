import { describe, expect, it } from "vitest";
import { build, exifDate, parseExifDate, type FieldState } from "@/components/media/MediaEditForm";
import { withAnswer } from "@/components/office/answers";
import { saveChoice } from "@/components/save/destination";
import { routeFor, withRoute, type RouteState, type Routes } from "@/hooks/useRoutes";
import { errorCode, errorMessage } from "@/lib/ipc";
import { formatTypedTime, localInputToTypedTime } from "@/lib/time";
import type { FileSummary, MediaField } from "@/types/ipc";

describe("errorMessage and errorCode", () => {
  it("read an AppError from Rust", () => {
    const error = { code: "file_changed", message: "The file changed on disk." };
    expect(errorMessage(error)).toBe("The file changed on disk.");
    expect(errorCode(error)).toBe("file_changed");
  });

  it("show a plain string rejection as it is, with no code", () => {
    expect(errorMessage("Command not allowed")).toBe("Command not allowed");
    expect(errorCode("Command not allowed")).toBeNull();
  });

  it("show a general sentence for anything else", () => {
    for (const error of [undefined, null, 42, new Error("internal detail"), { code: 1, message: "x" }]) {
      expect(errorMessage(error)).toBe("Something went wrong. Please try again.");
      expect(errorCode(error)).toBeNull();
    }
  });
});

describe("formatTypedTime", () => {
  it("names the zone of each kind of time", () => {
    expect(formatTypedTime({ kind: "instant", iso: "2024-05-31T12:30:00Z" })).toBe("2024-05-31 12:30:00 UTC");
    expect(formatTypedTime({ kind: "withOffset", iso: "2024-05-31T14:30:00+02:00" })).toBe("2024-05-31 14:30:00 +02:00");
    expect(formatTypedTime({ kind: "local", iso: "2024-05-31T14:30:00" })).toBe("2024-05-31 14:30:00 (no time zone)");
  });

  it("keeps every digit of a fraction, which Date would cut to milliseconds", () => {
    expect(formatTypedTime({ kind: "instant", iso: "2024-05-31T12:30:00.1234567Z" })).toBe("2024-05-31 12:30:00.1234567 UTC");
  });

  it("shows text it does not recognise as it is", () => {
    expect(formatTypedTime({ kind: "instant", iso: "not a date" })).toBe("not a date");
  });
});

describe("localInputToTypedTime", () => {
  it("turns a datetime-local value into a time without a zone, adding seconds when missing", () => {
    expect(localInputToTypedTime("2024-05-31T14:30")).toEqual({ kind: "local", iso: "2024-05-31T14:30:00" });
    expect(localInputToTypedTime("2024-05-31T14:30:15")).toEqual({ kind: "local", iso: "2024-05-31T14:30:15" });
  });

  it("refuses an incomplete value and year 0", () => {
    expect(localInputToTypedTime("")).toBeNull();
    expect(localInputToTypedTime("2024-05-31")).toBeNull();
    expect(localInputToTypedTime("0000-01-01T00:00")).toBeNull();
  });
});

describe("saveChoice", () => {
  const answers = { confirmedIrreversible: true, allowReadonly: false, removeOtherStreams: true };

  it("sends the answers only with a replacement of the original", () => {
    expect(saveChoice("copy", answers)).toEqual({ mode: "copy" });
    expect(saveChoice("saveAs", answers)).toEqual({ mode: "saveAs" });
    expect(saveChoice("overwrite", answers)).toEqual({ mode: "overwrite", ...answers });
  });
});

describe("the media date", () => {
  it("reads ExifTool's date with and without a zone", () => {
    expect(parseExifDate("2024:05:31 14:30:00")).toEqual({ local: "2024-05-31T14:30:00", zone: { zone: "none", offset: "" } });
    expect(parseExifDate("2024:05:31 14:30:00Z")).toEqual({ local: "2024-05-31T14:30:00", zone: { zone: "utc", offset: "" } });
    expect(parseExifDate("2024:05:31 14:30:00-05:30")).toEqual({ local: "2024-05-31T14:30:00", zone: { zone: "offset", offset: "-05:30" } });
    expect(parseExifDate("31/05/2024")).toBeNull();
  });

  it("writes the date as Rust takes it", () => {
    expect(exifDate("2024-05-31T14:30", { zone: "none", offset: "" })).toBe("2024:05:31 14:30:00");
    expect(exifDate("2024-05-31T14:30:05", { zone: "utc", offset: "" })).toBe("2024:05:31 14:30:05Z");
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "+02:00" })).toBe("2024:05:31 14:30:00+02:00");
  });

  it("allows offsets up to 14 hours, with minutes only below that, as Rust does", () => {
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "+14:00" })).toBe("2024:05:31 14:30:00+14:00");
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "-13:45" })).toBe("2024:05:31 14:30:00-13:45");
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "+14:30" })).toBeNull();
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "+15:00" })).toBeNull();
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "+02:60" })).toBeNull();
    expect(exifDate("2024-05-31T14:30", { zone: "offset", offset: "2:00" })).toBeNull();
  });

  it("refuses an incomplete date and year 0", () => {
    expect(exifDate("", { zone: "none", offset: "" })).toBeNull();
    expect(exifDate("0000-01-01T00:00", { zone: "none", offset: "" })).toBeNull();
  });
});

describe("the media edit request", () => {
  const leave = (value = ""): FieldState => ({ op: "leave", value });
  const fields = (changes: Partial<Record<MediaField, FieldState>>): Record<MediaField, FieldState> => ({
    title: leave(),
    description: leave(),
    creator: leave(),
    copyright: leave(),
    keywords: leave(),
    dateTaken: leave(),
    ...changes,
  });
  const noZone = { zone: "none" as const, offset: "" };

  it("is empty while every field is kept", () => {
    expect(build(fields({}), noZone)).toEqual({ request: null, problems: [] });
  });

  it("sets, lists and removes fields", () => {
    const built = build(
      fields({
        title: { op: "set", value: "Holiday\nDay one" },
        keywords: { op: "set", value: " beach \n\n sea " },
        creator: { op: "clear", value: "Someone" },
        dateTaken: { op: "set", value: "2024-05-31T14:30" },
      }),
      noZone,
    );
    expect(built.problems).toEqual([]);
    expect(built.request).toEqual({
      changes: [
        { action: "set", field: "title", value: "Holiday\nDay one" },
        { action: "clear", field: "creator" },
        { action: "setList", field: "keywords", values: ["beach", "sea"] },
        { action: "set", field: "dateTaken", value: "2024:05:31 14:30:00" },
      ],
    });
  });

  it("refuses what Rust would refuse", () => {
    const cases: [Partial<Record<MediaField, FieldState>>, string][] = [
      [{ title: { op: "set", value: "" } }, "Title is empty. To remove it, choose Remove."],
      [{ title: { op: "set", value: "x".repeat(2001) } }, "Title may have at most 2,000 characters."],
      [{ copyright: { op: "set", value: "One\nTwo" } }, "Copyright notice must be on one line."],
      [{ copyright: { op: "set", value: "Mine " } }, "A copyright notice cannot end with a space."],
      [{ description: { op: "set", value: `a${String.fromCodePoint(0x1b)}b` } }, "Description holds a control character."],
      [{ keywords: { op: "set", value: "\n \n" } }, "Give at least one keyword, one per line. To remove them all, choose Remove."],
      [{ keywords: { op: "set", value: Array.from({ length: 101 }, (_, index) => `k${index}`).join("\n") } }, "A file can be given at most 100 keywords here."],
      [{ keywords: { op: "set", value: "k".repeat(257) } }, "Each keyword may have at most 256 characters."],
      [{ dateTaken: { op: "set", value: "2024-05-31" } }, "Choose a full date and time taken (and a time zone like +02:00, if you give one)."],
    ];
    for (const [changes, problem] of cases) {
      const built = build(fields(changes), noZone);
      expect(built.request).toBeNull();
      expect(built.problems).toContain(problem);
    }
  });

  it("counts characters, not UTF-16 units", () => {
    const emoji = String.fromCodePoint(0x1f642);
    expect(build(fields({ title: { op: "set", value: emoji.repeat(2000) } }), noZone).problems).toEqual([]);
  });
});

describe("the answer to tracked changes", () => {
  it("reaches every Office preset that can be refused for them", () => {
    expect(withAnswer({ preset: "corporateClean", anonymiseTrackedChanges: false }, true)).toEqual({
      preset: "corporateClean",
      anonymiseTrackedChanges: true,
    });
    expect(
      withAnswer({ preset: "freshDocument", clearAuthors: true, removeRsidsAndDocIds: true, anonymiseTrackedChanges: false }, true),
    ).toEqual({ preset: "freshDocument", clearAuthors: true, removeRsidsAndDocIds: true, anonymiseTrackedChanges: true });
    const fresh = { preset: "freshDocument", clearAuthors: false, removeRsidsAndDocIds: true, anonymiseTrackedChanges: false } as const;
    expect(withAnswer(fresh, false)).toBe(fresh);
  });
});

describe("the route a file is shown with", () => {
  const file: FileSummary = { id: "a1", name: "report.pdf", location: "D:/docs", sizeBytes: 10, modifiedUtc: "2026-01-01T00:00:00.0000000Z" };
  const replaced: FileSummary = { ...file, sizeBytes: 8, modifiedUtc: "2026-01-02T00:00:00.0000000Z" };
  const pdf: RouteState = { state: "done", route: { engine: "pdf" } };
  const busy: RouteState = { state: "failed", code: "file_in_use", message: "Another program is using the file." };
  const none: Routes = { byKey: {}, lastDone: {} };

  it("stays the last one while a replaced file is identified again, and if that fails", () => {
    let routes = withRoute(none, file, pdf, true);
    routes = withRoute(routes, replaced, { state: "loading" }, true);
    expect(routeFor(routes, replaced)).toEqual(pdf);
    routes = withRoute(routes, replaced, busy, true);
    expect(routeFor(routes, replaced)).toEqual(pdf);
  });

  it("shows a failure as it is after Try again, or for a file never identified", () => {
    let routes = withRoute(withRoute(none, file, pdf, true), replaced, busy, true);
    routes = withRoute(routes, replaced, { state: "loading" }, false);
    expect(routeFor(routes, replaced)).toEqual({ state: "loading" });
    routes = withRoute(routes, replaced, busy, false);
    expect(routeFor(routes, replaced)).toEqual(busy);
    expect(routeFor(withRoute(none, file, busy, true), file)).toEqual(busy);
  });
});
