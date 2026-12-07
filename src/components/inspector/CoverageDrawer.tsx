import { useEffect, useRef } from "react";
import { X } from "lucide-react";
import { Button } from "@/components/ui/button";

/** What MetaForge removes, only detects, and does not examine in one kind of file (ADR-013). */
export interface Coverage {
  title: string;
  removed: string[];
  detectedOnly: string[];
  notExamined: string[];
}

export const PDF_COVERAGE: Coverage = {
  title: "PDF",
  removed: [
    "Document information (/Info): title, author, subject, keywords, creating application, producer, dates and any other entries",
    "XMP metadata attached to the document and to its pages, pictures and fonts",
    "Private data of the programs that made or edited the file (/PieceInfo, /LastModified)",
    "Details producers keep outside the document information: pdfTeX's entries, the information of merged documents on structure elements, and layers' creator information",
    "Page thumbnails",
    "Objects nothing in the file uses, and earlier revisions saved as incremental updates",
    "The permanent file identifier (/ID), replaced by new random values",
    "Comment authors and dates (only with the anonymise option; the comments stay)",
  ],
  detectedOnly: [
    "Comment authors (without the anonymise option) and names written in comment text or stamps",
    "Filled-in form fields",
    "Attached files, scripts and hidden layers",
    "Digital signatures (a changed file's signature is no longer valid) and PDF/A claims",
    "A removed value still found in page text, bookmarks, comments or form fields (named in a note, never removed)",
  ],
  notExamined: [
    "What the pages show: text, pictures and drawings",
    "Metadata inside embedded pictures (such as camera details) and inside attached files",
    "Font programs' own names and copyright notices",
  ],
};

export const IMAGE_COVERAGE: Coverage = {
  title: "Pictures (JPEG, PNG, WebP, HEIC, AVIF, TIFF, GIF, JPEG XL, PSD)",
  removed: [
    "EXIF, including camera make, model, serial numbers and settings",
    "GPS location",
    "XMP and IPTC: titles, descriptions, keywords, creators, copyright notices and editing history",
    "Camera makers' notes",
    "Embedded previews and thumbnails",
    "Comments and other text chunks",
    "The colour profile (ICC), only when chosen; otherwise it is kept so colours look the same",
  ],
  detectedOnly: ["Metadata ExifTool reads but cannot write in this format (listed in All tags after a Strip)"],
  notExamined: [
    "What the picture shows: faces, places, text or reflections in it",
    "Data hidden in the picture's pixels",
  ],
};

export const VIDEO_COVERAGE: Coverage = {
  title: "Video (MP4, MOV)",
  removed: [
    "Container tags: QuickTime user data, item lists and keys, XMP, titles, GPS place, device and software details",
    "The six header dates of the movie, tracks and media, set to zero",
  ],
  detectedOnly: [
    "Timed metadata inside the video stream, such as GPS tracks and camera telemetry (a deep scan lists them; Strip cannot remove them)",
    "Metadata in the container that ExifTool cannot write",
  ],
  notExamined: ["What the video shows and what the sound records", "Metadata inside the compressed video or audio streams"],
};

export const INSPECT_ONLY_COVERAGE: Coverage = {
  title: "Audio, Matroska and WebM, camera raw, animated PNG",
  removed: [],
  detectedOnly: ["Every tag ExifTool reads, listed in All tags; MetaForge does not change these files in this version"],
  notExamined: ["The sound or pictures themselves"],
};

interface CoverageDrawerProps {
  coverage: Coverage;
  onClose: () => void;
}

/** A panel at the side listing the coverage of one kind of file, as the README's Coverage Matrix does. */
export function CoverageDrawer({ coverage, onClose }: CoverageDrawerProps) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = dialog.current;
    if (element && !element.open) element.showModal();
    return () => element?.close();
  }, []);

  const list = (title: string, items: string[], tone: string) => (
    <section className="space-y-1.5">
      <h3 className={`text-xs font-medium tracking-wide uppercase ${tone}`}>{title}</h3>
      {items.length === 0 ? (
        <p className="text-sm text-muted-foreground">Nothing in this version.</p>
      ) : (
        <ul className="list-disc space-y-1 pl-5 text-sm">
          {items.map((item) => (
            <li key={item}>{item}</li>
          ))}
        </ul>
      )}
    </section>
  );

  return (
    <dialog
      ref={dialog}
      aria-labelledby="coverage-title"
      className="mt-0 mr-0 mb-0 ml-auto h-full max-h-none w-[min(32rem,92vw)] border-l bg-card p-0 text-card-foreground shadow-2xl backdrop:bg-black/50"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
    >
      <div className="flex h-full flex-col">
        <header className="flex shrink-0 items-center gap-2 border-b px-5 py-3">
          <h2 id="coverage-title" className="min-w-0 flex-1 text-base font-semibold">
            Coverage: {coverage.title}
          </h2>
          <Button variant="ghost" size="icon" onClick={onClose} aria-label="Close">
            <X />
          </Button>
        </header>
        <div className="relative min-h-0 flex-1 space-y-5 overflow-y-auto px-5 py-4">
          {list("Removed", coverage.removed, "text-success")}
          {list("Detected only", coverage.detectedOnly, "text-warning")}
          {list("Not examined", coverage.notExamined, "text-muted-foreground")}
          <p className="text-xs text-muted-foreground">
            MetaForge cleans the file you share. It does not erase earlier copies: deleted files left on the disk, shadow copies,
            File History, or a sync service&apos;s version history.
          </p>
        </div>
      </div>
    </dialog>
  );
}
