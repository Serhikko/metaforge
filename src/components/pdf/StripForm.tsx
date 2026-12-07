import { useEffect, useId, useState } from "react";
import type { PdfStripRequest, SharedInfo } from "@/types/ipc";

/** Strip's request without the signature permission, which the inspector adds. */
export type StripChoices = Omit<PdfStripRequest, "allowBreakingSignature">;

interface StripFormProps {
  /** A change is being prepared or saved: nothing can be changed. */
  busy: boolean;
  /** The document information is stored in a place another part of the file also uses: ask what to do. */
  infoShared: boolean;
  onRequest: (choices: StripChoices) => void;
}

/**
 * Strip (PLAN §5.2): what it removes, the comment option, and the choice for document information another
 * part of the file also uses (ADR-018, shown only when there is such information).
 */
export function StripForm({ busy, infoShared, onRequest }: StripFormProps) {
  const [anonymise, setAnonymise] = useState(false);
  const [sharedInfo, setSharedInfo] = useState<SharedInfo>("keepOtherUse");
  const sharedId = useId();

  useEffect(
    () => onRequest({ anonymiseCommentAuthors: anonymise, sharedInfo: infoShared ? sharedInfo : "keepOtherUse" }),
    [anonymise, sharedInfo, infoShared, onRequest],
  );

  return (
    <div className="space-y-3">
      <p className="text-sm text-muted-foreground">
        Removes the document information, the XMP metadata attached to the document and to its pages, pictures and fonts, the
        private data of the programs that made or edited the file (including the details they keep of included files, merged
        documents and layers) and the page thumbnails, and gives the file a new identifier. Pages, comments and form fields
        are kept. Pictures and attached files are kept unchanged, with any metadata inside them (such as camera details).
      </p>
      <label className="flex items-start gap-2 text-sm">
        <input type="checkbox" className="mt-1" checked={anonymise} disabled={busy} onChange={(event) => setAnonymise(event.target.checked)} />
        <span>
          Also anonymise comments: keep them, but make &quot;Author&quot; each one&apos;s author and remove their dates. A name drawn
          in a stamp, or written in a comment&apos;s text, stays.
        </span>
      </label>
      {infoShared ? (
        <div role="radiogroup" aria-labelledby={`${sharedId}-label`} className="space-y-2 rounded-md border border-warning/30 bg-warning/10 p-2 text-sm">
          <p id={`${sharedId}-label`}>
            This PDF stores its document information in a place that another part of the file also uses (such as a form&apos;s
            settings or a page&apos;s drawing settings).
          </p>
          <label className="flex items-start gap-2">
            <input
              type="radio"
              name={`${sharedId}-choice`}
              className="mt-1"
              checked={sharedInfo === "keepOtherUse"}
              disabled={busy}
              onChange={() => setSharedInfo("keepOtherUse")}
            />
            <span>Remove only the information and keep the rest, so that part keeps working (recommended).</span>
          </label>
          <label className="flex items-start gap-2">
            <input
              type="radio"
              name={`${sharedId}-choice`}
              className="mt-1"
              checked={sharedInfo === "emptyAll"}
              disabled={busy}
              onChange={() => setSharedInfo("emptyAll")}
            />
            <span>Remove everything stored there. That part of the file may stop working or look different.</span>
          </label>
        </div>
      ) : null}
    </div>
  );
}
