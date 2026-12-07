import type { SaveChoice } from "@/types/ipc";

export type Destination = "copy" | "saveAs" | "overwrite";

/** What the user confirmed in the review dialog for a replacement of the original. */
export interface OverwriteAnswers {
  confirmedIrreversible: boolean;
  allowReadonly: boolean;
  removeOtherStreams: boolean;
}

/** The choice sent to Rust. The path of Save As never leaves Rust. */
export function saveChoice(destination: Destination, overwrite: OverwriteAnswers): SaveChoice {
  if (destination === "overwrite") return { mode: "overwrite", ...overwrite };
  return { mode: destination };
}
