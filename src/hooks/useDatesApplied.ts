import { useCallback, useState } from "react";
import type { AppliedOsTimestamps, FileSummary } from "@/types/ipc";

/** What "Set these dates" reported, held by the inspector so it outlives the reading of the file that follows. */
export interface DatesApplied {
  /** The confirmation and Rust's notes after the last change of dates, until the next try. */
  message: string[] | null;
  /** A new try starts: the last confirmation goes. */
  starting: () => void;
  /** The dates were set: `file` is the file's entry as it is now, or null if Rust could not check it afterwards. */
  applied: (file: FileSummary | null, applied: AppliedOsTimestamps) => void;
}

/**
 * After the dates are set the file is read again, so the tab shows the new dates and what they now say, even
 * when only Created changed (the file's entry, and so its reading, changes with Modified only). When Rust could
 * not check the file afterwards, its note says so and the reading is left as it was.
 */
export function useDatesApplied(onFileReplaced: (file: FileSummary) => void, refresh: () => void): DatesApplied {
  const [message, setMessage] = useState<string[] | null>(null);
  const starting = useCallback(() => setMessage(null), []);
  const applied = useCallback(
    (file: FileSummary | null, result: AppliedOsTimestamps) => {
      setMessage(["The dates were changed.", ...result.notes]);
      if (file) {
        onFileReplaced(file);
        refresh();
      }
    },
    [onFileReplaced, refresh],
  );
  return { message, starting, applied };
}
