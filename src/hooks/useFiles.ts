import { useCallback, useEffect, useState } from "react";
import { errorMessage, ipc, onDragState, onFilesAdded } from "@/lib/ipc";
import type { AddFilesResult, FileCheckStatus, FileId, FileSummary, RejectedFile } from "@/types/ipc";

export interface FilesState {
  files: FileSummary[];
  rejected: RejectedFile[];
  checks: Record<FileId, FileCheckStatus>;
  dragActive: boolean;
  busy: boolean;
  error: string | null;
  pickFiles: () => void;
  forgetFile: (id: FileId) => void;
  checkFile: (id: FileId) => void;
  /** Takes the entry Rust returned after a save replaced the original. */
  replaceFile: (file: FileSummary) => void;
  dismissNotices: () => void;
}

/** Adds new files and replaces known ones in place, so a refreshed entry shows its current size and date. */
function merge(current: FileSummary[], incoming: FileSummary[]): FileSummary[] {
  const updates = new Map(incoming.map((file) => [file.id, file]));
  const known = new Set(current.map((file) => file.id));
  return [...current.map((file) => updates.get(file.id) ?? file), ...incoming.filter((file) => !known.has(file.id))];
}

/** Session file queue. Rust owns the registry; this mirrors it for display. */
export function useFiles(): FilesState {
  const [files, setFiles] = useState<FileSummary[]>([]);
  const [rejected, setRejected] = useState<RejectedFile[]>([]);
  const [checks, setChecks] = useState<Record<FileId, FileCheckStatus>>({});
  const [dragActive, setDragActive] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const applyResult = useCallback((result: AddFilesResult) => {
    setFiles((current) => merge(current, [...result.added, ...result.alreadyPresent, ...result.refreshed]));
    // A refreshed file matches the disk again, so an earlier "changed" or "missing" badge no longer applies.
    const refreshed = new Set(result.refreshed.map((file) => file.id));
    setChecks((current) => Object.fromEntries(Object.entries(current).filter(([id]) => !refreshed.has(id))));
    setRejected(result.rejected);
  }, []);

  useEffect(() => {
    let disposed = false;
    const unlisteners = [onFilesAdded(applyResult), onDragState((state) => setDragActive(state.active))];
    ipc
      .listFiles()
      .then((existing) => {
        if (!disposed) setFiles((current) => merge(existing, current));
      })
      .catch((cause: unknown) => {
        if (!disposed) setError(errorMessage(cause));
      });
    return () => {
      disposed = true;
      for (const pending of unlisteners) void pending.then((unlisten) => unlisten());
    };
  }, [applyResult]);

  const pickFiles = useCallback(() => {
    setBusy(true);
    setError(null);
    ipc
      .pickFiles()
      .then(applyResult)
      .catch((cause: unknown) => setError(errorMessage(cause)))
      .finally(() => setBusy(false));
  }, [applyResult]);

  const forgetFile = useCallback((id: FileId) => {
    ipc
      .forgetFile(id)
      .then(() => {
        setFiles((current) => current.filter((file) => file.id !== id));
        setChecks((current) =>
          id in current ? Object.fromEntries(Object.entries(current).filter(([key]) => key !== id)) : current,
        );
      })
      .catch((cause: unknown) => setError(errorMessage(cause)));
  }, []);

  const checkFile = useCallback((id: FileId) => {
    ipc
      .checkFile(id)
      .then((status) => setChecks((current) => ({ ...current, [id]: status })))
      .catch((cause: unknown) => setError(errorMessage(cause)));
  }, []);

  const replaceFile = useCallback((file: FileSummary) => {
    // Only an entry still listed is updated: a file removed meanwhile does not come back.
    setFiles((current) => current.map((known) => (known.id === file.id ? file : known)));
    // The entry now matches the saved file, so an earlier check badge no longer applies.
    setChecks((current) =>
      file.id in current ? Object.fromEntries(Object.entries(current).filter(([key]) => key !== file.id)) : current,
    );
  }, []);

  const dismissNotices = useCallback(() => {
    setRejected([]);
    setError(null);
  }, []);

  return { files, rejected, checks, dragActive, busy, error, pickFiles, forgetFile, checkFile, replaceFile, dismissNotices };
}
