import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AddFilesResult,
  AppErrorPayload,
  AppliedOsTimestamps,
  DragState,
  ExifToolStatus,
  FileCheckStatus,
  FileId,
  FileSummary,
  MediaEditRequest,
  MediaReport,
  MediaStripRequest,
  NamedStream,
  OfficeReport,
  OfficeSaveRequest,
  PdfEditRequest,
  PdfReport,
  PdfStripRequest,
  Preferences,
  PreparedSave,
  RouteDecision,
  SaveChoice,
  SaveResult,
  TimestampReport,
  TypedTime,
} from "@/types/ipc";

// Every command below is declared in src-tauri/build.rs and allowed in src-tauri/capabilities/main.json.
// Commands take opaque FileIds; paths only ever come from Rust (native drop or a Rust-owned dialog).
export const ipc = {
  pickFiles: () => invoke<AddFilesResult>("pick_files"),
  listFiles: () => invoke<FileSummary[]>("list_files"),
  forgetFile: (id: FileId) => invoke<null>("forget_file", { id }),
  checkFile: (id: FileId) => invoke<FileCheckStatus>("check_file", { id }),
  exiftoolStatus: () => invoke<ExifToolStatus>("exiftool_status"),
  /** The named data streams a file carries besides its content and Windows' download mark. */
  listOtherStreams: (id: FileId) => invoke<NamedStream[]>("list_other_streams", { id }),
  /** allowCloudRecall: the user agreed that an online-only file may be downloaded to read it. */
  inspectPdf: (id: FileId, allowCloudRecall: boolean) => invoke<PdfReport>("inspect_pdf", { id, allowCloudRecall }),
  /** deepScan also reads embedded and timed metadata, which takes longer on a long video. */
  inspectMedia: (id: FileId, allowCloudRecall: boolean, deepScan: boolean) =>
    invoke<MediaReport>("inspect_media", { id, allowCloudRecall, deepScan }),
  /**
   * Asks the media preparation started with `job` to stop, whether it is running or still waiting for its
   * turn; it then rejects with code "save_cancelled". Other preparations are not affected.
   */
  cancelMediaSave: (job: string) => invoke<null>("cancel_media_save", { job }),
  /** Which engine reads the file, decided by its content. */
  identifyFile: (id: FileId, allowCloudRecall: boolean) => invoke<RouteDecision>("identify_file", { id, allowCloudRecall }),
  inspectOffice: (id: FileId, allowCloudRecall: boolean) => invoke<OfficeReport>("inspect_office", { id, allowCloudRecall }),
  /** The file system's dates, for a file no engine reads. */
  inspectTimestamps: (id: FileId) => invoke<TimestampReport>("inspect_timestamps", { id }),
  /** Changes the original's Created and/or Modified dates in place; returns what was stored and the file's new entry. */
  setOsTimestamps: (id: FileId, created: TypedTime | null, modified: TypedTime | null) =>
    invoke<{ applied: AppliedOsTimestamps; file: FileSummary | null }>("set_os_timestamps", { id, created, modified }),
  // Two-phase saves: prepare_* writes and checks the changed file privately; commit_prepared saves it.
  prepareStripPdf: (id: FileId, request: PdfStripRequest, allowCloudRecall: boolean) =>
    invoke<PreparedSave>("prepare_strip_pdf", { id, request, allowCloudRecall }),
  prepareEditPdf: (id: FileId, request: PdfEditRequest, allowCloudRecall: boolean) =>
    invoke<PreparedSave>("prepare_edit_pdf", { id, request, allowCloudRecall }),
  /** `job` names this preparation for cancelMediaSave (newJobId()). */
  prepareStripMedia: (id: FileId, request: MediaStripRequest, allowCloudRecall: boolean, job: string) =>
    invoke<PreparedSave>("prepare_strip_media", { id, request, allowCloudRecall, job }),
  prepareEditMedia: (id: FileId, request: MediaEditRequest, allowCloudRecall: boolean, job: string) =>
    invoke<PreparedSave>("prepare_edit_media", { id, request, allowCloudRecall, job }),
  prepareOfficeSave: (id: FileId, request: OfficeSaveRequest, allowCloudRecall: boolean) =>
    invoke<PreparedSave>("prepare_office_save", { id, request, allowCloudRecall }),
  /**
   * Saves a prepared change. keepOriginalDates gives the saved file the original's Created and Modified
   * dates. null when the user cancelled the Save As dialog (the change stays prepared).
   */
  commitPrepared: (token: string, save: SaveChoice, keepOriginalDates: boolean) =>
    invoke<SaveResult | null>("commit_prepared", { token, save, keepOriginalDates }),
  /** Deletes a prepared change that will not be saved. */
  discardPrepared: (token: string) => invoke<null>("discard_prepared", { token }),
  getPreferences: () => invoke<Preferences>("get_preferences"),
  setTheme: (theme: Preferences["theme"]) => invoke<null>("set_theme", { theme }),
};

// Event names emitted by Rust (src-tauri/src/events.rs).
export const onFilesAdded = (handler: (result: AddFilesResult) => void): Promise<UnlistenFn> =>
  listen<AddFilesResult>("files-added", (event) => handler(event.payload));

export const onDragState = (handler: (state: DragState) => void): Promise<UnlistenFn> =>
  listen<DragState>("drag-state", (event) => handler(event.payload));

export const onExifToolStatus = (handler: (status: ExifToolStatus) => void): Promise<UnlistenFn> =>
  listen<ExifToolStatus>("exiftool-status", (event) => handler(event.payload));

function isAppError(value: unknown): value is AppErrorPayload {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof (value as { message?: unknown }).message === "string" &&
    typeof (value as { code?: unknown }).code === "string"
  );
}

/** A name for one media preparation, for cancelMediaSave: 32 random lowercase hex digits. */
export function newJobId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/** Turns a rejected invoke() into a sentence that is safe to show. */
export function errorMessage(error: unknown): string {
  if (isAppError(error)) return error.message;
  if (typeof error === "string") return error;
  return "Something went wrong. Please try again.";
}

/** The stable code of a rejected invoke() (AppError::code in Rust), or null when it is not an AppError. */
export function errorCode(error: unknown): string | null {
  return isAppError(error) ? error.code : null;
}
