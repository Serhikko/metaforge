import type { FileSummary } from "@/types/ipc";

/** How much a file gives away, as its inspection found: the sidebar's dot. */
export type Risk = "high" | "medium" | "low" | "none";

/** What every kind of inspector is given. Mount an inspector once per file (key it by FileId). */
export interface InspectorProps {
  file: FileSummary;
  /** The file's entry after a save or a date change replaced the original's. */
  onFileReplaced: (file: FileSummary) => void;
  /** A change is being prepared, reviewed or saved: the file stays selected until it is done. */
  onBusyChange: (busy: boolean) => void;
  onRisk: (risk: Risk) => void;
}
