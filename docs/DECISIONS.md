# Architecture Decision Log (ADRs)

Record every major architectural choice here so that later work does not accidentally undo a deliberate decision.

Status values: `LOCKED` (confirmed by the project owner / Round 3 consensus) · `SUPERSEDED`

---

## ADR-001: Hybrid Backend Engine Architecture & v1 Media Write Scope
- **Status:** `LOCKED` (Amended & confirmed by the project owner on 2026-12-02)
- **Decision:** Use **Native Rust** for Microsoft Office OOXML (`.docx`, `.xlsx`, `.pptx`), **Native Rust (`lopdf`, gated by M4 spike with `qpdf` fallback)** for PDF, **Native Rust** for OS filesystem timestamps, and **bundled ExifTool** for media.
  - **v1 Media Write Scope:** Writable images (`JPEG`, `PNG`, `WebP`, `HEIC`, `AVIF`, `TIFF`, `GIF`, `JXL`, `PSD`) = inspect + curated edit + safe strip; Video (`MP4`, `MOV`) = inspect + container-level strip with `-ee` residual report (no per-tag video edit); Audio (`MP3`, `FLAC`, `WAV`, `OGG`, `AAC`, `AIFF`), Matroska (`MKV`, `WebM`), and RAW = **inspect-only** in v1.
  - **`qpdf` Policy:** Permitted as a dev/CI test oracle from day one; becomes the bundled PDF writer only if `lopdf` fails the M4 corpus spike exit criteria.
- **Why:** ExifTool cannot write audio/MKV (`E1`), RAW writes carry high corruption risk (`E15`), and ExifTool's PDF writes use incremental updates (`P5`).

## ADR-002: 3-Layer Timestamp Inspection & Explained Repair (Signature Feature)
- **Status:** `LOCKED` (Amended & confirmed by the project owner on 2026-12-02)
- **Decision:** Keep 3-layer **inspection** (Internal Metadata + OOXML Archive Metadata + OS Filesystem). Change Layer 2 write support to **"Normalise ZIP entry timestamps to 1980-01-01"** (cut arbitrary custom ZIP dates). Replace tolerance-based mismatch alarms with per-producer precision rules and plain-English explanations (`N1`–`N3`). Always disclose in UI and README that timestamp edits change normal explorer/app display and are detectable by forensic examination (`N4`).
- **Why:** Empirical testing (`scripts/labs/office-lab.ps1`) proved Microsoft 365 writes `1980-01-01` into every ZIP entry and overwrites custom ZIP dates on next save, and Word truncates `dcterms` timestamps to the minute.

## ADR-003: Full Modern Office OOXML Suite in v1 (`.docx`, `.xlsx`, `.pptx`)
- **Status:** `LOCKED` (Confirmed 2026-12-01; routing table refined 2026-12-02)
- **Decision:** Support Transitional `.docx`, `.xlsx`, and `.pptx` for inspect/edit/clean in v1. Route by `/_rels/.rels` main-part content type with an explicit supported / inspect-only / refused table (`O12`) covering Strict OOXML, macro-enabled files, templates, `.xlsb`, signed packages, and OLE2-wrapped files (distinguishing password-encrypted vs RMS vs legacy `.doc`/`.xls`/`.ppt`).

## ADR-004: Safe-by-Default Save Model (No Session Undo in v1)
- **Status:** `LOCKED` (Amended & confirmed by the project owner on 2026-12-02)
- **Decision:** Default to **Save as Copy** (configurable suffix, default `_clean`, or Save As dialog). Provide an opt-in **Overwrite In-Place** toggle that requires an explicit **"Cannot be undone"** confirmation. **Cut Session Undo from v1** (`S3` Option A). Use the word `"deleted"`, never `"wiped"`, when describing temp-file removal (`F4`).
- **Why:** Save-as-Copy protects originals by default; cutting Undo eliminates the largest local privacy-leak surface (un-scrubbed originals sitting in `%LOCALAPPDATA%` after crashes) and avoids slow multi-GB cross-volume backup copies.

## ADR-005: Windows-First Release — Both NSIS `.exe` and `.msi` Installers (Unsigned v1)
- **Status:** `LOCKED` (Confirmed by the project owner on 2026-12-02; W6 MSI-cut proposal rejected by the project owner)
- **Decision:** Target Windows for v1, shipping **both NSIS `.exe` and `.msi`** installers (both included in M7 QA). Keep Rust abstractions cross-platform-ready for macOS/Linux in v1.1. Document the WebView2 bootstrapper mode next to offline claims (`W6`). Ship **unsigned** in v1 with published SHA-256 checksums and an honest SmartScreen README note (`W7`), protecting author privacy by avoiding a personal legal-name certificate.

## ADR-006: Sleek Modern Studio UI Aesthetic (Linear / Raycast-Inspired)
- **Status:** `LOCKED` (Confirmed 2026-12-01)
- **Decision:** Dark-first studio UI with Light mode toggle, locally bundled fonts (`W3`), semantic privacy risk badges, explained timestamp cards, read-only virtualized raw tag table (`W2`, `E2`), and a **staged Before/After Diff Preview** computed from the verified temp output (`F3`).

## ADR-007: ExifTool Windows Bundling, Provenance & Isolation
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** Bundle `exiftool.exe` + `exiftool_files/` via Tauri `bundle.resources` (`"resources/exiftool/": "exiftool/"`), fetched with `scripts/fetch-exiftool.ps1` pinned to exact version & SHA-256 from `checksums.txt`. Skip runtime SHA-256 check; use startup `-ver` probe only. Pin the newest release containing all published security fixes (≥ 13.60) and maintain a documented bump checklist. Always launch via `spawn_sidecar()` with `-config ""` first, `env_clear()` + minimal Windows env, `CREATE_NO_WINDOW`, kill-on-close Job Object, and a private empty working directory (`T3`, `E3`, `W4`).

## ADR-008: PDF Engine Trait, Mandatory Hygiene & M4 Corpus Spike
- **Status:** `LOCKED` (Round 3 consensus & owner-approved fallback, 2026-12-02)
- **Decision:** Pin `lopdf` behind a `PdfEngine` trait. Every save strips `Prev`/`XRefStm`, calls `prune_objects()`, never uses `IncrementalDocument`, regenerates `/ID` on Strip, refuses `is_encrypted() || was_encrypted()` and reconstructed xref files, and performs structural re-parse verification + ExifTool cross-check (`T1`, `P1`). Gate M4 implementation on a ≤ 1–2 day corpus spike (100–300 real-world PDFs); if `lopdf` fails exit criteria (≥ 98% valid load, 0 escaping panics, 0 `qpdf --check` errors, 0 raster diffs), switch the writer behind `PdfEngine` to bundled `qpdf` (Apache-2.0).
- **Outcome (2026-12-04):** the M4 spike (`docs/M4_PDF_SPIKE.md`) found that `lopdf 0.47.0` fails the raster criterion: it stores real numbers as `f32`, and the rounding changes rendered pages. The project owner confirmed the fallback the same day: **the writer behind `PdfEngine` is a bundled qpdf** (12.4.2, the official Windows MSVC build, fetched by `scripts/fetch-qpdf.ps1`), run as a separate program like ExifTool. The same corpus run with qpdf 12.4.2 writing met criteria 1, 2 and 4 (100% clean load, 0 crashes, 0 of 722 sampled pages differ); criterion 3 has the same single inherited error as the lopdf run, and is met by refusing any output that `qpdf --check` reports errors in. qpdf's peak memory was 74.7 MB at most, against lopdf's 503.7 MB; the v1 size cap is set with the engine design (128 MiB proposed). The save rules above that name `lopdf` calls (`prune_objects()`, `IncrementalDocument`, `is_encrypted()`) are carried over as their qpdf equivalents: a full rewrite (which keeps only objects reachable from the trailer and never appends an incremental update), refusing files that qpdf reports as encrypted or whose cross-reference table it has to rebuild, refusing writes with warnings outside a short list of harmless ones (PLAN §5.2) and outputs with `qpdf --check` errors, regenerating `/ID` on Strip, and the structural re-parse verification and ExifTool cross-check. Whether `lopdf` stays as a reader for inspection is decided with the engine design.

## ADR-009: IPC Contract — Opaque `FileId`s & Capability-Gated Commands
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** File paths never cross JS → Rust IPC. Rust ingests paths strictly from native `WindowEvent::DragDrop` and Rust-invoked dialog calls (`pick_files`/`save_file`), minting random 128-bit `FileId`s bound to `{ path, volume_serial, file_index, size, mtime }` and re-verifying file identity before every read/write. Register every app command via `tauri_build::AppManifest::commands`, allow explicitly in a single-window capability file (no `fs`, `shell`, `opener`, `http` plugins; `withGlobalTauri: false`; `incognito: true`; `on_navigation` app-origin guard) (`T4`, `W1`, `W8`).

## ADR-010: Windows In-Place File Replacement & Preservation Policy
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** In-place overwrite uses Windows **`ReplaceFileW`** (preserving Created time, explicit ACLs, `Zone.Identifier` Mark-of-the-Web, and Hidden attributes), with a documented `MoveFileEx` + security-descriptor/attribute copy fallback and user warning. Prompt before clearing/restoring Read-Only targets; warn when hard-link count > 1. Save-as-Copy carries `Zone.Identifier` as a security marker and surfaces it as an inspectable privacy finding (`F1`). Every write passes per-engine pre-replace verification (`F2`).

## ADR-011: OOXML Container & XML Mutation Contract
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** Discover OOXML parts by relationship type URI walked from `/_rels/.rels` (`O1`). Pin exact `zip` crate with `default-features = false` (deflate only, no `time`/encryption), run a custom strict central-directory pre-validator (`O3`, `O6`), bound inflated bytes via counting reader (256 MB/XML part, 1 GB total, 10,000 entries — no ratio cap, `O7`), copy untouched entries raw via `raw_copy_file` preserving entry order, and write modified entries with `1980-01-01` timestamps (`O2`). Use typed read-modify-write structs for `core.xml`, `app.xml`, `custom.xml`, `*.rels`, and `[Content_Types].xml`, and streaming `quick-xml` `NsReader` → `Writer` (matching namespace URI + local name) for story parts (`T2`).

## ADR-012: ExifTool Write Security & Process Split Contract
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** Generate the format capability table dynamically from `-listwf` (`E1`). Restrict write tag names to a server-side catalogue (`Group:Tag`, explicit denylist of `System`, `FileName`, `Directory`, `HardLink`, `SymLink`, `FilePermissions`, `FileModifyDate`, `FileCreateDate`, `Geotag`, `json`, `j`, `csv`, etc.); keep the Raw Tags table read-only (`E2`). Encode all tag writes as `#[CSTR]-Group:Tag=<escaped>` without `-ec` (`E4`). Run one persistent `-stay_open` worker (random numeric nonce, `-echo4`) for reads and one-shot processes for writes on target-volume temp copies (`-overwrite_original -XMPToolkit=`), monitored by temp-file growth watchdogs (`T5`, `E5`, `E8`, `E11`). Default image strip restores `ColorSpaceTags` and `Orientation` (`E6`).

## ADR-013: Claims, Coverage Matrix & Verification Policy
- **Status:** `LOCKED` (Round 3 consensus, 2026-12-02)
- **Decision:** Publish a per-format Coverage Matrix (`Removed` / `Detected only` / `Not examined`) in UI and README (`O4`). Never claim `"forensic"`, `"verified clean"`, or `"zero outbound"` without automated verification (`N4`, `P1`, `W8`, `S6`). Enforce real-application verification gates at the end of M3 (Microsoft 365 + Open XML SDK), M4 (`qpdf --check` + ExifTool), and M5 (pixel/orientation + ExifTool) rather than waiting until M7 (`S5`).

## ADR-014: Open-Source Licence & Third-Party Notices
- **Status:** `LOCKED` (Confirmed by the project owner on 2026-12-02)
- **Decision:** Release MetaForge under the **MIT Licence** (`LICENSE`, attributed to `MetaForge Contributors` to preserve author privacy) and ship `THIRD-PARTY-NOTICES` covering ExifTool, the bundled Perl runtime, and `qpdf` if adopted (`T3`, `S4`).

## ADR-015: WebView2 Required Diagnostic Data — Accepted, Disclosed Exception
- **Status:** `LOCKED` (Confirmed by the project owner on 2026-12-02, after the M1 network check)
- **Decision:** MetaForge itself makes no network requests and loads no remote content: CSP `connect-src` allows only IPC, the navigation guard keeps the window on the app, and there is no updater, telemetry or upload code. WebView2's optional background networking is switched off with browser flags (`--disable-background-networking --disable-component-update --disable-domain-reliability --no-pings`, wry's defaults kept). One connection remains: an HTTPS connection from the WebView2 browser process to Microsoft, made outside Chromium's network stack. It matches the required diagnostic data that Microsoft documents as always on and not app-controllable. It is accepted as the only exception and disclosed in the README and in the app. Claims stay within ADR-013: never "zero outbound" or "offline".
- **Verification:** `scripts/check-network.ps1` combines a WebView2 NetLog with process-tree TCP/UDP sampling. It allows only an HTTPS connection owned by the WebView2 browser process, and fails on anything else. On 2026-12-02 it passed on the release build, and failed as intended when the engine was made to fetch `example.com` with CSP bypassed.
- **Follow-ups (M7):** keep WebView2 crash dumps local (`IsCustomCrashReportingEnabled`; wry 0.58 does not expose it, so this needs an upstream wry option or a patch); run one Windows Firewall test (admin) with all of the app's traffic blocked, to back any "works offline" statement.
- **Rejected:** replacing WebView2 (contradicts the locked stack and is out of proportion); blocking `msedgewebview2.exe` system-wide (breaks every other app that shares the runtime); identifying the exact host first (it would refine the disclosure text but not change what the app can control).

## ADR-016: v1 PDF Size Cap — 512 MiB, With Refusals That Say Why
- **Status:** `LOCKED` (Confirmed by the project owner on 2026-12-06; open decision 1 of `docs/HANDOFF.md`)
- **Decision:** MetaForge opens PDFs of up to 512 MiB (`MAX_PDF_BYTES`; 128 MiB was proposed after the M4 spike) and refuses a larger one with a message that names the limit (`PdfTooLarge`). A save whose checks of the changed copy run out of their limits (check 5: 256 qpdf runs, 4 GiB of their output, 2 GiB of text, 2^26 places; check 6: 64 MiB of ExifTool output) is refused with a message that says so (`CheckLimitReached`), no longer as a file "too large or with too many internal parts to open safely" (`ArchiveLimitExceeded`, which stays for Office files and for qpdf's JSON when a PDF is opened). Each qpdf run of a save may take 120 s for every 128 MiB of the file, whole or begun (`Qpdf::for_file_of`; before, 120 s whatever the size), because `qpdf --check`, which every save runs on its copy, decodes every picture, JPEG ones included. The saving message says that a large file can take several minutes.
- **Measurements (2026-12-06):** synthetic files, one at a time on the development computer, through the corpus harness. At about 1 GiB: pictures compressed with Flate (1.8 times) took 20 s to strip and 20 s to edit; the same with object streams 21 s and 20 s; grey page scans 25 s and 24 s (4.4 times) or 32 s and 32 s (7.3 times); JPEG pictures (59 times, 57.6 GiB once decoded) 112 s and 114 s; the JPEG file with an incremental update 118 s and 99 s. Memory stayed small: qpdf at most 64 MB, ExifTool 37 MB, the engine 27 MB; the private folder held up to 3.0 GB (4.0 GB with object streams, which a save unpacks first), within the four times the file's size a save asks for. Timed alone on the 1 GiB JPEG file, `qpdf --check` took 92.8 s of its 120 s (the same with `--decode-level=generalized`, which `--check` does not follow), a rewrite 1.2 s, qpdf's JSON 0.4 s and ExifTool's read 0.8 s. At about 512 MiB (1,832 pages), the JPEG file took 58 s to strip and 57 s to edit, and its `qpdf --check` 52 s alone (engine 18 MB, qpdf 50 MB, private folder 1.5 GB). A text-heavy 250 MiB file (6,597 pages, 1.34 GiB of page content once decoded) ran out of check 5's limits after 104 s and was refused with the new message (engine peak 152 MB).
- **Why 512 MiB:** the rule agreed with the project owner was 1 GiB, unless files of common shapes struggle or take several minutes there, and then 512 MiB. A 1 GiB file of JPEG pictures (a common shape: scanned books, photo albums) took two minutes on a fast computer, and its check alone used 77% of qpdf's deadline, so on a slower computer its save would have failed. At 512 MiB it takes a minute here, and with the deadline scaled to the size (480 s at 512 MiB), a computer several times slower still finishes.
- **Rejected:** no cap (time, free space and the checks' limits grow without bound); 1 GiB (above); checking copies without decoding their pictures (`qpdf --check` always decodes them, and ADR-008's output check is `qpdf --check`); one long deadline for every file (a small damaged file could then hold up a save as long as a large one).

## ADR-017: Strip Removes What PDF Producers Keep Outside `/Info`
- **Status:** `LOCKED` (Confirmed by the project owner on 2026-12-06; open decision 10 of `docs/HANDOFF.md`)
- **Decision:** Besides `/Info`, XMP, application private data and page thumbnails, Strip removes the details that programs keep of the files they include, the documents they merge and the layers they make: every entry pdfTeX writes (`/PTEX.FileName`, the name of an included PDF, which can hold a folder path; `/PTEX.InfoDict`, a copy of that PDF's document information; `/PTEX.PageNumber`; and `/PTEX.Fullbanner`, pdfTeX's version, which it also writes into document information); the `/Info` that Acrobat keeps on the `/Part` or `/Document` structure element of each document it merges; and a layer's `/CreatorInfo` (the program that made it). They are removed as the other entries are, exactly or not at all: a dictionary of document information that only such entries point to is emptied, an object holding such an entry is otherwise rewritten without it, and a rewritten object that still holds text refuses the file (`INEXACT_TEXT`, as for the other entries; open decision 4) rather than being written with qpdf's encoding of that text. The document information the trailer points to is handled as before, and pdfTeX's version in it goes with it. Inspection counts these dictionaries ("Details of included files, merged documents or layers"), Edit keeps them and its note about other metadata names them, and Strip's output check refuses a copy that still has one. Check 5's other notes stay notes: dates of links, signatures and attached files, alternative text, web addresses, and names in the text of pages, bookmarks and comments. No option to refuse such copies was added.
- **Corpus (2026-12-06, on `c630832`):** 18 of the 482 files inspected in the M4 spike corpus hold such details: pdfTeX's entries in 8 (58 objects), a layer's `/CreatorInfo` in 7 (10) and a structure element's `/Info` in 3 (3). Strip saves 15 of them, and none of the 15 copies keeps one (the corpus run's own check and a search of four copies through qpdf). Of the other 3, one is encrypted and one refused by the text rule, as before, and one is newly refused: its two layers keep `/CreatorInfo`, and their names are text. One file refused before is now saved: pdfTeX had kept a copy of the document information of each figure it included, with titles in text, which Strip rewrote to remove their dates and producers; those copies now go whole. So Strip still saves 440 of the 500 files, and the text rule still refuses 5. The notes saying that a removed value is still found in other parts of the document dropped from 55 in 39 copies to 48 in 34: the 5 copies whose notes named such dictionaries lost those notes (4 saved without them, 1 now refused). 65 copies (64 with comment anonymisation) carry a note that a removed value is still found elsewhere, against 68 (67) before, and 879 of 879 rendered pages are identical. Edit gives its note about other metadata with 63 copies instead of 57 and is otherwise unchanged.

---

## Round 2 Review (`docs/PLAN_REVIEW.md`) Disposition Record

Every finding ID from Round 2 has been explicitly ruled on below (`Accept`, `Reject`, or `Defer`):

| IDs | Ruling | Notes / Resolution |
| --- | --- | --- |
| **Blockers:** `N1`, `N2`, `E1`, `E2`, `O1`, `O3`, `P1`, `F1` | **Accept (all 8)** | Folded into `PLAN.md` §5 & ADRs 001, 002, 008, 010, 011, 012, 013. |
| **Trade-offs:** `T1`–`T5` | **Accept (all 5)** | `T1` refined to 100–300 curated PDFs in ≤ 1–2 days; `T5` undo cap moot after `S3` cut. |
| **Timestamps & NTFS:** `N3`–`N11` | **Accept (all 9)** | Folded into `PLAN.md` §5.4 and M2 exit criteria. |
| **Tauri & Windows:** `W1`–`W5`, `W7`–`W11` | **Accept (10)** | `W5` resolved by cutting Undo + startup temp sweep; `W7` unsigned + SHA-256 (confirmed by the project owner). |
| `W6` (drop `.msi` installer; document WebView2 mode) | **Reject** (`.msi` cut) / **Accept** (WebView2 note) | The project owner explicitly chose to ship **both NSIS `.exe` and `.msi`** in v1 (ADR-005). WebView2 bootstrapper mode will be documented. |
| `W12` (OS file associations) | **Defer** | Out of v1; deferred to v1.1+. |
| **OOXML:** `O2`, `O4`–`O14` | **Accept (all 12)** | Exact preset table (`O14`) added to `PLAN.md` §5.1; `O13` fixture policy added to `CONVENTIONS.md`. |
| **PDF:** `P2`–`P6` | **Accept (all 5)** | Folded into `PLAN.md` §4 and §5.2. |
| **ExifTool:** `E3`–`E15` | **Accept (all 13)** | Folded into `PLAN.md` §5.3 and ADR-012. |
| **Save & FS:** `F2`–`F7` | **Accept (all 6)** | `F3` stages once and commits the verified temp file (intent confirm first for files > 50 MB); `F4` resolved via `S3` Option A (no Undo in v1). |
| **Scope & Process:** `S1`, `S3` (Option A), `S4`–`S7` | **Accept (6)** | Folded into `PLAN.md` §1, §2, §8 and `CONVENTIONS.md`. |
| `S2` (Scope cut table) | **Accept (except MSI row)** | All cuts accepted except keeping `.msi` alongside NSIS per the project owner's decision (`W6` / ADR-005). |
