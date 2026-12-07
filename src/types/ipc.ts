// Mirrors of the Rust IPC DTOs (src-tauri/src/registry.rs, commands.rs, engines/exiftool, engines/pdf).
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
  | { state: "ready"; version: string }
  | { state: "missing" }
  | { state: "failed"; reason: string };

export interface DragState {
  active: boolean;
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

/** What strip_pdf and edit_pdf return; they return null when the Save As dialog was cancelled. */
export interface SaveResult {
  outcome: SaveOutcome;
  /** The file's entry as it is now, after a save that replaced the original; null after a copy. */
  file: FileSummary | null;
}
