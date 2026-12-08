import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import { OfficeActions } from "@/components/office/OfficeActions";
import { OfficeOverview } from "@/components/office/OfficeOverview";
import type { FileSummary, OfficeKind, OfficeReport, OfficeSupport, TimestampReport } from "@/types/ipc";

// What the Office panels say a change does must match what the engine does for the file shown, as the README's
// Coverage Matrix describes it.

const timestamps: TimestampReport = {
  internal: [
    { group: "Core properties", tag: "dcterms:created", kind: "created", producer: "word", value: { kind: "instant", iso: "2024-05-31T12:30:00Z" }, writable: true },
  ],
  archive: { entryCount: 3, min: { kind: "instant", iso: "2024-05-31T12:30:00Z" }, max: { kind: "instant", iso: "2024-05-31T12:30:00Z" }, allOffice1980: false },
  os: {
    created: { kind: "instant", iso: "2024-05-31T12:30:00Z" },
    modified: { kind: "instant", iso: "2024-05-31T12:30:00Z" },
    accessed: null,
    changed: null,
    volumeFs: "ntfs",
    precisionLabel: "100 ns",
    cloudSync: null,
    cloudPlaceholder: false,
  },
  findings: [],
};

const file: FileSummary = { id: "0123456789abcdef0123456789abcdef", name: "report.docx", location: "Documents", sizeBytes: 2048, modifiedUtc: "2024-05-31T12:30:00Z" };

function report(kind: OfficeKind, support: OfficeSupport): OfficeReport {
  return {
    kind,
    support,
    mainPart: "word/document.xml",
    core: null,
    app: null,
    custom: null,
    timestamps,
    trackedChanges: { revisionCount: 2, deletedTextCount: 0, parts: ["word/document.xml"] },
    findings: [{ id: "ooxml_excel_revision_ids", severity: "medium", action: "detectedOnly", location: "xl/workbook.xml", title: "Identifiers", explanation: "Reported." }],
    unknownRelationshipTypes: [],
    coverage: { format: kind, removed: [], detectedOnly: [], notExamined: [] },
  };
}

const supported: OfficeSupport = { mode: "supported" };
const inspectOnly: OfficeSupport = { mode: "inspectOnly", reason: "This Office file is digitally signed." };
const ignore = () => undefined;

/** The markup's text, with React's escaping undone for the quotes the texts use. */
function text(markup: string): string {
  return markup.replace(/<[^>]*>/g, "").replaceAll("&quot;", '"').replaceAll("&#x27;", "'");
}

describe("Corporate Clean's description", () => {
  const describeFor = (kind: OfficeKind) => text(renderToStaticMarkup(<OfficeActions report={report(kind, supported)} busy={false} onRequest={ignore} />));

  it("names Word's session and document identifiers, and says tracked changes stop it", () => {
    const words = describeFor("docx");
    expect(words).toContain("revision session and document identifiers");
    expect(words).toContain("Tracked changes stop the clean-up");
  });

  it("does not say tracked changes stop it for a workbook or a presentation, which it does not scan for them", () => {
    for (const kind of ["xlsx", "pptx"] as const) {
      const words = describeFor(kind);
      expect(words).not.toContain("Tracked changes");
      expect(words).not.toContain("revision session");
    }
    expect(describeFor("xlsx")).toContain("its document, sheet and window identifiers");
  });

  it("says every custom property stays when one is a sensitivity label", () => {
    for (const kind of ["docx", "xlsx", "pptx"] as const) {
      expect(describeFor(kind)).toContain("custom properties unless they include a sensitivity label (then all of them stay)");
    }
  });
});

describe("an Office file MetaForge only inspects", () => {
  it("is not offered a clean-up for its tracked changes", () => {
    const shown = text(renderToStaticMarkup(<OfficeOverview report={report("docx", inspectOnly)} />));
    expect(shown).toContain("Accept or reject them in Word.");
    expect(shown).not.toContain("clean-up");
    expect(shown).toContain("Reported only");
    const changeable = text(renderToStaticMarkup(<OfficeOverview report={report("docx", supported)} />));
    expect(changeable).toContain('Accept or reject them in Word, or let a clean-up keep them with "Author" as their author.');
  });

  it("is told that only the Windows dates can be changed, and not offered an archive clean-up", () => {
    const dates = { message: null, starting: ignore, applied: ignore };
    const shown = text(renderToStaticMarkup(<TimestampsTab file={file} report={timestamps} insideChange={null} officeChangeable={false} busy={false} dates={dates} />));
    expect(shown).toContain("MetaForge does not change these in this version: only the Created and Modified dates Windows keeps (below) can be changed.");
    expect(shown).not.toContain("Fresh Document");
    expect(shown).not.toContain("Corporate Clean");
    const changeable = text(
      renderToStaticMarkup(
        <TimestampsTab
          file={file}
          report={timestamps}
          insideChange="To change these, use Edit properties or Fresh Document on the Overview tab."
          officeChangeable
          busy={false}
          dates={dates}
        />,
      ),
    );
    expect(changeable).toContain("To change these, use Edit properties or Fresh Document on the Overview tab.");
    expect(changeable).toContain("Corporate Clean and Fresh Document store the entries as Office does");
  });
});

describe("a shared workbook's change history", () => {
  const withHistory = (support: OfficeSupport): OfficeReport => ({
    ...report("xlsx", support),
    trackedChanges: { revisionCount: 0, deletedTextCount: 0, parts: [] },
    findings: [
      { id: "ooxml_excel_change_history", severity: "high", action: "detectedOnly", location: "xl/revisions/revisionHeaders.xml", title: "History", explanation: "Reported." },
    ],
    unknownRelationshipTypes: ["urn:example:unknown"],
  });

  it("is said to stop Corporate Clean, only for a workbook that keeps one", () => {
    const words = text(renderToStaticMarkup(<OfficeActions report={withHistory(supported)} busy={false} onRequest={ignore} />));
    expect(words).toContain("This workbook's change history (legacy Track Changes) stops the clean-up: turn off change tracking in Excel first");
    const without = text(renderToStaticMarkup(<OfficeActions report={report("xlsx", supported)} busy={false} onRequest={ignore} />));
    expect(without).not.toContain("change history");
  });

  it("is explained on the Overview, naming the clean-ups it stops only when the file can be changed", () => {
    const changeable = text(renderToStaticMarkup(<OfficeOverview report={withHistory(supported)} />));
    expect(changeable).toContain("Turning off change tracking in Excel deletes it; until then, Corporate Clean, Fresh Document and the clean-ups of Edit properties stop.");
    const shown = text(renderToStaticMarkup(<OfficeOverview report={withHistory(inspectOnly)} />));
    expect(shown).toContain("Turning off change tracking in Excel deletes it.");
    expect(shown).not.toContain("Corporate Clean");
  });

  it("comes with parts MetaForge does not know, which are cleaned only when the file can be changed", () => {
    const changeable = text(renderToStaticMarkup(<OfficeOverview report={withHistory(supported)} />));
    expect(changeable).toContain("one that holds Word or Excel content is examined and cleaned like the file's other parts of that kind, and any other is not examined and stays unchanged.");
    const shown = text(renderToStaticMarkup(<OfficeOverview report={withHistory(inspectOnly)} />));
    expect(shown).toContain("one that holds Word or Excel content is examined like the file's other parts of that kind, and any other is not examined.");
    expect(shown).not.toContain("cleaned");
  });
});
