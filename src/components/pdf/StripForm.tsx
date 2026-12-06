import { useState } from "react";
import { Eraser } from "lucide-react";
import { Button } from "@/components/ui/button";

interface StripFormProps {
  /** A save is running: nothing can be changed. */
  busy: boolean;
  /** The destination and any confirmations allow a save. */
  canSave: boolean;
  onStrip: (anonymiseCommentAuthors: boolean) => void;
}

/** Strip (PLAN §5.2): what it removes, the comment option and the button. */
export function StripForm({ busy, canSave, onStrip }: StripFormProps) {
  const [anonymise, setAnonymise] = useState(false);
  return (
    <section className="space-y-3 rounded-md border p-3">
      <div className="space-y-1">
        <h3 className="text-sm font-semibold">Strip metadata</h3>
        <p className="text-sm text-muted-foreground">
          Removes the document information, the XMP metadata attached to the document and to its pages, pictures and fonts,
          the private data of the programs that made or edited the file (including the details they keep of included files,
          merged documents and layers) and the page thumbnails, and gives the file a new identifier.
          Pages, comments and form fields are kept. Pictures and attached files are kept unchanged, with any metadata inside
          them (such as camera details).
        </p>
      </div>
      <label className="flex items-start gap-2 text-sm">
        <input type="checkbox" className="mt-1" checked={anonymise} disabled={busy} onChange={(event) => setAnonymise(event.target.checked)} />
        <span>
          Also anonymise comments: keep them, but make &quot;Author&quot; each one&apos;s author and remove their dates. A name
          drawn in a stamp, or written in a comment&apos;s text, stays.
        </span>
      </label>
      <Button onClick={() => onStrip(anonymise)} disabled={busy || !canSave}>
        <Eraser /> Strip and save
      </Button>
    </section>
  );
}
