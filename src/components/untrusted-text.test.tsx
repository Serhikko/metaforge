import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { TagTable } from "@/components/TagTable";
import { CoverageDrawer } from "@/components/inspector/CoverageDrawer";
import { TimestampsTab } from "@/components/inspector/TimestampsTab";
import { Sidebar } from "@/components/layout/Sidebar";
import { MediaOverview } from "@/components/media/MediaOverview";
import { OfficeOverview } from "@/components/office/OfficeOverview";
import { PdfReportView } from "@/components/pdf/PdfReportView";
import { FlowStatus } from "@/components/save/FlowStatus";
import { ReviewDialog } from "@/components/save/ReviewDialog";
import type {
  FileSummary,
  MediaReport,
  OfficeDate,
  OfficeReport,
  PdfReport,
  PreparedSave,
  TimestampReport,
  TypedTime,
} from "@/types/ipc";

// Every text a file carries is attacker-controlled (W2). Each component below is given that text where a file
// or Rust would put it, and its markup must hold it as text only: no element and no attribute of its own.
const PAYLOAD = `"><img src=x onerror="globalThis.pwned=1"><script>globalThis.pwned=1</script><a href="javascript:alert(1)">x</a>`;
const RLO = String.fromCodePoint(0x202e);
const VALUE = `${PAYLOAD}${RLO}fdp.exe`;
// How the payload's start reads once React has escaped it as text.
const ESCAPED = "&lt;img src=x onerror=";

const ACTIVE_ELEMENTS = new Set(["script", "img", "iframe", "object", "embed", "a", "link", "meta", "base", "form", "style", "image", "foreignobject"]);
const URL_ATTRIBUTES = new Set(["href", "src", "srcdoc", "action", "formaction", "xlink:href", "srcset", "poster", "data"]);

interface Element {
  name: string;
  attributes: string[];
}

/**
 * The start tags of server-rendered markup. React escapes "<", ">" and '"' inside text and attribute values,
 * so a start tag ends at the first ">" and a quoted value at the next '"'.
 */
function startTags(markup: string): Element[] {
  return [...markup.matchAll(/<([a-zA-Z][a-zA-Z0-9:-]*)([^>]*)>/g)].map((match) => ({
    name: (match[1] ?? "").toLowerCase(),
    attributes: [...(match[2] ?? "").matchAll(/([^\s=/]+)(?:="[^"]*")?/g)].map((attribute) => (attribute[1] ?? "").toLowerCase()),
  }));
}

function render(element: ReactElement): string {
  const markup = renderToStaticMarkup(element);
  for (const tag of startTags(markup)) {
    expect(ACTIVE_ELEMENTS.has(tag.name), `<${tag.name}> in the markup`).toBe(false);
    for (const attribute of tag.attributes) {
      expect(attribute.startsWith("on"), `${attribute} on <${tag.name}>`).toBe(false);
      expect(URL_ATTRIBUTES.has(attribute), `${attribute} on <${tag.name}>`).toBe(false);
    }
  }
  return markup;
}

const instant = (iso: string): TypedTime => ({ kind: "instant", iso });

const timestamps: TimestampReport = {
  internal: [
    { group: VALUE, tag: VALUE, kind: "created", producer: "exif", value: { kind: "local", iso: "2024-05-31T14:30:00" }, writable: true },
    { group: VALUE, tag: VALUE, kind: "other", producer: "unknown", value: { kind: "withOffset", iso: VALUE }, writable: false },
  ],
  archive: { entryCount: 3, min: instant("1980-01-01T00:00:00Z"), max: instant("2024-05-31T12:30:00Z"), allOffice1980: false },
  os: {
    created: instant("2024-05-31T12:30:00Z"),
    modified: instant("2024-05-31T12:30:00.1234567Z"),
    accessed: null,
    changed: instant("2024-05-31T12:30:00Z"),
    volumeFs: { other: VALUE },
    precisionLabel: VALUE,
    cloudSync: { provider: VALUE, evidence: "folderName" },
    cloudPlaceholder: true,
  },
  findings: [{ id: VALUE, severity: "anomaly", title: VALUE, explanation: VALUE }],
};

const file: FileSummary = { id: "0123456789abcdef0123456789abcdef", name: VALUE, location: VALUE, sizeBytes: 2048, modifiedUtc: "2024-05-31T12:30:00.1234567Z" };

const media: MediaReport = {
  fileType: VALUE,
  mimeType: VALUE,
  capability: { kind: "image", canEdit: true, canStrip: true, reason: VALUE },
  findings: [
    { kind: "location", count: 2, examples: [VALUE, VALUE] },
    { kind: "people", count: 1, examples: [VALUE] },
  ],
  fields: [
    { field: "title", values: [VALUE] },
    { field: "keywords", values: [VALUE, VALUE] },
  ],
  tags: [{ group: VALUE, location: VALUE, category: VALUE, document: VALUE, name: VALUE, description: VALUE, value: VALUE, number: VALUE, valueTruncated: true }],
  tagsTruncated: true,
  warnings: [VALUE],
  deepScan: false,
  timestamps,
};

const officeDate: OfficeDate = { raw: VALUE, precision: "second", typed: instant("2024-05-31T12:30:00Z") };

const office: OfficeReport = {
  kind: "docx",
  support: { mode: "inspectOnly", reason: VALUE },
  mainPart: VALUE,
  core: {
    title: VALUE,
    subject: VALUE,
    creator: VALUE,
    keywords: VALUE,
    description: VALUE,
    lastModifiedBy: VALUE,
    revision: 7,
    created: officeDate,
    modified: officeDate,
    lastPrinted: officeDate,
    category: VALUE,
    contentStatus: VALUE,
    identifier: VALUE,
    language: VALUE,
    version: VALUE,
  },
  app: { company: VALUE, manager: VALUE, totalTime: 12, application: VALUE, appVersion: VALUE, template: VALUE, hyperlinkBase: VALUE },
  custom: {
    properties: [
      { name: VALUE, value: VALUE, isSensitivityLabel: false },
      { name: VALUE, value: VALUE, isSensitivityLabel: true },
    ],
  },
  timestamps,
  trackedChanges: { revisionCount: 2, deletedTextCount: 1, parts: [VALUE] },
  findings: [
    { id: VALUE, severity: "high", action: "removable", location: VALUE, title: VALUE, explanation: VALUE },
    { id: `${VALUE}2`, severity: "low", action: "detectedOnly", location: VALUE, title: VALUE, explanation: VALUE },
  ],
  unknownRelationshipTypes: [VALUE],
  coverage: { format: "docx", removed: [VALUE], detectedOnly: [VALUE], notExamined: [VALUE] },
};

const pdf: PdfReport = {
  pdfVersion: VALUE,
  pageCount: 3,
  encrypted: false,
  needsRepair: true,
  info: [
    { key: VALUE, value: { kind: "text", text: VALUE, truncated: true } },
    { key: VALUE, value: { kind: "other", raw: VALUE } },
    { key: VALUE, value: { kind: "binary", bytes: 16 } },
  ],
  infoOmitted: 2,
  hasDocumentId: true,
  hasXmp: true,
  objectMetadataCount: 1,
  pieceInfoCount: 1,
  thumbnailCount: 1,
  producerInfoCount: 1,
  annotationAuthorCount: 1,
  formValueCount: 1,
  isSigned: true,
  hasEmbeddedFiles: true,
  hasJavascript: true,
  hasHiddenLayers: true,
  hasPdfaOutputIntent: true,
  unusedObjectCount: 4,
  infoShared: true,
  timestamps,
};

const prepared: PreparedSave = {
  token: "00112233445566778899aabbccddeeff",
  diff: {
    rows: [
      { section: VALUE, name: VALUE, before: VALUE, after: null },
      { section: VALUE, name: VALUE, before: null, after: VALUE },
      { section: VALUE, name: VALUE, before: VALUE, after: VALUE },
    ],
    omitted: 1,
    unchanged: 5,
  },
  notes: [VALUE],
  originalBytes: 4096,
  preparedBytes: 2048,
};

const ignore = () => undefined;

describe("untrusted text renders as text only", () => {
  it("in the tag table", () => {
    expect(render(<TagTable rows={media.tags} truncated />)).toContain(ESCAPED);
  });

  it("in the media overview", () => {
    expect(render(<MediaOverview report={media} onDeepScan={ignore} />)).toContain(ESCAPED);
  });

  it("in the Office overview", () => {
    expect(render(<OfficeOverview report={office} />)).toContain(ESCAPED);
  });

  it("in the PDF report", () => {
    expect(render(<PdfReportView report={pdf} />)).toContain(ESCAPED);
  });

  it("in the timestamps tab", () => {
    expect(render(<TimestampsTab
          file={file}
          report={timestamps}
          insideChange={VALUE}
          archiveChange={VALUE}
          busy={false}
          dates={{ message: null, starting: ignore, applied: ignore }}
        />)).toContain(ESCAPED);
  });

  it("in the file list", () => {
    const markup = render(
      <Sidebar
        files={[file]}
        routeOf={() => ({ state: "failed", code: null, message: VALUE })}
        risks={{ [file.id]: "high" }}
        selectedId={file.id}
        lockedId={null}
        busy={false}
        onSelect={ignore}
        onForget={ignore}
        onAdd={ignore}
      />,
    );
    expect(markup).toContain(ESCAPED);
    // The override is shown as a marker, never applied to the name.
    expect(markup).toContain("&lt;U+202E&gt;fdp.exe");
    expect(markup).not.toContain(RLO);
  });

  it("in the review dialog", () => {
    const markup = render(
      <ReviewDialog
        action={VALUE}
        fileName={VALUE}
        prepared={prepared}
        destination="overwrite"
        otherStreams={[{ name: VALUE, size: 12 }]}
        committing={false}
        error={{ code: "file_in_use", message: VALUE }}
        onSave={ignore}
        onCancel={ignore}
      />,
    );
    expect(markup).toContain(ESCAPED);
    expect(markup).not.toContain(RLO);
  });

  it("in a save's result and a refusal", () => {
    const saved = render(
      <FlowStatus
        flow={{
          phase: "saved",
          result: {
            outcome: { outputPath: VALUE, usedFallback: true, hardLinkCount: 2, carriedMarkOfTheWeb: true, carriedStreams: [VALUE], warnings: [VALUE] },
            file: null,
          },
        }}
        answerable={false}
        onAnswer={ignore}
        onDismiss={ignore}
      />,
    );
    expect(saved).toContain(ESCAPED);
    const refused = render(
      <FlowStatus flow={{ phase: "failed", code: "pdf_signed", message: VALUE, context: "" }} answerable onAnswer={ignore} onDismiss={ignore} />,
    );
    expect(refused).toContain(ESCAPED);
  });

  it("in the coverage drawer", () => {
    const markup = render(
      <CoverageDrawer
        coverage={{ title: VALUE, removed: office.coverage.removed, detectedOnly: office.coverage.detectedOnly, notExamined: office.coverage.notExamined }}
        onClose={ignore}
      />,
    );
    expect(markup).toContain(ESCAPED);
  });
});

describe("the review dialog", () => {
  const summary = (unchanged: number) =>
    renderToStaticMarkup(
      <ReviewDialog
        action="Strip metadata"
        fileName="report.pdf"
        prepared={{ ...prepared, diff: { rows: [], omitted: 0, unchanged }, notes: [] }}
        destination="copy"
        otherStreams={null}
        committing={false}
        error={null}
        onSave={ignore}
        onCancel={ignore}
      />,
    );

  it("says once that nothing changes, with one full stop", () => {
    expect(summary(0)).toContain("No value changes. The checked file is");
    expect(summary(3)).toContain("No value changes; 3 stay as they were. The checked file is");
  });

  it("starts on Save for a copy and on the confirmation for a replacement", () => {
    expect(summary(0)).toMatch(/<button[^>]*data-initial-focus="true"[^>]*>.*Save the copy/);
    const replacement = renderToStaticMarkup(
      <ReviewDialog
        action="Strip metadata"
        fileName="report.pdf"
        prepared={prepared}
        destination="overwrite"
        otherStreams={null}
        committing={false}
        error={null}
        onSave={ignore}
        onCancel={ignore}
      />,
    );
    expect(replacement).toMatch(/<input type="checkbox"[^>]*data-initial-focus/);
    expect(replacement).not.toMatch(/<button[^>]*data-initial-focus/);
  });
});

describe("the markup check itself", () => {
  it("notices an element or an event handler that was not escaped", () => {
    expect(startTags(`<div title="&lt;img onerror=x&gt;"><img src="x" onerror="y"></div>`)).toEqual([
      { name: "div", attributes: ["title"] },
      { name: "img", attributes: ["src", "onerror"] },
    ]);
  });
});
