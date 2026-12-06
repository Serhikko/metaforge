# MetaForge — Engineering & Architecture Plan (Locked v1 Spec)

> **Status:** Locked after Round 2 skeptical review (`docs/PLAN_REVIEW.md`, now archival) and Round 3 consensus (2026-12-02).
> **Repository:** this repository (root folder `metaforge/`)
> **Licence:** MIT (with `THIRD-PARTY-NOTICES` for bundled runtimes)
> **Stack:** Tauri v2 (2.x pinned) · Rust (`rust-toolchain.toml` ≥ 1.99) · React + TypeScript · Tailwind CSS · shadcn/ui

---

## 1. Product Vision, Positioning & Core Principle

**v1 Guiding Principle:** **Inspect everything, modify narrowly, verify every write.**

**MetaForge** is a fast, local-first desktop **File Metadata Inspector, Privacy Auditor, Document Cleaner & Timestamp Inspector/Repair Tool** built for students, lawyers, journalists, and privacy-conscious users who should never have to touch PowerShell or CLI tools.

### Why MetaForge Stands Out (Accurate Competitive Positioning)
- **vs. ExifCleaner (v4.x, Electron):** ExifCleaner is actively maintained (v4.8.0+) and uses ExifTool's stay-open mode, *but* it is a strip-only drop box with no field-level metadata editor, no timestamp inspector/sync, no native Office OOXML deep cleanup, and ships as a heavier Electron app (and documents ExifTool's PDF incremental-update caveat).
- **vs. ExifToolGUI:** Dated UI, weak OOXML structural cleanup, no Office/NTFS timestamp explanation engine, and inherits ExifTool's PDF incremental-update caveat.
- **vs. MAT2 (prior art):** Excellent privacy engineering (MAT2 already strips OOXML rsids, cleans comment anchors, and normalises ZIP timestamps — credit MAT2 as prior art in the README), *but* is CLI/Linux-centric and strip-only.
- **MetaForge's Hook:** Native Rust + Tauri v2 desktop UX (Linear/Raycast studio aesthetic) combining **plain-English timestamp layer explanation & repair**, **corruption-safe native OOXML (`.docx`, `.xlsx`, `.pptx`) editing & cleaning**, **true full-rewrite PDF scrubbing**, and **media inspection/editing/stripping** — with real-file pre-save diff verification.

### Claims & Honesty Policy (ADR-013)
- **Never claim** `"forensic"`, `"forensically clean"`, `"verified clean"`, or `"zero outbound network"` unless backed by a reproducible automated test.
- **Explicit UI & README disclosures:**
  1. *Timestamps:* Editing OS/internal timestamps changes what Explorer and normal apps display; it is **not** hidden from forensic examination (NTFS `$STANDARD_INFORMATION` change time, `$FILE_NAME`, USN journal). MetaForge never adds anti-forensic tampering features.
  2. *Disk & Cloud:* MetaForge cleans the file you share; it does **not** erase prior copies in freed disk clusters, Volume Shadow Copies, File History, or cloud version history (OneDrive/Dropbox).
  3. *Coverage:* Publish an explicit per-format **Coverage Matrix** (`Removed` / `Detected only` / `Not examined`) in both UI and README.

---

## 2. Scope (v1 vs. v1.1)

### In Scope for v1 (Windows-First Polished Release)
1. **Timestamp Layer Inspector & Repair Tool (Signature Feature — ADR-002)**
   - **3-Layer Inspection:**
     - **Layer 1 (Internal Metadata):** All date/time fields (`dcterms:created`/`modified` + `cp:lastPrinted` for OOXML; `/CreationDate`/`/ModDate` + XMP for PDF; full ExifTool `Time` group list for media).
     - **Layer 2 (OOXML Archive Metadata):** ZIP entry min/max timestamps & compliance with the Microsoft 365 convention (`1980-01-01 00:00:00`). Single write action: **"Normalise to 1980-01-01"** (custom ZIP dates cut per N1).
     - **Layer 3 (OS Filesystem):** NTFS `Created` & `Modified` (editable) plus `Accessed` & `Changed` (read-only, captured without modifying `Accessed`).
   - **Plain-English Rule Engine (N2/N3):** Per-producer precision comparison (Word = minute; Excel/PPT/PDF = second; ZIP = 2s local; EXIF = second; NTFS = 100 ns; FAT/exFAT = coarser) with explained `info` / `notable` / `anomaly` findings instead of noisy mismatch alarms.
   - **Repair & Sync Actions:** Edit Layer 1 / Layer 3 dates or sync between them, with explicit note that OS timestamps do not travel over email/web upload.
2. **Native Rust Microsoft Office OOXML Engine (`.docx`, `.xlsx`, `.pptx` — ADR-003, ADR-011)**
   - Edit `docProps/core.xml` and `docProps/app.xml` safely (valid W3CDTF dates, Word minute truncation).
   - Detect broadly across hidden leak surfaces; remove narrowly with full 4-layer graph cleanup verified against real Microsoft 365 automation.
   - Explicitly defined presets: **Corporate Clean** and **Fresh Document**.
3. **Native PDF Metadata Engine (ADR-008)**
   - A `PdfEngine` trait whose writer is a bundled `qpdf` 12.4.2 (Apache-2.0) run as a separate program, also the test oracle. Decided 2026-12-04 after the M4 corpus spike, where `lopdf` failed the raster criterion (`docs/M4_PDF_SPIKE.md`).
   - Full rewrite removing unreachable objects, stale trailer keys, `/Info`, `/Metadata`, `/PieceInfo`, thumbnails, and regenerating `/ID` on strip; structural re-parse verification + ExifTool cross-check.
4. **Universal Media Engine via Bundled ExifTool (ADR-001, ADR-007, ADR-012)**
   - Capability table generated from ExifTool `-listwf` at startup:
     - **Writable Images** (`JPEG`, `PNG`, `WebP`, `HEIC`, `AVIF`, `TIFF`, `GIF`, `JXL`, `PSD`): Inspect, curated-field edit, colour/orientation-safe Strip All.
     - **Video** (`MP4`, `MOV`): Inspect + container-level Strip (labelled `"Container tags only"`) with post-strip `-ee` residual report; opt-in `-ee` deep scan. No per-tag video editing in v1.
     - **Audio** (`MP3`, `FLAC`, `WAV`, `OGG`, `AAC`, `AIFF`), **Matroska** (`MKV`, `WebM`), **RAW**: Inspect-only in v1 (plus OS timestamp inspect/edit).
   - **All Raw Tags** table is strictly **read-only** (searchable, copyable) to eliminate arbitrary tag-name injection surface.
5. **Safe Save Model (ADR-004, ADR-010)**
   - Default: **Save as Copy** (configurable suffix, default `_clean`, or Rust Save As dialog; carries `Zone.Identifier` and surfaces it as a finding; uses current OS times by default unless user chooses to preserve/set).
   - Opt-in: **Overwrite In-Place** using Windows `ReplaceFileW` (preserving ACLs, `Zone.Identifier`, Created time, attributes) with explicit **"Cannot be undone"** confirmation. Session Undo is **cut from v1** to remove the local backup leak surface.
6. **Sleek Studio UI (ADR-006)**
   - Linear/Raycast-inspired dark-first UI + Light mode toggle, drag-and-drop queue (single/multi-file drop; directories rejected with friendly message), tabbed inspector (`Overview & Privacy`, `Timestamps`, `All Tags`), Privacy Risk Badges, and **real staged Before/After Diff Preview**.
7. **Windows Packaging (ADR-005)**
   - Ship **both NSIS `.exe` and `.msi`** Windows installers (unsigned in v1 with published SHA-256 checksums + transparent SmartScreen README note; WebView2 bootstrapper mode documented explicitly).

### Deferred to v1.1+ (Non-Goals for v1)
- Multi-folder recursive batch queue / bulk preset runner.
- Session Undo for Overwrite mode (if added later, use Windows delete-on-close handles).
- Audio write/strip support (e.g., via `lofty` crate) and per-tag video editing.
- Embedded-media EXIF stripping inside OOXML archives (detect-only in v1).
- macOS `.dmg` & Linux `.AppImage`/`.deb` release pipelines (Rust abstractions remain cross-platform-ready).
- Windows file associations ("Open with MetaForge") and legacy binary Office (`.doc`/`.xls`/`.ppt`).

---

## 3. Local Environment Prerequisites (Verified 2026-12-01 / 2026-12-02)

| Tool | Status | Action Needed Before M1 |
| --- | --- | --- |
| `git` | Installed (`2.54.0.windows.1`) | Ready |
| `node` / `npm` | Installed (`v24.16.0` / `11.13.0`) | Ready |
| Microsoft 365 | Installed (`16.0.20625` x64) | Available for M3 local Office open-check (`scripts/labs/`) |
| `rustc` / `cargo` | Installed 2026-12-02 (`rustup` 1.29.3 via winget; toolchain `1.100.1` pinned in `rust-toolchain.toml`); MSVC Build Tools 2022 + VS 2026 + Windows SDK 10.0.26100 present | Ready |
| ExifTool Windows bundle | Fetched 2026-12-02 (13.64, SHA-256 verified) into gitignored `src-tauri/resources/exiftool/` | Re-run `scripts/fetch-exiftool.ps1` on a fresh clone |
| `qpdf` (writer and dev/CI oracle) | qpdf `12.4.2` official Windows build fetched 2026-12-04 by `scripts/fetch-qpdf.ps1` into gitignored `src-tauri/resources/qpdf/` (SHA-256 verified). The first spike run used qpdf `12.3.2` from MSYS2 UCRT64 (`C:\msys64\ucrt64\bin`), which also provides poppler `pdftoppm` `26.08.0` for the raster checks | Re-run `scripts/fetch-qpdf.ps1` on a fresh clone; CI oracle not set up yet |

---

## 4. Repository Structure

```text
metaforge/
├── .github/workflows/ci.yml    # windows-latest: fmt, clippy, cargo test, cargo-deny, tsc, build
├── LICENSE                     # MIT
├── THIRD-PARTY-NOTICES         # ExifTool, bundled Perl runtime, qpdf (once the PDF engine bundles it)
├── rust-toolchain.toml         # Exact pinned Rust channel (≥ 1.99)
├── docs/
│   ├── PLAN.md                 # This locked spec
│   ├── DECISIONS.md            # Locked ADRs (ADR-001..015) + Round 2 disposition table
│   ├── CONVENTIONS.md          # Shared engineering, security & fixture rules
│   ├── HANDOFF.md              # Live session handoff
│   └── PLAN_REVIEW.md          # Archival Round 2 review
├── scripts/
│   ├── fetch-exiftool.ps1      # Pinned ExifTool download + SHA-256 verification
│   └── labs/                   # Empirical NTFS & Office verification scripts + recorded outputs
├── src/                        # React + TypeScript + Tailwind + shadcn/ui
│   ├── components/
│   │   ├── layout/             # AppShell, SidebarQueue, TopBar, ThemeToggle
│   │   ├── inspector/          # OverviewTab, TimestampsTab, RawTagsTab (read-only), RiskBadges
│   │   ├── diff/               # StagedBeforeAfterDiffModal
│   │   └── actions/            # PresetBar, SaveModeToggle, CoverageMatrixDrawer
│   ├── hooks/                  # Tauri IPC hooks (FileId-based only), dirty intent tracking
│   ├── types/                  # Per-engine TS DTOs + thin display projection
│   └── lib/                    # Formatting, control/bidi char escaping, risk rendering
└── src-tauri/
    ├── build.rs                # AppManifest::commands capability registration
    ├── tauri.conf.json         # Strict CSP, bundle.resources for exiftool, NSIS + MSI targets
    ├── capabilities/           # Single-window minimal capability file (no fs/shell/opener/http)
    ├── resources/exiftool/     # gitignored (populated by scripts/fetch-exiftool.ps1)
    ├── tests/fixtures/         # Synthetic sanitized Office/PDF/Media fixtures + CI leak check
    └── src/
        ├── main.rs / lib.rs    # App builder, native DragDrop ingress, on_navigation guard, startup sweep
        ├── state.rs            # Session FileRegistry (128-bit FileId -> Path + Volume/FileIndex + Size + Mtime)
        ├── commands/           # Thin async IPC commands (spawn_blocking + catch_unwind + Channel progress)
        ├── models/             # Per-engine DTOs, TypedTime enum, DisplayProjection, CoverageMatrix
        ├── router.rs           # Strict magic-byte + OPC content-type router (rejects PDF+ZIP polyglots)
        ├── engines/
        │   ├── ooxml/          # Strict ZIP pre-validator, rel-type discovery, typed core/app/rels, streaming story filter
        │   ├── pdf/            # PdfEngine trait + qpdf writer (separate program) + structural verifier
        │   ├── exiftool/       # spawn_sidecar(), persistent reader + one-shot writer, catalogue, #[CSTR] encoder
        │   └── timestamps/     # Layer 1/2/3 reader, Windows no-atime open, set_times, precision & explanation rules
        └── safety/
            ├── replace.rs      # ReplaceFileW + fallback, read-only & hard-link checks, Zone.Identifier handling
            └── staging.rs      # Same-volume temp staging, crash journal + start-up sweep, pre-replace verification (F2)
```

### Routing & File-Type Support Table (O12, P6, E1, E15)
1. **Polyglot Guard:** Reject files qualifying as both ZIP (magic `PK\x03\x04` at offset 0) and PDF (`%PDF-` within first 1024 bytes).
2. **OOXML (ZIP at offset 0 + `/_rels/.rels` main-part content type):**
   - `.docx`, `.xlsx`, `.pptx` (Transitional) → **Supported** (Inspect, Edit, Clean).
   - Strict OOXML, macro-enabled (`.docm`, `.xlsm`, `.pptm`), templates (`.dotx`, `.xltx`, `.potx`) → **Inspect-only** in v1 (explicit badge; revisit after M3 fixtures).
   - `.xlsb`, digitally signed OOXML packages → **Inspect-only** (warn that editing breaks signatures / binary workbook unsupported).
   - OLE2 container (`\xD0\xCF\x11\xE0`): inspect OLE2 streams to distinguish **Password-encrypted OOXML** (`EncryptionInfo`), **RMS/IRM protected**, vs **Legacy `.doc`/`.xls`/`.ppt`** and show the exact accurate message.
3. **PDF (`%PDF-` within first 1024 bytes):**
   - Standard unencrypted PDF → **Supported** (Inspect, Edit, Strip) via `PdfEngine`.
   - Encrypted (`is_encrypted() || was_encrypted()`) or reconstructed xref (`xref_recovery`) → **Inspect-only / Refused** in v1.
   - Digitally signed (`/ByteRange` / signature field) or PDF/A → **Warn** before save (invalidates signature / removes conformance).
4. **Media (identified by ExifTool):**
   - Capability (`inspect` / `edit` / `strip`) driven by ExifTool `-listwf` intersected with v1 policy: writable images = full; MP4/MOV = inspect + container strip; audio/MKV/RAW = inspect-only.
5. **Other / Unknown files:** OS Filesystem Timestamp inspect/edit only.

---

## 5. Deep-Dive Backend Specifications

### 5.1 Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`)
- **Strict ZIP Pre-Validation (`O3`, `O6`, `O7`):**
  - Pin exact `zip` crate version with `default-features = false` (deflate only — no `time`, no encryption, no legacy codecs). Never call extraction APIs.
  - Before parsing entries, validate the central directory and headers: reject case-insensitive duplicate names, `\`, `..`, leading `/`, encrypted entries, compression methods other than stored/deflate, local-vs-central header disagreements, mismatched Unicode-path extra field, leading/trailing non-ZIP garbage, multi-disk archives, and > 10,000 entries.
  - Drop compression-ratio caps; bound actual inflated bytes with a counting reader (**256 MB per XML part, 1 GB total**). Copy untouched entries raw (`raw_copy_file`) preserving original entry order; write modified entries with explicit `1980-01-01 00:00:00` and no extra fields (`O2`).
- **Part Discovery (`O1`):** Walk `/_rels/.rels` and part `.rels` by **relationship type URI** (supporting Transitional & Strict URIs — e.g., discovers PowerPoint's `ppt/comments/modernComment_*.xml` and `ppt/authors.xml` automatically). Report unknown relationship types cleanly.
- **XML Mutation (`T2`):**
  - **Typed read-modify-write structs** (preserving unknown child elements verbatim) for `core.xml`, `app.xml`, `custom.xml`, `*.rels`, and `[Content_Types].xml`. Enforce valid `xsi:type="dcterms:W3CDTF"`, numeric `cp:revision`, single occurrence per property, and minute truncation for Word dates (`N2`).
  - **Streaming `quick-xml` `NsReader` → `Writer`** matching `(namespace URI, local name)` for story parts (`document.xml`, headers, footers, footnotes, endnotes, sheets, slides).
  - Reject any XML part with a `DOCTYPE`, encoding other than UTF-8/UTF-16, or excessive nesting depth.
  - Property test: no-op edit yields byte-identical output for every part.
- **Detection vs. Removal Coverage (`O4`, `O5`, `O8`–`O11`):**
  - **Removed in v1 (with full 4-layer graph cleanup: part → `.rels` → `[Content_Types].xml` → in-part refs):**
    - `docProps/custom.xml`, `docProps/thumbnail.*`
    - `w:rsid*` & `w:rsids`, `w14:docId` & `w15:docId`, `xl/workbook.xml` `x15ac:absPath`
    - Word comments (`comments*` parts + `people.xml` + `commentRangeStart`/`End`/`Reference` anchors across story parts)
    - Excel legacy notes (4-piece cleanup: `comments*.xml`, note shapes in `vmlDrawing*.vml` removing the drawing only if no form controls remain, `<legacyDrawing>`, both relationships) + threaded comments (`threadedComments`, `persons`)
    - PowerPoint comments (`modernComment_*.xml`, `authors.xml`, legacy `commentAuthors.xml`)
    - `customXml/` parts classified as SharePoint / document-management properties only (preserve bibliography/citation & content-control parts!)
    - Tracked changes (`O10`): detect & count all revision elements + `w:delText` across story parts; **block** clean with clear warning (*"Contains N tracked changes including deleted text — accept or reject in Word first"*), with explicit override that anonymizes author/date attributes across all story parts (never silently "accepts" changes).
  - **Detected Only in v1 (surfaced as findings with location & risk):**
    - Speaker notes, external `TargetMode="External"` templates/links, printer settings parts, sensitivity labels (`docMetadata/LabelInfo.xml`, `MSIP_Label_*` — never auto-removed), pivot caches, embedded chart workbooks, cropped-picture remnants, cached `AUTHOR`/`FILENAME` fields, embedded media EXIF (`*/media/*`), macros.
- **Explicit OOXML Preset Definitions (`O14`):**

| Field / Surface | **Corporate Clean** | **Fresh Document** |
| --- | --- | --- |
| `dc:creator`, `cp:lastModifiedBy` | Clear | Leave as-is (or clear if checkbox ticked) |
| `Company`, `Manager` (`app.xml`) | Clear | Leave as-is |
| `Template` (`app.xml`) | Reset to `Normal.dotm` / clear | Leave as-is |
| `cp:revision` | Reset to `1` | Reset to `1` |
| `TotalTime` (`app.xml`) | Reset to `0` | Reset to `0` |
| `dcterms:created` / `modified` | Leave as-is | Set both to current UTC time (minute-truncated for Word) |
| `cp:lastPrinted` | Clear | Clear |
| ZIP entry timestamps | Normalise to `1980-01-01` | Normalise to `1980-01-01` |
| Comments, `people.xml`, `custom.xml`, thumbnails, `rsids`, `docIds`, `absPath`, SharePoint `customXml` | Remove (4-layer cleanup; blocks if tracked changes exist unless overridden) | Leave comments/content untouched; normalise ZIP + remove `rsids`/`docIds` optional toggle |

### 5.2 Native PDF Engine (`T1`, `P1`–`P6`)
- **Architecture:** A `PdfEngine` trait whose writer is a bundled **qpdf 12.4.2** (official Windows MSVC build, Apache-2.0, fetched and SHA-256-checked by `scripts/fetch-qpdf.ps1`), run as a separate program like ExifTool. Decided 2026-12-04: `lopdf` failed the M4 spike's raster criterion (`f32` reals) and the project owner confirmed ADR-008's fallback (`docs/M4_PDF_SPIKE.md`). qpdf is also the CI/dev test oracle (`qpdf --check`). Whether `lopdf` stays as a read-only inspector is part of the engine design: engine slice 1 (2026-12-04) reads through qpdf's JSON only, so untrusted PDFs are parsed outside MetaForge's process and no number goes through `f32`; `lopdf` stays a dev-dependency of the spike harness (proposed, for the project owner to confirm). *(Originally: pinned `lopdf` as writer, qpdf as oracle and fallback.)*
- **M4 Corpus Spike (Gate before engine code, ≤ 1–2 days):**
  - Run load → prune → save over a curated real-world corpus (100–300 diverse PDFs: Word/LibreOffice/LaTeX exports, scanned PDFs, PDF/A, signed, incremental updates, non-ASCII, large files; not committed).
  - **Exit Criteria:** ≥ 98% clean load on valid unencrypted PDFs, 0 escaping panics (behind `catch_unwind`), 0 `qpdf --check` errors on outputs, 0 visual page-raster diffs on sampled/rendered pages, acceptable peak memory (used to set v1 max PDF file-size cap).
  - If `lopdf` passes, ship `lopdf` and document its `f32` real-number precision limitation in README. If it fails, switch writer implementation behind `PdfEngine` to bundled `qpdf` (Apache-2.0, added to `THIRD-PARTY-NOTICES`).
  - **Outcome (2026-12-04):** `lopdf` failed (6 of 723 sampled pages differ, 5 of them from `f32` rounding); qpdf 12.4.2 as writer met them with the refusal rules below (clean load 367/367, 0 crashes, 0 of 722 sampled pages differ, 0 numbers changed, 0 output `qpdf --check` errors once outputs with errors are refused, qpdf peak memory 74.7 MB at most). The project owner confirmed qpdf as writer the same day. See `docs/M4_PDF_SPIKE.md`.
- **Mandatory Save Rules (Every Edit or Strip), qpdf writer.** Checked on the spike corpus and in qpdf's documentation and source (`docs/M4_PDF_SPIKE.md`, "Notes for the engine"); the engine's tests re-check them on 12.4.2:
  - Full rewrite to a temp file (qpdf keeps only objects reachable from the trailer and always writes a single revision; `/Prev` and `/XRefStm` are dropped), with `--stream-data=preserve` so stream bytes are copied unchanged. Delete the temp file on any non-zero exit.
  - Refuse: encrypted files (`--is-encrypted` exit 0); files whose cross-reference table qpdf rebuilds ("Attempting to reconstruct cross-reference table", or exit 2 under `--suppress-recovery`); any exit 2; any exit 3 with a warning outside a short list of slips qpdf itself calls harmless or common (missing xref-stream entry, wrong object count, whitespace after `stream`; not "object has offset 0", after which qpdf reads that object as null even when it is in the file), judged on every warning line; any run in which qpdf ran out of memory (its "bad allocation" message, which qpdf may report as a mere warning after reading the object as null), as a tool failure rather than damage; and any output that `qpdf --check` reports errors in, or warnings the original does not have. An output's `--check` warnings are accepted only when the original's `--check` reports each kind at least as often (compared with file names and numbers set aside; never a rebuilt cross-reference table, an exit other than 3, or messages cut off at the cap): qpdf copies damaged streams and page content unchanged, so such a file is saved with a note that some of its content was already damaged.
  - Make edits with `--update-from-json`, built from qpdf's own JSON of the same file; keep every number's text exactly (never round-trip through `f64`); a replaced trailer must keep `/Size`. qpdf writes most numbers into its JSON in a normal form (`.5` as `0.5`), but copies a real with a plus sign (`+.123`, valid PDF) as it is, which is not valid JSON: such a file is refused as one MetaForge cannot read exactly (1 file in the spike corpus).
  - Change a file that packs objects into object streams through a private copy qpdf writes without them (`--object-streams=disable --stream-data=preserve`), build the update from that copy's JSON, and write the output with `--object-streams=generate`, so it packs objects into object streams again. Found 2026-12-05: with qpdf 12.4.2, `--update-from-json` loses a change to an object in an object stream that qpdf first reads after taking in the update (while writing, for example): it reads every object of that stream again and puts back the original of each object the update replaced. The output check refused such copies (one corpus file when comment authors were anonymised; a test builds the case for Strip and Edit). The output is still checked against the original file, not against the copy.
  - Never send a string qpdf's JSON shows as `u:` back through `--update-from-json` unless MetaForge means to rewrite that text: qpdf decodes UTF-16 (either byte order), UTF-8-with-BOM and PDFDocEncoding strings to `u:` and writes them back in its own encoding (checked with 12.4.2: `<FEFF0041>` came back as `(A)`, and a binary colour palette `<FFFE0AFEFF09>` as `<FEFFFE0A09FF>`). Strip therefore empties the objects metadata entries point to (replaced with null; qpdf then leaves out every entry pointing to them) instead of rewriting the objects that hold the entries, and refuses a file whose rewritten objects would still hold `u:` text.
  - Write text strings so that qpdf stores exactly them: printable ASCII as qpdf `u:` values, anything else as UTF-16BE with a byte-order mark given as `b:feff...` (tested with Cyrillic, CJK and accented Latin); decode `b:` values when reading.
  - Keep `/Extensions/ADBE` as it was: qpdf rewrites its `/BaseVersion` to the version it writes in the header, so when `/BaseVersion` is newer than the header pass `--min-version=<BaseVersion>.<ExtensionLevel>`, and when it is older refuse the file.
  - qpdf writes an end of line before every `endstream` (`--newline-before-endstream`, a PDF/A rule); it is outside each stream's `/Length`, so stream data is unchanged.
  - On **Edit:** synchronize `/Info` and regenerate a minimal XMP packet (preserving PDF/A markers with warning). Done in `edit.rs` and `xmp.rs` (2026-12-05):
    - Edit sets or clears the title, author, subject, keywords, creating application, producer and the two dates, and writes every `/Info` text it keeps or sets itself: printable ASCII as `u:` text, anything else as UTF-16BE with a byte-order mark (`b:feff...`), so qpdf stores exactly that (left to qpdf, `u:` text that PDFDocEncoding can hold is stored in it, and qpdf's JSON shows such a string as `b:` hex once more than a fifth of its bytes are not ASCII, so a short accented name would not read back as text). Values that are not text are kept as they are. A plain `/Info` dictionary is replaced where it is, any other with a new object. An `/Info` dictionary that something else in the file also points to (another entry, or itself through its values), or whose value objects something outside the dictionary points to, is refused: changing it in place would change that part too, and a new dictionary would leave the old values in the copy. Values of the dictionary may share an object among themselves (Apple's PDF writer gives both dates one). An `/Info` that points to something other than document information (such as the page tree) gets a new dictionary and keeps nothing of it.
    - When the catalog has an XMP packet, it is replaced by a minimal packet: the fields of the new `/Info`, the values only the old packet had for fields the request leaves alone (a PDF 2.0 file may keep its title only in XMP), and the old PDF/A identification (kept, with a warning that MetaForge does not check the PDF/A rules). PDF/UA identification is dropped with a note (keeping it in a PDF/A file needs an extension schema). An old packet MetaForge cannot read (a document type declaration, entities, bad XML, over 16 MiB) is replaced without keeping anything from it, with a note. Edit adds no XMP to a file that has none and removes the packet when nothing is left to hold. A catalog `/Metadata` stream that is not XMP and that other parts also use is refused.
    - The first `/ID` string is kept, with a note that it links the copy to the original, unless the request asks for a new one; the second is always new. When the kept string also occurs in stream data qpdf copies (an older copy of the same document), the second string cannot be found exactly once, so Edit writes the copy again with a new first string and says so.
    - The output check adds to the Strip checks: the written `/Info` has exactly the expected keys and values (text compared as text, other values item by item), and the catalog's XMP stream holds exactly the bytes Edit wrote.
  - On **Strip:** remove `/Info`, catalog & per-object `/Metadata`, `/PieceInfo`, page thumbnails, and regenerate both `/ID` strings. Optional toggle to anonymize annotation authors. With qpdf: remove `/Info` through the trailer (`--remove-info` keeps `/ModDate`; `--remove-metadata` only removes the catalog's `/Metadata`), and set both `/ID` strings to fresh random values (qpdf's default keeps the first string and derives the second from the time and the output path).
    - Comment authors (`comments.rs`, 2026-12-05): with `anonymise_comment_authors`, comments keep their place and text, but each one's author (`/T`) becomes `Author` (the name the OOXML engine writes) and its dates (`/M`, `/CreationDate`) are removed. A comment is a markup annotation (the 18 types of ISO 32000-2, 12.5.6.2: notes, highlights, drawings, stamps and the like), a pop-up (it shows its comment's author and dates), or any other annotation whose `/T` names an author; form fields, screens and movies keep their `/T` (a field name or a title). An annotation written without `/Type /Annot` counts when its `/Subtype` is a known annotation type or it has a `/Rect` (one corpus file writes its comments so). A status reply (a review state such as "Accepted", which Acrobat stores as a hidden reply saying who set it) also loses its author's name from its `/Contents` and `/RC`. Other text that names an author is kept as written, and Strip says how many comments still name one (names of two or more characters, as whole words, ignoring case, in `/Contents`, `/RC` and `/Subj`).
    - Each object holding a comment is rewritten whole, so MetaForge writes the text of every annotation in it itself, as `b:` bytes: printable ASCII (with tabs and line ends) as those bytes, other text of an entry PDF defines as text (also inside file specifications, measures and number formats the annotation holds) as UTF-16BE with a byte-order mark. Other text that needs more than ASCII may be binary data qpdf decoded, so such a file is refused, saying that Strip may still work without the option.
    - The output check adds: no comment names an author other than `Author` or carries a date, and every annotation on every page holds the same text as before, matched by position (a status reply's text with its author's name taken out).
  - **Detectors (Coverage Matrix):** `/Info`, `/ID`, catalog & per-object `/Metadata`/XMP history, annotations, `/PieceInfo`, embedded files, thumbnails, embedded JPEG EXIF/XMP (via ExifTool `-ee`), form values, scripts, hidden layers, digital signatures.
- **Structural Verification (`P1`, replaces raw-byte scan):**
  - Re-parse written PDF and assert: (1) expected `/Info` keys only / absent, (2) no catalog `/Metadata` (report any per-object streams), (3) all objects reachable from trailer, (4) single revision, (5) search decoded strings & decompressed streams for removed values and report by *location* (`metadata structure` vs `page content`), (6) cross-check via ExifTool read-only parse (plus `qpdf --check` in CI).
  - Check 5 (`residue.rs`, 2026-12-06). What is searched for: for Strip, the text of the original's `/Info` entries (the standard fields first), the document fields of its catalog XMP packet and, when comment authors are anonymised, their names; for Edit, the previous values (in `/Info` and in the old packet) of each field the request sets or clears, unless the new value still holds them, and the text of the other entries it removes. `/Trapped` is not searched for, nor a value of fewer than three characters (a character of a script written without spaces, Thai onwards in Unicode, counts as two) or without a letter; at most 64 values, each by its first 1,024 characters. Where: every string of the copy as qpdf's JSON gives it, those in object streams too (`u:` text as it is, `b:` bytes read as UTF-16 or UTF-8 after a byte-order mark and otherwise as PDFDocEncoding), and the decoded data of every stream but pictures (and anything with a width and a height), fonts, attached files, object streams and cross-reference streams, from one more qpdf run (`--json-stream-data=inline --decode-level=generalized`, in batches; a run whose JSON is over the cap is split, and a single stream over it refuses the copy; data qpdf cannot decode is skipped). A stream is read as text (an XMP packet also as UTF-16 without a byte-order mark; XML character references and entities decoded) and for the text its `Tj`, `TJ`, `'` and `"` operators show, a `TJ` adjustment of 180 thousandths or more to the right counting as a word space. Values are compared ignoring case and runs of white space, as whole words in scripts that separate words with spaces.
  - Where a value is found decides what happens (the project owner's decision, 2026-12-06). Metadata structure (the copy's `/Info`, any XMP packet, application data: under `/PieceInfo` or `/LastModified`, and in the objects a `/PieceInfo` entry leads to, short of the catalog and the pages; a comment's author or dates): Strip refuses the copy ("Some of the metadata Strip removes is also stored elsewhere in this PDF, in a form MetaForge cannot remove, so the file was not changed."), except in the authors and dates of comments it was not asked to anonymise, which it keeps; Edit refuses (`VerificationFailed`) only when the previous value of a field the request set or cleared is still in that field, and notes it in the fields, entries and part-level XMP it leaves alone. Content (the text of pages and what they draw, comments' appearances, bookmarks, the text of comments, form fields, other parts): the copy is saved with one note per field naming the places, never the value ("The author removed from the metadata still appears in the text of pages 1 and 3, and in 1 bookmark."). A stream's pages are found by following the references to it back to the page tree, so resources several pages share name all of them. Comment authors found in other comments' text are left to the count Strip already gives.
  - Not found by check 5: text drawn with fonts whose character codes are not the letters themselves (often the case with embedded subset fonts), text drawn one letter at a time at separate positions, text inside pictures, fonts or attached files, and data qpdf cannot decode.
  - Check 6 (`crosscheck.rs`, 2026-12-06): every copy is read by the bundled ExifTool (one run through the sidecar launcher, `-j -G1:4:7 -a -api NoPDFList=1`, 120 s, 64 MiB of output), which shares no code with qpdf. Strip: ExifTool reads none of the original's `/Info` entries (each entry's tag worked out from its key as ExifTool names it; 7 tags that the catalog, the page tree or application data also give are set aside) and no XMP. Edit: each field set reads back as set, in `/Info` (dates as ExifTool shows them) and in the XMP Edit wrote; the entries removed are gone; and when ExifTool reads XMP only from the catalog (no page or node directly under the page tree's root with XMP or application data, no associated files), the properties it reads are exactly those Edit wrote, or none. No ExifTool, or one that cannot start: `PdfToolUnavailable` (without one, nothing is done); stopped at the deadline, crashed or no JSON: `PdfToolFailed`; a disagreement, an error, a warning ExifTool does not call minor, or a file type other than PDF (`AI` when application data names Illustrator): `VerificationFailed`. No copy is saved in any of these cases.
  - UI wording: `"No document-level metadata structures remain"`.

### 5.3 Persistent ExifTool Sidecar Bridge (`T3`, `T5`, `E1`–`E15`)
- **Packaging & Integrity:**
  - `scripts/fetch-exiftool.ps1` downloads exact pinned Windows 64-bit zip (newest release with all security fixes, ≥ 13.60) and verifies SHA-256 against `checksums.txt`. Fails build on mismatch.
  - Bundled via Tauri `bundle.resources` (`"resources/exiftool/": "exiftool/"`), resolved via `BaseDirectory::Resource` + `dunce::simplified`. Startup `-ver` probe only (no runtime SHA check).
  - Cross-platform launcher abstraction: `(program, leading_args, env)`.
- **Process Hygiene & Isolation (`W4`, `E3`, `E11`, `E12`):**
  - Single `spawn_sidecar()` helper: `CREATE_NO_WINDOW`, Windows kill-on-close Job Object (with active-process limit of 1 once M5 confirms launcher spawns no child), `env_clear()` + minimal Windows system env (no Perl vars), private empty working directory, concurrent stdout/stderr reader tasks.
  - First CLI arg is always `-config ""` to disable `.ExifTool_config` autoloading.
  - **Split Reader / Writer (`T5`):** One persistent `-stay_open True -@ -` worker for fast interactive reads (random numeric nonce `-execute<rand>` / `{ready<rand>}`, JSON-only stdout, `-echo4` stderr sentinel, lossy UTF-8 decode, kill & respawn on desync); **one-shot process per write job** so large video scrubs never block UI inspection, monitored by a temp-file growth watchdog (not fixed wall-clock timeout) with clean kill-and-delete cancellation.
- **Write Contract & Injection Defense (`E2`, `E4`–`E9`, `E13`):**
  - **Capability Table:** Built from `-listwf` at startup intersected with v1 policy.
  - **Server-Side Tag Catalogue:** Writable tags = `(tags read from file ∪ curated editable list) ∩ writable list − denylist` (`System` group, `FileName`, `Directory`, `HardLink`, `SymLink`, `FilePermissions`, `FileModifyDate`, `FileCreateDate`, `Geotag`, `json`, `j`, `csv`, etc.). Require `Group:Tag`; always emit `-Group:Tag=`. Presets use Rust constants.
  - **Escaping:** Every write line emitted as `#[CSTR]-Group:Tag=<escaped>` (escaping `\`, CR, LF, control bytes; rejecting NUL; never enabling `-ec`). Property-tested with injection strings (`\n-FileName=x`, `#`, `<`, `=`, leading spaces, non-BMP/Cyrillic).
  - **Temp-Copy Writes (`E5`):** Never run ExifTool on the user's original. Copy to target-volume temp file → run `exiftool -overwrite_original -XMPToolkit= ...` → verify `ImageDataHash` (`E13`) + re-read diff → finalize via Save-as-Copy or `ReplaceFileW`. ExifTool's own `*_exiftool_tmp` beside a staged file is removed on error and by the start-up sweep.
  - **Safe Image Strip (`E6`):** Strip all then copy back `ColorSpaceTags` and `Orientation` (exact args verified in M5), with opt-in "Also remove ICC colour profile". Verify identical decoded pixels & orientation in tests.
  - **Video Strip (`E9`):** Labelled `"Container tags only"`; run post-strip `-ee` pass and report any residual timed GPS/telemetry metadata honestly.

### 5.4 Timestamp Engine (`N1`–`N11`, `E10`)
- **Typed Time Model (`N6`):** Rust enum `TypedTime` (`Instant { secs, nanos }`, `Local { year..nanos }`, `WithOffset { .. }`) serialized as strings; frontend sends typed intents (`Set`, `CopyFrom`, `NormaliseArchive1980`, `Leave`) and never echoes untouched timestamps back.
- **No-Atime Read (`N5`):** Capture `Created`, `Modified`, `Accessed`, `Changed` before first read; open inspection handles with Windows `SetFileTime` do-not-update-atime sentinel (`-1`) and full file sharing (`FILE_SHARE_READ | WRITE | DELETE`).
- **Precision & Explanation Rules (`N2`, `N3`, `N10`, `N11`):**
  - Per-producer precision table (Word: minute; Excel/PPT/PDF: second; ZIP: 2s local; EXIF: second; NTFS: 100 ns; FAT/exFAT detected via `GetVolumeInformationW`). Historical DST-aware local/UTC conversion.
  - Explain differences with severity (`info` / `notable` / `anomaly`) — e.g., *"OS Created is later than Modified — typical of a copied or downloaded file"* (`info`) vs. *"Internal Created is after Internal Modified"* (`anomaly`). Exclude QuickTime dates from naive mismatch rules (`E9`).
  - Detect cloud-synced folders (OneDrive/Dropbox/iCloud) and OneDrive Files On-Demand placeholders (`T5`, `N10`) before opening/writing.
- **OS Timestamp Mutation (`N7`):** Use `std::fs::set_times` (Rust ≥ 1.99) + `FileTimesExt::set_created` strictly **after** final file placement, validating against zero FILETIME.

### 5.5 IPC Security, Staging, Verification & Atomic Replace (`T4`, `W1`–`W10`, `F1`–`F7`)
- **Opaque `FileId` IPC (`T4`, `W1`):**
  - Paths **never** cross JS → Rust IPC. Rust ingests paths solely from `WindowEvent::DragDrop` and Rust-invoked dialog plugin (`pick_files`/`save_file`), minting a random 128-bit `FileId` bound to `{ path, volume_serial, file_index, size, mtime }`.
  - Every command is registered in `build.rs` (`AppManifest::commands`), explicitly allowed in the single-window capability file (no `fs`, `shell`, `opener`, `http` plugins; `withGlobalTauri: false`; `incognito: true`; `on_navigation` app-origin guard).
  - Before every read/write, re-open and verify file identity + size + mtime (detects external Word edits or swap races).
- **Staged Temp + Pre-Replace Verification (`F2`, `F3`):**
  - Check free disk space on target volume first (`T5`).
  - Execute the edit/strip onto a same-volume temp file (`<target>.metaforge.tmp.<rand>`).
  - Re-open temp file with the same engine, verify payload invariants (OOXML: untouched entries identical name/CRC/size; Media: `ImageDataHash`; PDF: page count + non-metadata stream hashes) + structural checks (`P1`).
  - **Staged Before/After Diff (`F3`):** Compute the Diff Preview directly from the verified temp file vs. original; when the user clicks Confirm, commit that exact verified temp file without re-running the engine! (For very large files > 50 MB, show an intent confirmation first before staging so UI feels instant.)
- **Windows File Placement (`F1`, `F6`, `F7`, `W9`):**
  - **Save as Copy (Default):** Configurable suffix (default `_clean`, auto-incrementing if exists) or Save As dialog; carries `Zone.Identifier` and surfaces it as a finding; uses current OS times by default.
  - **Overwrite In-Place (Opt-in, explicit "Cannot be undone" confirm):** Uses Windows **`ReplaceFileW`** (preserving Created time, explicit ACLs, `Zone.Identifier`, Hidden attribute), with documented `MoveFileEx` + security-descriptor/attribute copy fallback + warning. Checks read-only targets (prompt before clear/restore) and hard-link count > 1 (warn). Maps sharing violations (*"Close file in Microsoft Word"*) and Controlled Folder Access (`W9`) to actionable errors.
  - **If the replacement stops part-way:** another program can take the document's name in the instant `ReplaceFileW` has moved the original aside. The original is then found again (by its file identity; by size and modified time on drives without stable file identities) and put back; if the name is taken, the error names the file that holds the original. The last remaining copy of a document is never deleted. A failed attempt that had to touch the original (Read-only cleared and restored) hands back the original's current snapshot, so the save can be retried without adding the file again.
  - **Crash clean-up (`F4`):** every staged temp file is first recorded in a crash journal in the app's own data folder. Start-up deletes exactly the journalled files (plus ExifTool's `*_exiftool_tmp` beside them). Nothing in a user's folder is ever deleted by name pattern.

---

## 6. Frontend UI & UX Architecture

- **Aesthetic (ADR-006):** Linear/Raycast-inspired dark-first studio UI (`zinc-950`/`zinc-900`, crisp `1px` borders, semantic emerald/amber/rose badges) with full Light mode toggle via CSS tokens and locally bundled fonts (`W3`).
- **XSS & Large-Payload Hardening (`W2`):** ESLint ban on `dangerouslySetInnerHTML`/`innerHTML`, CSP (`script-src 'self'; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'none'`), virtualized tag table, truncated/expandable large values, visible rendering of control & bidi characters.
- **Note on Sidebar Drag-Drop (`T4`):** Because native Tauri drag-drop is enabled on Windows (disabling HTML5 drag-drop inside WebView2), sidebar file re-ordering does not rely on HTML5 DnD.
- **Views:**
  1. **Empty State:** Drag-and-drop canvas + Rust Open Files button + supported format & capability summary + local/offline honesty note.
  2. **Workspace:** Left file queue sidebar (opaque `FileId`, engine/capability badge, risk dot) | Main Inspector (`Overview & Privacy` + Presets + Coverage Matrix drawer, `Timestamps` 3-layer cards + plain-English explanation rules + Sync/Normalise, `All Raw Tags` read-only searchable table) | Sticky Bottom Bar (`Save as Copy` [default] / `Overwrite In-Place` toggle, `Review Diff & Save`).

---

## 7. Security & Threat Model

| Threat | Mitigation | Verification |
| --- | --- | --- |
| ExifTool `-@ -` argfile / pseudo-tag injection (`E2`, `E4`) | Server-side tag catalogue (`Group:Tag`), denylist (`FileName`, `Directory`, `Geotag`, `json`, etc.), read-only raw tag table, `#[CSTR]` line encoding, no shell, `-config ""`, clean env | Property tests with `\n-FileName=x`, `#`, `<`, `=`, NUL, Cyrillic |
| WebView XSS from malicious metadata (`W2`) | No `dangerouslySetInnerHTML`/`innerHTML` (lint-enforced), strict script CSP, control/bidi char escaping, virtualized/capped rendering | Permanent XSS-payload metadata fixture test |
| Compromised WebView reading/writing arbitrary files (`T4`, `W1`) | Paths never cross JS→Rust; opaque 128-bit `FileId` minted from native drop/dialog; `AppManifest::commands` capability gating; `on_navigation` guard; no `fs`/`shell`/`opener`/`http` plugins | Capability & IPC audit in M1 + unit tests |
| ACL / Mark-of-the-Web loss on replace (`F1`) | `ReplaceFileW` for in-place overwrite; explicit `Zone.Identifier` carry + finding on Save-as-Copy; hard-link & read-only checks | Automated NTFS integration tests in M2 |
| `zip` crate DoS / parser-differential bypass (`O3`, `O6`, `O7`) | Exact `zip` pin (`default-features = false`, deflate only), strict central-directory pre-validator, counting-reader byte caps (256 MB/part, 1 GB total), `cargo-deny` in CI | Malformed/duplicate-entry/zip-bomb fixture tests in M3 |
| Office file corruption after clean (`O1`, `O8`–`O11`) | Relationship-type discovery, 4-layer graph cleanup, tracked-change block, `raw_copy_file` + 1980 stamps, pre-replace CRC invariant check | Microsoft 365 automation open-check + Open XML SDK validator in M3 |
| PDF metadata surviving scrub (`T1`, `P1`, `P2`) | Full rewrite by qpdf (only reachable objects, single revision without `Prev`/`XRefStm`, regen `/ID`), structural re-parse verification, ExifTool cross-check | M4 corpus spike + `qpdf --check` + ExifTool cross-check in CI |
| Unexpected outbound network / WebView profile leaks (`W8`) | `incognito: true`, wry default flags kept plus `--disable-background-networking --disable-component-update --disable-domain-reliability --no-pings` (M1), CSP `connect-src` limited to IPC, bundled local fonts. Accepted, disclosed exception: WebView2's required diagnostic data (ADR-015) | `scripts/check-network.ps1` (NetLog + TCP/UDP, fails on anything but the ADR-015 connection), `scripts/check-webview.ps1`; config pinned by `security_audit` tests |
| Un-scrubbed backup files left on disk (`S3`, `F4`) | Session Undo cut from v1; ExifTool writes only to temp (`-overwrite_original`); journal-based start-up temp sweep | Integration tests checking zero leftover `*_original` / `*.tmp` |

---

## 8. Milestones & Exit Criteria (Re-ordered per S5 & S7)

- [x] **M0 — Consensus & Repo Setup**
  - [x] Round 1 plan drafted (`docs/PLAN.md`)
  - [x] Round 2 skeptical critique & empirical labs (`docs/PLAN_REVIEW.md`, `scripts/labs/`)
  - [x] Round 3 reconciliation, 7 owner decisions & ADRs locked (`docs/DECISIONS.md`)
- [x] **M1 — Toolchain, Scaffold, CI & Security Skeleton** (completed 2026-12-02)
  - [x] Install Rust (`rust-toolchain.toml` ≥ 1.99) + MSVC Build Tools; add `scripts/fetch-exiftool.ps1` (pinned SHA-256)
  - [x] Scaffold Tauri v2 (2.x pinned) + React + TypeScript + Tailwind + shadcn/ui + local fonts + `THIRD-PARTY-NOTICES`
  - [x] Implement `FileRegistry` (opaque 128-bit `FileId`, native `DragDrop` + Rust dialog ingress), `AppManifest::commands` capabilities, strict CSP, `incognito: true`, `on_navigation` guard
  - [x] Add GitHub Actions CI (`windows-latest`: `fmt`, `clippy -D warnings`, `cargo test`, `cargo-deny`, `tsc`, `npm run build`)
  - [x] **M1 Exit Gate:** `npm run tauri dev` boots with ExifTool `-ver` probe; the built app makes no network requests of its own and loads nothing remote, with WebView2's required diagnostic connection as the only, disclosed exception (ADR-015); CI green.
    - [x] `tauri dev` boots; startup probe reports ExifTool 13.64 from the bundled resources; `tauri dev` copies resources next to the debug exe
    - [x] All local checks pass; `scripts/check-webview.ps1` passes 18/18 on the release build (CSP, IPC capability gating, navigation guard)
    - [x] Outbound check: `scripts/check-network.ps1` (NetLog + process-tree TCP/UDP) passes on the release build, with the ADR-015 connection as the only accepted endpoint; it fails as intended on a forced `example.com` request
    - [x] CI green on GitHub (private repository; first green run 2026-12-02 after the lockfile moved off a yanked crate)
- [x] **M2 — Safety Layer & Timestamp Rule Engine (Rust + Tests)** (completed 2026-12-02; reviewed and corrected 2026-12-03)
  - [x] Implement `safety/replace.rs` (`ReplaceFileW`, fallback, read-only & hard-link checks, `Zone.Identifier` carry/inspect, Controlled Folder Access mapping)
  - [x] Implement `safety/staging.rs` (same-volume temp staging, free-space check, crash journal + start-up sweep)
  - [x] Implement `engines/timestamps/` (`TypedTime`, no-atime read, `set_os_timestamps`, volume FS & cloud-folder detection, per-producer precision + explanation rule engine)
  - [x] Review fixes (2026-12-03): journal-based sweep instead of deleting by name pattern, atomic no-clobber Save-as-Copy, Save As refuses the original, every refusal happens before any change, recovery when `ReplaceFileW` stops part-way, paths longer than 260 characters, dates without a time zone compared as ranges, placeholder dates kept out of comparisons, evidence-based cloud detection
  - [x] Second review pass (2026-12-03): Read-only originals through the `MoveFileEx` fallback, retry after a failed in-place attempt (`SaveError::original_after`), "in use" instead of "access denied" for a destination that is open elsewhere, hard-link-safe recovery, recovery without stable file ids, kept files safe from the sweep, two zone-less dates no longer reported as an anomaly as written, cloud and online-only findings worded as observations (none claims that a file is being synced now), time-zone messages that say what Windows reports
  - [x] **M2 Exit Gate:** Automated NTFS tests covering the `F1` replace matrix, tunnelling, 100 ns round-trip, and table-tested timestamp explanation rules (102 unit + 28 integration tests, run locally).
    - [x] CI green on GitHub for the M2 commits (2026-12-03, `windows-latest`, 102 unit + 28 NTFS integration tests)
    - [ ] Not yet verified on real volumes or services: FAT32/exFAT and network shares (the fallback path is tested on NTFS through an injected `ReplaceFileW` failure), a real Controlled Folder Access denial, a real OneDrive online-only file
- [x] **M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate** (first pass 2026-12-03; reopened the same day after a review found defects; second and third reviews found more, fixed 2026-12-04; completed 2026-12-04 with the exit gate re-run on the fixed engine: CI, Open XML SDK validation and the Microsoft 365 open-check)
  - [x] Implement strict ZIP pre-validator, counting-reader caps, raw copy + Office-style entry normalisation, relationship-type discovery
  - [x] Implement typed `core.xml`/`app.xml`/`custom.xml`/`*.rels`/`[Content_Types].xml` + `quick-xml` story transforms
  - [x] Implement broad detectors + narrow 4-layer cleanups (Word/Excel/PowerPoint comments, Excel 4-piece notes, rsids, docIds, `absPath`, SharePoint `customXml`, tracked-change block/anonymize) + `Corporate Clean` & `Fresh Document` presets
  - [x] Review fixes (2026-12-03, commit `822d693`): W3CDTF panic on non-ASCII input; OLE2 password encryption no longer reported as rights management; UTF-16 parts rewritten with a UTF-8 declaration; ZIP end-record ambiguity, hidden end-record signatures, ZIP64 record size and a ZIP-reader cross-check; NTFS extra fields and entry comments dropped on normalisation; percent-encoded relationship targets and part names; original namespace prefixes and `xml:lang` kept on property rewrites; byte-splicing Word/Excel transforms; rsids, document ids, comment anchors and revision identities handled in every Word part (styles, comments, glossary, text boxes, tracked moves and their ranges); `people.xml` removed when revisions are anonymised; tracked changes in any Word part block a clean; package graph walked at any depth with removal of pictures and relationship files used only by removed parts; files nothing refers to reported and removed by Corporate Clean; hyperlink base, ZIP comments and labelled custom properties reported; verification re-checks written parts and the requested clean-ups; plain-language messages
  - [x] Second review fixes (2026-12-04, commit `f90ee2d`): ZIP items stored with percent-encoded names (no longer reported as unused and deleted; relationships and overrides matched in both forms); end-record signatures overlapping the end record; normalisation raw-copies time-only entries and charges decompressed entries to the inflation budget; XML parts starting with a second byte-order mark refused; slide `p188:commentRel` links removed with PowerPoint modern comments, and verification fails when a kept part refers to a removed relationship id; `core.xml`/`app.xml` entries left without a relationship replaced in place instead of duplicated
  - [x] Third review fixes (2026-12-04, commit `3ba607b`): override pruning and verification resolve part names and targets like discovery (decoded name first) when both spellings exist; ECMA-376 1st edition core-properties relationship type recognised (such `core.xml` is now inspected and edited, not overwritten); a created `core.xml`/`app.xml` never overwrites a part in use and replaces dangling relationships of its kind; removed relationship ids keyed by the real part name (`.rels` named in another case); end-record check limited to where a record can start (no false refusal of valid archives); slide extension lists with `mc:AlternateContent` entries handled
  - [ ] Commit sanitized Office-authored & LibreOffice fixtures + CI PII-leak grep check
    - [x] Sanitized Microsoft 365 (build `16.0.20625`) `.docx`, `.xlsx`, and `.pptx` fixtures + `scripts/check-fixture-pii.ps1` in CI + Rust PII hygiene test (both also reject real account provider/user ids, personal OneDrive/SharePoint addresses and Windows computer names since `822d693`)
    - [ ] LibreOffice-authored OOXML fixtures (LibreOffice was not installed in the local environment)
  - [x] **M3 Exit Gate:** No-op byte-identity tests pass; malformed/duplicate-entry/zip-bomb tests pass; real Microsoft 365 automation open-check (Word/Excel/PowerPoint) + Open XML SDK validation pass on every cleaned fixture.
    - [x] No-op byte-identity tests on every part of the four checked-in fixtures (fixed inputs; there are no property-based tests yet) and malformed/duplicate-entry/Unicode-extra/DOCTYPE/bad-encoding/polyglot/zip-bomb/data-descriptor tests pass locally on `3ba607b` (46 OOXML unit + 1 router unit + 30 M3 integration tests; 207 tests in total)
    - [x] Real Microsoft 365 automation open-check (`scripts/labs/check-ooxml-office.ps1`) re-run on the fixed engine: 9/9 outputs open with the expected content on Office build `16.0.20625` (2026-12-04, built from `da87af5`, engine `3ba607b`; recorded in `scripts/labs/expected-output/ooxml-office-gate.txt`). The check now also opens four broken copies that Word, Excel and PowerPoint offer to repair when a person opens them, and fails unless each is refused (4/4 refused), so an application repairing a file without saying so would be caught for those kinds of damage
    - [x] Open XML SDK validation (`scripts/ooxml-validator/`) re-run on the fixed engine: 9/9 cleaned and edited outputs pass with 0 errors on `d3e2591` (engine `3ba607b`, CI run `47238580261`, 2026-12-04); it needs the .NET SDK, which is only available in CI
    - [x] CI green on GitHub for the review-fix commits (run `47238580261` on `d3e2591`, 2026-12-04: 149 unit + 28 M2 + 30 M3 tests, fixture PII check, Open XML SDK validation)
- [ ] **M4 — PDF Corpus Spike & PDF Engine**
  - [x] Run time-boxed `lopdf` corpus spike (100–300 real-world PDFs) against `qpdf --check`, `catch_unwind`, raster equality, and memory budget; lock `lopdf` vs `qpdf` fallback decision
    - [x] Spike run 2026-12-04 over 500 public PDFs (211 from a web crawl, 289 from test suites; `docs/M4_PDF_SPIKE.md`, harness `src-tauri/examples/pdf_corpus_spike.rs`, corpus list `scripts/labs/pdf-corpus-manifest.tsv`): clean load 365/367 = 99.5%, 0 panics, 1 output `qpdf --check` error (copied from an input with the same error), 6 of 723 sampled pages differ (5 from lopdf's `f32` reals, 1 from a stream without `/Length`), peak memory 503.7 MB for a 124.6 MB file. lopdf does not meet the raster criterion, so ADR-008's qpdf fallback applies
    - [x] Decision (2026-12-04): the project owner confirmed the qpdf writer (ADR-008 fallback). qpdf 12.4.2 (official Windows build, `scripts/fetch-qpdf.ps1`) re-run on the same corpus with `--stream-data=preserve`: clean load 367/367 = 100%, 0 crashes or timeouts, 1 output `qpdf --check` error (the same inherited one; 0 when outputs with errors are refused), 0 of 722 sampled pages differ, 0 numbers or decoded streams changed in an object-graph comparison of 457 outputs, qpdf peak memory 74.7 MB at most (25.7 MB for the 124.6 MB file); recorded in `scripts/labs/expected-output/pdf-corpus-spike-qpdf.txt`
  - [ ] Implement `PdfEngine` (qpdf run as a separate program; `/Info` + XMP sync edit, full-rewrite strip & `/ID` regen, Cyrillic/CJK encoding, encrypted/signed/PDF-A handling; save rules in §5.2)
    - [x] Engine slice 1 (2026-12-04, `src-tauri/src/engines/pdf/`): the qpdf runner (`qpdf.rs`: no shell, cleared environment, qpdf only sees MetaForge's private copies by bare file name, job object with a 1 GiB memory cap, 120 s deadline, capped output, every message line judged against the harmless list); qpdf's JSON as the reader with exact number text (`json.rs`); inspection (`/Info` incl. Cyrillic/CJK, XMP, per-object metadata, `/PieceInfo`, thumbnails, comment authors, form values, signatures, attachments, scripts, hidden layers, PDF/A output intent); Strip through `--update-from-json` with both `/ID` strings random and `/Extensions/ADBE` kept; output checks before anything is staged; encrypted, damaged and (unless confirmed) signed files refused. 11 integration tests on synthetic files with qpdf 12.4.2 (`src-tauri/tests/m4_pdf.rs`); CI now fetches qpdf
    - [x] Review of slice 1 applied (2026-12-04): only objects the trailer leads to are scanned (unused ones are counted, so a leftover signature no longer asks for confirmation); form fields are read through the field tree with inherited types, and a catalog `/Perms` counts as signed; Strip empties metadata objects rather than rewriting their holders and refuses files whose rewritten objects hold `u:` text (see §5.2); an `/ADBE` base version older than the header is refused; `/Info` reports are capped (64 entries, 4,096 characters of text); `/ID` strings never start like a byte-order mark and are checked on the written bytes; qpdf messages cut off at the cap, and the short "succeeded with warnings" form after a JSON read, are handled; JSON nesting is capped at 32. 18 integration tests
    - [x] Strip regression run over the 500-file spike corpus (2026-12-04, `src-tauri/examples/pdf_strip_corpus.rs`, summary in `scripts/labs/expected-output/pdf-strip-corpus.txt`): of the 458 files plain qpdf saved, MetaForge saves 440 and saves none that plain qpdf did not; every saved copy passes an independent `qpdf --check` (432 cleanly; 8 with warnings that `qpdf --check` on the original reports at least as often, compared by the run's own code: damaged pictures or page content, copied unchanged), keeps its page count and has no stripped entry or trailer `/Info` left, and 877 of 877 rendered pages are identical to the original (pages 1, 2 and last, and every page of those 8); engine peak memory 55.5 MB. Refused where plain qpdf saved: 12 by the stricter read rule (§5.2: 4 with objects at offset 0, the rest with a duplicated trailer key, a stream without `/Length`, unreadable tokens or filters, or pages qpdf repairs or ignores while reading them: no `/Resources`, content of the wrong type, a stream in the page tree), 5 by the text rule (1.1% of the 458), 1 whose qpdf JSON is not valid JSON (§5.2). The first run refused the 8 damaged-content files at the output check, which led to the inherited-warnings rule in §5.2; a review of that change made the run compare those warnings itself instead of relying on the engine's verdict. qpdf running out of memory under MetaForge's cap is now a tool failure, not damage (§5.2). 20 integration tests
    - [x] Edit (2026-12-05, `src-tauri/src/engines/pdf/edit.rs`, `xmp.rs`): `/Info` + XMP sync as in §5.2, PDF/A identification kept with a warning, first `/ID` kept unless asked otherwise, Strip and Edit sharing one save pipeline. Two review rounds led to the shared-`/Info` refusal, `--newline-before-endstream` for every save, XMP reading fixes (empty values, language alternatives, line ends), `/Info` text written as exact bytes (accented text failed the output check before), and a new first `/ID` when the kept one also occurs in copied data. The Strip corpus run repeated with the new qpdf option gave the same counts. Edit runs over the spike corpus (a probe outside the repository, each copy checked with qpdf on its own) found 6 files refused because Apple's writer gives both dates one object, now accepted; the run after that fix saved 443 of the 500 files, each with the expected `/Info` and 0 failed output checks, and still refuses 1 whose `/Info` is also its form dictionary. 32 integration tests
    - [x] Optional comment-author anonymisation (2026-12-05, `src-tauri/src/engines/pdf/comments.rs`; rules in §5.2, "On Strip"). A review led to the wider definition of a comment (pop-ups, any annotation whose `/T` names an author, annotations without `/Type`), dates removed from every comment, status replies, the count of comments whose text still names an author, and exact text inside measures, number formats and file specifications; a corpus file then led to the object-stream rule in §5.2, which Edit follows too. Strip corpus run with the option (`--anonymise-comments`, `scripts/labs/expected-output/pdf-strip-corpus-anonymise.txt`): the same 440 files saved as without it, 14 with comments changed (13 with authors, 1 with dates only), no comment author or date left in any copy (the same check finds them in all 14 originals), 877 of 877 rendered pages identical, no file refused for its comment text. Without the option, the run matches the one before file by file (145 copies of files with object streams now get new object streams; Strip took 8% longer in all), and so does the Edit corpus probe (443 saved). 35 integration tests
    - [x] Edit regression run over the 500-file spike corpus, in the repository (2026-12-06, `src-tauri/examples/pdf_edit_corpus.rs`, summary in `scripts/labs/expected-output/pdf-edit-corpus.txt`; it replaces the probe and shares its checking code with the Strip run, `src-tauri/examples/corpus/`). With a title in accented Latin letters, a subject of two Chinese characters and the author cleared, MetaForge saves 443 files and none that plain qpdf did not save; every copy passes an independent `qpdf --check` (435 cleanly; 8 with only warnings the original's check reports too, each with the damage note), keeps its page count, leaves its original unchanged and has the expected `/Info` (1,378 entries of the originals kept unchanged, none added), catalog XMP (214 packets replaced, with the new values and no author; the PDF/A identification of all 61 PDF/A originals kept, with the note; PDF/UA identification removed, with the note, in 3; none added) and `/ID` (334 first strings kept, each with the note; the second always new); 886 of 886 rendered pages are identical. The first runs found Edit keeping none of the entries of an `/Info` whose `/Type` is text (`(Article)`, 2 files): only a `/Type` that is a name other than `/Info` now marks another part of the document, for Strip, Edit and inspection alike (inspection no longer lists the page tree's entries as document information in the file whose `/Info` points to it); Edit and inspection also follow a `/Type` held in another object, while Strip empties an `/Info` in place only when all its values are held directly, and otherwise only drops the trailer's `/Info`. A review of the two run programs made the Edit run's checks stricter: PDF/A identification read in its namespace under any prefix, with amendment and revision; the first `/ID` required to be kept whenever Edit can keep it; `/Info` strings qpdf shows as bytes read as text; the original's author allowed in the new packet only in values of fields the request left alone; qpdf's JSON never quoted in a result. A second review narrowed the `/Type` rule to the one above (the first review's fix had made any `/Type` held in another object mark another part, so Edit dropped the entries of an `/Info` whose `/Type` points to the name `/Info` or to a missing object) and brought the run's reading closer to Edit's: white space in attribute values and CDATA sections read as XML reads them; the author also looked for as Edit escapes it, and not in the request's own values (in the new packet and in the count of uncompressed packets in a copy's bytes); a crashed worker recorded at most by where it panicked, never by its message. After each review the re-run gave the same results file by file, apart from the label of the 3 PDF/A-4 claims after the first, which now shows their revision. The original's author still occurs in 10 copies in a kept `/Info` entry, in 2 in values the new packet keeps for fields the request left alone, and in 2 in XMP Edit does not change (each with the note); the run counts these, never writing the name. 7 unit tests cover the run's own reading of packets, strings, identifiers, `/Type` and where the author may remain; 37 integration tests
    - [ ] Tauri commands and UI for PDF inspect, Strip and Edit
    - [ ] v1 PDF size cap: proposed 128 MiB (largest file tested 124.6 MB); slice 1 enforces it as `MAX_PDF_BYTES`, pending the project owner's confirmation
    - [ ] Bundle qpdf (fetch script exists; installer packaging, MSVC runtime DLLs, `THIRD-PARTY-NOTICES`)
  - [x] Implement structural verifier (`P1`) + ExifTool cross-check
    - [x] Every Strip output passes `qpdf --check` (or reports only warnings the original's check reports too, §5.2) and a re-read before it is staged: same page count, no `/Info`, none of `/Metadata`, `/PieceInfo`, `/LastModified`, `/Thumb` anywhere, the new `/ID` (checked on the written bytes), `/ADBE` base version unchanged (checks 1, 2 and 4; qpdf writes only reachable objects, which covers 3). Every Edit output passes the same checks except the Strip-specific ones, plus its expected `/Info` keys and values and the exact XMP bytes
    - [x] Check 5 (search decoded strings and streams for removed values) and 6 (ExifTool cross-check) (2026-12-06, `src-tauri/src/engines/pdf/residue.rs` and `crosscheck.rs`; rules in §5.2, "Structural Verification"). Strip and Edit run both on every copy before it is staged. The project owner decided that a removed value found in metadata structure refuses the copy as §5.2 says, that one found elsewhere gives a note naming the field and the places but never the value, and that a missing or failing ExifTool refuses the save. ExifTool runs through the sidecar launcher (`exiftool::sidecar::run_once`, which the startup probe now uses too); the engine gets it from `Qpdf::with_exiftool`. 6 new integration tests (43 M4 tests): removed values in the text pages draw (in pieces, with spacing), bookmarks, comments and form fields of a file with object streams and compressed streams, as hex and UTF-16 strings, in Cyrillic and CJK, noted and the copy saved; Strip refusing a removed value left in an XMP packet the catalog keeps under another name; comment authors found in page text when anonymising; Edit's notes with and without a PDF/A claim, with a set creation date and a value in an application-data object of its own; `/Info` entries named like catalog and page-tree entries told apart by ExifTool; no copy saved without a working ExifTool (none given, a missing program, a program that is not ExifTool). Negative controls: the tests fail without the reading of shown text, without Strip's XMP refusal, without the 7 tags set aside, with a wrong set of properties in the strict XMP comparison, and without the application-data rule. Corpus runs with both checks: the same outcomes as before, file by file (Strip 440 saved, also with `--anonymise-comments`; Edit 443); no copy refused by either check, and ExifTool agrees on every saved copy; 67 Strip copies (66 with the option) and 65 Edit copies carry a note that a removed value is still found elsewhere (counted by wording in the summaries). Strip took 771 s in all instead of 736 s (832 s instead of 721 s with the option; time figures vary by up to a third between runs) and its engine peak memory rose from 55.3 MB to 65.8 MB (Edit: 815 s instead of 742 s, 84.6 MB instead of 74.1 MB). The application-data rule came from a value found inside an application-data object of its own, which the first version reported as page text or other parts: re-run after it, the Edit run moved 6 notes, in 6 copies, from the text of pages to application data (streams a page's `/PieceInfo` leads to) and changed nothing else, and both Strip runs gave the same results file by file (Strip leaves no `/PieceInfo`). In 5 of the 39 Strip copies whose notes name "other parts of the document", those parts include dictionaries of document information Strip does not touch (pdfTeX's `/PTEX.InfoDict`, the `/Info` of merged documents on structure elements; open decision 10 in `docs/HANDOFF.md`)
  - [ ] **M4 Exit Gate:** Spike exit criteria met (or `qpdf` fallback integrated); zero `qpdf --check` errors; structural + ExifTool cross-check pass on Cyrillic/CJK/incremental/complex fixtures.
- [ ] **M5 — ExifTool Sidecar Bridge & Media Engine**
  - [ ] Implement `spawn_sidecar()` (`CREATE_NO_WINDOW`, Job Object, `-config ""`, clean env, concurrent stderr drain) + verify launcher process tree
  - [ ] Implement persistent `-stay_open` reader (random nonce, `-echo4`) + one-shot writer with temp-growth watchdog & cancellation
  - [ ] Implement `-listwf` capability table, server-side tag catalogue, `#[CSTR]` encoder, temp-copy writes, `ImageDataHash` invariant, colour/orientation-preserving image strip, container-only video strip + `-ee` residual report
  - [ ] (from M1) The bundled launcher uses ANSI Windows APIs: keep launching via ASCII short paths (`platform::ascii_path`) and pass every file name through the UTF-8 `-@` argfile with `-charset filename=utf8`, never argv
  - [ ] (from M1) Probe warns when `HKCU`/`HKLM\SOFTWARE\Perl` holds `lib`/`sitelib`/`vendorlib` or `PERL*` values (they reach the bundled Perl despite `env_clear()`)
  - [ ] **M5 Exit Gate:** Injection property tests pass; long-path (>260) + Cyrillic filename tests pass; image strip preserves decoded pixels & orientation; video strip produces honest `-ee` residual report; zero `*_original` leaks.
- [ ] **M6 — Frontend UI (Linear/Raycast Studio Experience)**
  - [ ] App shell, Dark/Light theme, drag-and-drop workspace & `FileId` sidebar
  - [ ] Overview & Privacy tab (Risk Badges, Presets, human-readable forms, Coverage Matrix drawer)
  - [ ] Timestamps tab (3-layer cards, explained rules, Sync & Normalise 1980 actions, forensic honesty note)
  - [ ] Read-only searchable/virtualized All Raw Tags tab (with control/bidi escaping)
  - [ ] Staged Before/After Diff Preview modal + Save-as-Copy / Overwrite ("cannot be undone") UX
  - [ ] (from M1) Fail-closed native WebView2 `NavigationStarting` handler: tauri-runtime-wry 2.13 lets through any navigation whose URL `url::Url` cannot parse
  - [ ] (from M1) Persist the theme preference on the Rust side: the incognito webview forgets `localStorage` on every launch
  - [ ] (from M1) Frontend unit tests (e.g. Vitest) for `visibleText` and IPC error mapping; extend `scripts/check-webview.mjs` with the XSS-payload fixture
  - [ ] **M6 Exit Gate:** Permanent XSS-payload fixture renders safely with zero execution; strict TypeScript (`tsc --noEmit`) & ESLint no-`innerHTML` pass; full manual E2E flow on Office, PDF, image, video, and audio files.
- [ ] **M7 — Packaging, Final QA & GitHub Launch**
  - [ ] Build & test **both NSIS `.exe` and `.msi`** installers on Windows (document WebView2 bootstrapper mode & unsigned SHA-256 verification)
  - [ ] Final manual real-app QA (Word, Excel, PowerPoint, Edge/Acrobat PDF, Photos, external `exiftool`)
  - [ ] (from M1, ADR-015) Keep WebView2 crash dumps on the user's computer (`IsCustomCrashReportingEnabled`): add the option to wry upstream or carry a small patch, then update the README note
  - [ ] (from M1, ADR-015) Windows Firewall test (admin; approve the UAC prompt): block all of the app's traffic, confirm every feature still works, remove the rules
  - [ ] (from M1) Installer QA from a profile/install folder with non-ANSI characters; decide what the uninstaller does with `%LOCALAPPDATA%\org.metaforge.desktop` (WebView2 keeps an `EBWebView` folder there even in incognito); ship full OFL font licence texts and a generated dependency licence list
  - [ ] Write polished `README.md` (demo screenshots/GIF, accurate comparison vs ExifCleaner/MAT2/ExifToolGUI, Coverage Matrix, security architecture, SHA-256 verification instructions)
