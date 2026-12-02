// Mirrors of the Rust IPC DTOs (src-tauri/src/registry.rs, commands.rs, engines/exiftool).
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
