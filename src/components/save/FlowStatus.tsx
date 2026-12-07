import { CheckCircle2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ANSWER_LABELS, PREPARE_ANSWERS, type Answers, type SaveFlow } from "@/hooks/useSaveFlow";
import { visibleText } from "@/lib/visible-text";

interface FlowStatusProps {
  flow: SaveFlow;
  /** The refusal can be answered: its preparation was started with what is on screen now. */
  answerable: boolean;
  onAnswer: (answer: keyof Answers) => void;
  onDismiss: () => void;
}

/** The last save's result, or why it was refused. Paths and messages come from Rust and go through visibleText(). */
export function FlowStatus({ flow, answerable, onAnswer, onDismiss }: FlowStatusProps) {
  if (flow.phase === "failed") {
    const answer = flow.code === null ? undefined : PREPARE_ANSWERS[flow.code];
    return (
      <div className="flex items-start gap-3 rounded-md border border-warning/30 bg-warning/10 p-3 text-sm" role="alert">
        <div className="min-w-0 flex-1 space-y-2">
          <p>{visibleText(flow.message, 800)}</p>
          {answer && answerable ? (
            <Button size="sm" variant="outline" onClick={() => onAnswer(answer)}>
              {ANSWER_LABELS[answer]}
            </Button>
          ) : null}
        </div>
        <Button variant="ghost" size="icon" onClick={onDismiss} aria-label="Dismiss">
          <X />
        </Button>
      </div>
    );
  }
  if (flow.phase === "saved") {
    const { outcome } = flow.result;
    return (
      <div className="flex items-start gap-3 rounded-md border border-success/30 bg-success/10 p-3 text-sm" role="status">
        <div className="min-w-0 flex-1 space-y-2">
          <p className="flex items-center gap-2 font-medium">
            <CheckCircle2 className="size-4 shrink-0 text-success" /> Saved
          </p>
          <p className="selectable break-all">{visibleText(outcome.outputPath, 1000)}</p>
          {outcome.carriedMarkOfTheWeb ? <p>Like the original, the saved file carries Windows&apos; mark that it came from the internet.</p> : null}
          {outcome.warnings.length > 0 ? (
            <ul className="list-disc space-y-1 pl-5">
              {outcome.warnings.map((warning, index) => (
                <li key={index}>{visibleText(warning, 1200)}</li>
              ))}
            </ul>
          ) : null}
        </div>
        <Button variant="ghost" size="icon" onClick={onDismiss} aria-label="Dismiss">
          <X />
        </Button>
      </div>
    );
  }
  return null;
}
