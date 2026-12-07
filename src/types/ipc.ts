// Mirrors of the Rust IPC DTOs (src-tauri/src/registry.rs, commands.rs, engines/exiftool, engines/pdf,
// engines/media).
// Keep field names in sync with the serde `rename_all = "camelCase"` attributes on the Rust side.

/** Opaque 128-bit file handle minted by Rust. The frontend never sends file paths. */
export type FileId = string;

export interface FileSummary {
  id: FileId;
  /** File name for display only. May contain control or bidi characters: render via visibleText(). */
  name: string;
  /** Parent folder for display only. */
  location: string;
  sizeBytes: number;
  /** ISO 8601 UTC with 100 ns precision, formatted in Rust. Never round-trip it through Date. */
  modifiedUtc: string;
}

export interface RejectedFile {
  name: string;
  reason: string;
}

export interface AddFilesResult {
  added: FileSummary[];
  alreadyPresent: FileSummary[];
  /** Already listed, but edited or moved since: the summary reflects the file as it is now. */
  refreshed: FileSummary[];
  rejected: RejectedFile[];
}

export type FileCheckStatus = "unchanged" | "changed" | "replaced" | "missing";

export type ExifToolStatus =
  | { state: "checking" }
  | {
      state: "ready";
      version: string;
      /** Something about this computer that can change how ExifTool runs, as a sentence for the user. */
      warning?: string;
    }
  | { state: "missing" }
  | { state: "failed"; reason: string };

export interface DragState {
  active: boolean;
}

/** Settings MetaForge keeps between launches (the webview itself forgets everything). */
export interface Preferences {
  theme: "dark" | "light";
}

/** Shape of every error a command rejects with (AppError in src-tauri/src/error.rs). */
export interface AppErrorPayload {
  code: string;
  message: string;
}

// PDF engine (src-tauri/src/engines/pdf/mod.rs, edit.rs; src-tauri/src/safety/replace.rs).

/** One `/Info` value. Text may contain control or bidi characters: render via visibleText(). */
export type InfoValue =
  | { kind: "text"; text: string; truncated: boolean }
  | { kind: "binary"; bytes: number }
  | { kind: "other"; raw: string };

export interface InfoEntry {
  /** The entry's name without the leading slash, e.g. "Author". */
  key: string;
  value: InfoValue;
}

/** What a PDF carries (PdfReport). */
export interface PdfReport {
  pdfVersion: string;
  pageCount: number;
  encrypted: boolean;
  /** qpdf had to repair part of the file while reading it: shown, but not saved. */
  needsRepair: boolean;
  info: InfoEntry[];
  infoOmitted: number;
  hasDocumentId: boolean;
  hasXmp: boolean;
  objectMetadataCount: number;
  pieceInfoCount: number;
  thumbnailCount: number;
  /** Places where the programs that made the file keep details of included files, merged documents or layers. */
  producerInfoCount: number;
  annotationAuthorCount: number;
  formValueCount: number;
  isSigned: boolean;
  hasEmbeddedFiles: boolean;
  hasJavascript: boolean;
  hasHiddenLayers: boolean;
  hasPdfaOutputIntent: boolean;
  unusedObjectCount: number;
  /**
   * The document information is stored in a place another part of the file also uses (such as a form's
   * settings) and holds nothing but values: Strip asks whether to empty it (SharedInfo).
   */
  infoShared: boolean;
  /** The PDF's own dates and the file system's, read before the content was. */
  timestamps: TimestampReport;
}

/** A timestamp as Rust's TypedTime sends and accepts it; `kind` must match the form of `iso`. */
export interface TypedTime {
  kind: "instant" | "local" | "withOffset";
  iso: string;
}

/** One field of an edit: leave it, clear it, or set it (FieldEdit). */
export type FieldEdit<T> = { op: "leave" } | { op: "clear" } | { op: "set"; value: T };

/**
 * What Strip does with document information that another part of the file also uses: remove only the
 * information and keep the rest ("keepOtherUse"), or empty it, so that part may stop working ("emptyAll").
 */
export type SharedInfo = "keepOtherUse" | "emptyAll";

/** Strip's options (PdfStripRequest). */
export interface PdfStripRequest {
  /** Keep comments, with "Author" as each one's author and without their dates. */
  anonymiseCommentAuthors: boolean;
  /** Must be true to strip a signed PDF: the copy's signature will no longer be valid. */
  allowBreakingSignature: boolean;
  sharedInfo: SharedInfo;
}

/** Edit's request. Setting a text field to "" clears it. */
export interface PdfEditRequest {
  title: FieldEdit<string>;
  author: FieldEdit<string>;
  subject: FieldEdit<string>;
  keywords: FieldEdit<string>;
  creator: FieldEdit<string>;
  producer: FieldEdit<string>;
  created: FieldEdit<TypedTime>;
  modified: FieldEdit<TypedTime>;
  /** Removes every other document information entry (except /Trapped). */
  removeOtherEntries: boolean;
  /** Also replaces the first /ID string, which otherwise links the copy to the original. */
  newDocumentId: boolean;
  /** Must be true to edit a signed PDF: the copy's signature will no longer be valid. */
  allowBreakingSignature: boolean;
}

/**
 * Where a save goes. A copy is written beside the original; "saveAs" makes Rust open the native Save As
 * dialog (the path never passes through the webview); "overwrite" replaces the original and cannot be
 * undone, so it must be confirmed.
 */
export type SaveChoice =
  | { mode: "copy" }
  | { mode: "saveAs" }
  | {
      mode: "overwrite";
      confirmedIrreversible: boolean;
      allowReadonly: boolean;
      /** Also remove the named data streams the original carried, other than Windows' download mark. */
      removeOtherStreams: boolean;
    };

/** A named data stream a file carries besides its content (AlternateStream). The name may hold any character: render it via visibleText(). */
export interface NamedStream {
  name: string;
  size: number;
}

/** A finished save (ReplaceOutcome). `warnings` are sentences for the user: render via visibleText(). */
export interface SaveOutcome {
  /** Where the saved file is, for display only. */
  outputPath: string;
  usedFallback: boolean;
  hardLinkCount: number;
  carriedMarkOfTheWeb: boolean;
  carriedStreams: string[];
  warnings: string[];
}

/** What strip_pdf, edit_pdf, strip_media and edit_media return; they return null when the Save As dialog was cancelled. */
export interface SaveResult {
  outcome: SaveOutcome;
  /** The file's entry as it is now, after a save that replaced the original; null after a copy. */
  file: FileSummary | null;
}

// Media engine (src-tauri/src/engines/media/mod.rs, report.rs; engines/exiftool/capability.rs, catalog.rs).
// Every text below comes from the file or from ExifTool and may contain control or bidi characters:
// render it via visibleText().

export type MediaKind = "image" | "video" | "audio" | "other";

/** What MetaForge can do with one media file (Capability). */
export interface MediaCapability {
  kind: MediaKind;
  /** Change the fields below (images only). */
  canEdit: boolean;
  /** Remove metadata: everything an image can lose, or a video's container tags. */
  canStrip: boolean;
  /** Why the file can only be inspected, when it can; a sentence for the user. */
  reason: string | null;
}

/** What a file reveals, by kind. */
export type FindingKind =
  | "location"
  | "people"
  | "device"
  | "makerNotes"
  | "dates"
  | "previews"
  | "descriptions"
  | "history";

export interface Finding {
  kind: FindingKind;
  count: number;
  /** Descriptions of a few of the tags. */
  examples: string[];
}

/** The fields a person can change in an image (MediaField). */
export type MediaField = "title" | "description" | "creator" | "copyright" | "keywords" | "dateTaken";

/** A field's current value (FieldValue). */
export interface FieldValue {
  field: MediaField;
  /** One value for most fields, any number of keywords; empty when the file has none. */
  values: string[];
}

/** One tag, as the read-only table shows it (TagRow). */
export interface TagRow {
  /** The kind of metadata (EXIF, XMP, QuickTime...). */
  group: string;
  /** Where in the file (IFD0, XMP-dc...). */
  location: string;
  /** ExifTool's category (Camera, Location, Time...). */
  category: string;
  /** "Main" for the file itself, "Doc1"... for an embedded document or a sample of timed metadata. */
  document: string;
  name: string;
  description: string;
  value: string;
  /** The number behind the value, when ExifTool gives one that differs. */
  number: string | null;
  /** The value was longer than 2000 characters and is cut there. */
  valueTruncated: boolean;
}

/** What a media file carries (MediaReport). */
export interface MediaReport {
  /** ExifTool's name for the type ("JPEG", "MP4"...), or "" when it did not recognise the file. */
  fileType: string;
  mimeType: string;
  capability: MediaCapability;
  findings: Finding[];
  /** The fields a person can change, with their current values (images that can be edited only). */
  fields: FieldValue[];
  tags: TagRow[];
  /** More than 20,000 tags were read; the rest are not listed. */
  tagsTruncated: boolean;
  /** ExifTool's warnings about the file. */
  warnings: string[];
  /** Embedded and timed metadata was read. */
  deepScan: boolean;
  /** The file's own dates and the file system's, read before the content was. */
  timestamps: TimestampReport;
}

/** Strip's options for a media file (MediaStripRequest). */
export interface MediaStripRequest {
  /** Also remove an image's colour profile. Without it, colours can look different. */
  removeColourProfile: boolean;
}

/**
 * One change to a field (FieldChange). "setList" is for keywords and gives them exactly these values, in
 * this order. A date taken looks like "2024:05:31 14:30:00", optionally followed by "Z" or an offset such
 * as "+02:00".
 */
export type FieldChange =
  | { action: "set"; field: MediaField; value: string }
  | { action: "setList"; field: MediaField; values: string[] }
  | { action: "clear"; field: MediaField };

/** An Edit of a media file: each field at most once (MediaEditRequest). */
export interface MediaEditRequest {
  changes: FieldChange[];
}

// Which engine reads a file (src-tauri/src/router.rs): decided by the file's content, never its name.

export type OfficeKind =
  | "docx"
  | "xlsx"
  | "pptx"
  | "macroEnabledDoc"
  | "macroEnabledSheet"
  | "macroEnabledDeck"
  | "template"
  | "binaryWorkbook"
  | "strictOoxml"
  | "unknownOoxml";

/** Whether an Office file can be changed, or only inspected (and why: a sentence for the user). */
export type OfficeSupport = { mode: "supported" } | { mode: "inspectOnly"; reason: string };

export type Ole2Kind = "encryptedOoxml" | "rightsManaged" | "legacyDoc" | "legacyXls" | "legacyPpt" | "otherOle2";

/** What identify_file found (RouteDecision). "mediaOrOther" files are read by ExifTool, which tells which they are. */
export type RouteDecision =
  | { engine: "ooxml"; kind: OfficeKind; support: OfficeSupport }
  | { engine: "unsupportedOle2"; kind: Ole2Kind; reason: string }
  | { engine: "pdf" }
  | { engine: "mediaOrOther" };

// Timestamps (src-tauri/src/engines/timestamps/rules.rs, precision.rs).

export type TimestampKind = "created" | "modified" | "lastPrinted" | "digitized" | "metadataModified" | "other";

export type TimestampProducer =
  | "word"
  | "excel"
  | "powerPoint"
  | "pdf"
  | "zipArchive"
  | "exif"
  | "quickTime"
  | "ntfs"
  | "reFs"
  | "fat32"
  | "exFat"
  | "unknown";

/** One date inside the file (layer 1). `group` and `tag` come from the file's format: render via visibleText(). */
export interface InternalTimestamp {
  group: string;
  tag: string;
  kind: TimestampKind;
  producer: TimestampProducer;
  value: TypedTime;
  writable: boolean;
}

/** The dates of the entries of an Office file's ZIP archive (layer 2). */
export interface ArchiveTimestamps {
  entryCount: number;
  min: TypedTime | null;
  max: TypedTime | null;
  /** Every entry is dated 1980-01-01 00:00:00, as Microsoft 365 writes them. */
  allOffice1980: boolean;
}

export type CloudEvidence = "syncRoot" | "fileAttributes" | "volumeLabel" | "folderName";

export type VolumeFs = "ntfs" | "refs" | "fat32" | "exfat" | "unknown" | { other: string };

/** The file system's dates (layer 3). A date the file system does not keep is null. */
export interface OsTimestamps {
  created: TypedTime | null;
  modified: TypedTime | null;
  accessed: TypedTime | null;
  changed: TypedTime | null;
  volumeFs: VolumeFs;
  precisionLabel: string;
  cloudSync: { provider: string; evidence: CloudEvidence } | null;
  cloudPlaceholder: boolean;
}

export type TimestampSeverity = "info" | "notable" | "anomaly";

export interface TimestampFinding {
  id: string;
  severity: TimestampSeverity;
  title: string;
  explanation: string;
}

/** A file's dates in all three layers, with what they say (TimestampReport). */
export interface TimestampReport {
  internal: InternalTimestamp[];
  archive: ArchiveTimestamps | null;
  os: OsTimestamps;
  findings: TimestampFinding[];
}

/** What set_os_timestamps stored, read back from the file (AppliedOsTimestamps). */
export interface AppliedOsTimestamps {
  created: TypedTime | null;
  modified: TypedTime | null;
  /** Sentences for the user: render via visibleText(). */
  notes: string[];
}

// Office engine (src-tauri/src/engines/ooxml/mod.rs, detect.rs, props.rs, w3cdtf.rs).

export interface OfficeDate {
  /** As written in the file. */
  raw: string;
  precision: "dateOnly" | "minute" | "second" | "subsecond";
  typed: TypedTime;
}

/** docProps/core.xml. Every text comes from the file: render via visibleText(). */
export interface CoreProperties {
  title: string | null;
  subject: string | null;
  creator: string | null;
  keywords: string | null;
  description: string | null;
  lastModifiedBy: string | null;
  revision: number | null;
  created: OfficeDate | null;
  modified: OfficeDate | null;
  lastPrinted: OfficeDate | null;
  category: string | null;
  contentStatus: string | null;
  identifier: string | null;
  language: string | null;
  version: string | null;
}

/** docProps/app.xml. */
export interface AppProperties {
  company: string | null;
  manager: string | null;
  totalTime: number | null;
  application: string | null;
  appVersion: string | null;
  template: string | null;
  hyperlinkBase: string | null;
}

export interface CustomProperty {
  name: string;
  value: string;
  /** A sensitivity label (MSIP_Label_*), which MetaForge never removes on its own. */
  isSensitivityLabel: boolean;
}

export type PrivacySeverity = "low" | "medium" | "high";

export interface OfficeFinding {
  id: string;
  severity: PrivacySeverity;
  /** "removable": a clean-up can remove it; "detectedOnly": MetaForge only reports it. */
  action: "removable" | "detectedOnly";
  location: string;
  title: string;
  explanation: string;
}

export interface TrackedChanges {
  revisionCount: number;
  deletedTextCount: number;
  parts: string[];
}

/** What MetaForge removes, only detects, and does not examine in this kind of file. */
export interface CoverageMatrix {
  format: OfficeKind;
  removed: string[];
  detectedOnly: string[];
  notExamined: string[];
}

/** What an Office file carries (OoxmlInspectReport). */
export interface OfficeReport {
  kind: OfficeKind;
  support: OfficeSupport;
  mainPart: string;
  core: CoreProperties | null;
  app: AppProperties | null;
  custom: { properties: CustomProperty[] } | null;
  timestamps: TimestampReport;
  trackedChanges: TrackedChanges;
  findings: OfficeFinding[];
  unknownRelationshipTypes: string[];
  coverage: CoverageMatrix;
}

/** A custom Office edit. Dates are written as the file's own program writes them (Word: to the minute). */
export interface OfficeEdit {
  title: FieldEdit<string>;
  subject: FieldEdit<string>;
  creator: FieldEdit<string>;
  keywords: FieldEdit<string>;
  description: FieldEdit<string>;
  lastModifiedBy: FieldEdit<string>;
  company: FieldEdit<string>;
  manager: FieldEdit<string>;
  created: FieldEdit<TypedTime>;
  modified: FieldEdit<TypedTime>;
  removeCommentsAndAuthors: boolean;
  removeCustomProperties: boolean;
  removeThumbnail: boolean;
  removeRsidsAndDocIds: boolean;
  removeExcelAbsPath: boolean;
  removeSharepointCustomXml: boolean;
  removeUnreferencedParts: boolean;
  /** Replace every tracked change's author with "Author" and remove their dates, instead of refusing. */
  anonymiseTrackedChanges: boolean;
  /** Store the archive's entries as Office does: dated 1980-01-01, without extra fields or comments. */
  normaliseZipTimestamps1980: boolean;
}

/** What to do to an Office file (OfficeSaveRequest). */
export type OfficeSaveRequest =
  | { preset: "corporateClean"; anonymiseTrackedChanges: boolean }
  | { preset: "freshDocument"; clearAuthors: boolean; removeRsidsAndDocIds: boolean; anonymiseTrackedChanges: boolean }
  | { preset: "custom"; edit: OfficeEdit };

// Two-phase saves (src-tauri/src/prepared.rs): a change is written and checked privately, shown, and only
// then saved where the user chooses.

/** One value a prepared change alters. Texts come from the file: render via visibleText(). */
export interface DiffRow {
  /** Where the value is kept ("Document information", "XMP", "EXIF (IFD0)", "Core properties"...). */
  section: string;
  name: string;
  /** null: not there before (added). */
  before: string | null;
  /** null: removed. */
  after: string | null;
}

export interface SaveDiff {
  rows: DiffRow[];
  /** Changed values beyond those listed. */
  omitted: number;
  /** Values the change keeps as they were (not listed). */
  unchanged: number;
}

/** A change written and checked in MetaForge's private folder, waiting for the user (PreparedSave). */
export interface PreparedSave {
  /** Names the prepared change for commit_prepared and discard_prepared. */
  token: string;
  diff: SaveDiff;
  /** What the checks found, as sentences for the user: render via visibleText(). */
  notes: string[];
  originalBytes: number;
  preparedBytes: number;
}
