import { useEffect, useState } from "react";
import type { MediaReport, MediaStripRequest } from "@/types/ipc";

interface MediaStripFormProps {
  report: MediaReport;
  /** A save is being prepared or committed: nothing can be changed. */
  busy: boolean;
  onRequest: (request: MediaStripRequest) => void;
}

/** Strip of a picture, or of a video's container tags (PLAN §5.3). */
export function MediaStripForm({ report, busy, onRequest }: MediaStripFormProps) {
  const [removeColourProfile, setRemoveColourProfile] = useState(false);
  const video = report.capability.kind === "video";

  useEffect(() => onRequest({ removeColourProfile: !video && removeColourProfile }), [video, removeColourProfile, onRequest]);

  if (video) {
    return (
      <div className="space-y-2 text-sm">
        <p>
          <span className="font-medium">Container tags only.</span> Removes the metadata stored in the video file&apos;s
          container (titles, GPS place, camera and software details, user data) and sets its six header dates to zero. The
          picture and sound are copied unchanged, and MetaForge checks that they are.
        </p>
        <p className="text-muted-foreground">
          Metadata recorded inside the video stream itself, such as a GPS track that some cameras and phones write as timed
          data, cannot be removed this way. After saving, MetaForge reads the copy for such data and lists what it finds.
        </p>
      </div>
    );
  }

  return (
    <div className="space-y-3 text-sm">
      <p>
        Removes every kind of metadata the file holds (EXIF, XMP, IPTC, GPS, previews, maker notes and the like), keeping how
        the picture is shown: its orientation and colour information stay. MetaForge checks that the picture itself is
        unchanged before it saves.
      </p>
      <label className="flex items-start gap-2">
        <input type="checkbox" className="mt-1" checked={removeColourProfile} disabled={busy} onChange={(event) => setRemoveColourProfile(event.target.checked)} />
        <span>
          Also remove the colour profile (ICC). It can name the device or program that made it. Without it, some programs
          show colours slightly differently.
        </span>
      </label>
    </div>
  );
}
