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
} from "@/types/ipc";

// Every command below is declared in src-tauri/build.rs and allowed in src-tauri/capabilities/main.json.
// Commands take opaque FileIds; paths only ever come from Rust (native drop or a Rust-owned dialog).
export const ipc = {
  pickFiles: () => invoke<AddFilesResult>("pick_files"),
  listFiles: () => invoke<FileSummary[]>("list_files"),
  forgetFile: (id: FileId) => invoke<null>("forget_file", { id }),
  checkFile: (id: FileId) => invoke<FileCheckStatus>("check_file", { id }),
  exiftoolStatus: () => invoke<ExifToolStatus>("exiftool_status"),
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

/** Turns a rejected invoke() into a sentence that is safe to show. */
export function errorMessage(error: unknown): string {
  if (isAppError(error)) return error.message;
  if (typeof error === "string") return error;
  return "Something went wrong. Please try again.";
}
