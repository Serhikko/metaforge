import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AddFilesResult,
  AppErrorPayload,
  DragState,
  ExifToolStatus,
  FileCheckStatus,
  FileId,
  FileSummary,
  MediaEditRequest,
  MediaReport,
  MediaStripRequest,
  NamedStream,
  PdfEditRequest,
  PdfReport,
  PdfStripRequest,
  SaveChoice,
  SaveResult,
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
  /** null when the user cancelled the Save As dialog. */
  stripPdf: (id: FileId, request: PdfStripRequest, save: SaveChoice, allowCloudRecall: boolean) =>
    invoke<SaveResult | null>("strip_pdf", { id, request, save, allowCloudRecall }),
  /** null when the user cancelled the Save As dialog. */
  editPdf: (id: FileId, request: PdfEditRequest, save: SaveChoice, allowCloudRecall: boolean) =>
    invoke<SaveResult | null>("edit_pdf", { id, request, save, allowCloudRecall }),
  /** deepScan also reads embedded and timed metadata, which takes longer on a long video. */
  inspectMedia: (id: FileId, allowCloudRecall: boolean, deepScan: boolean) =>
    invoke<MediaReport>("inspect_media", { id, allowCloudRecall, deepScan }),
  /** null when the user cancelled the Save As dialog. `job` names this save for cancelMediaSave (newJobId()). */
  stripMedia: (id: FileId, request: MediaStripRequest, save: SaveChoice, allowCloudRecall: boolean, job: string) =>
    invoke<SaveResult | null>("strip_media", { id, request, save, allowCloudRecall, job }),
  /** null when the user cancelled the Save As dialog. `job` names this save for cancelMediaSave (newJobId()). */
  editMedia: (id: FileId, request: MediaEditRequest, save: SaveChoice, allowCloudRecall: boolean, job: string) =>
    invoke<SaveResult | null>("edit_media", { id, request, save, allowCloudRecall, job }),
  /**
   * Asks the media save started with `job` to stop, whether it is running or still waiting for its turn;
   * it then rejects with code "save_cancelled". Other saves are not affected.
   */
  cancelMediaSave: (job: string) => invoke<null>("cancel_media_save", { job }),
};

/** A name for one media save, for cancelMediaSave: 32 random lowercase hex digits. */
export function newJobId(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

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
