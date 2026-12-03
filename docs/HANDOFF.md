# Session Handoff

- **Last updated:** 2026-12-03
- **Current Milestone:** M3 — Native OOXML Engine (`.docx`, `.xlsx`, `.pptx`) + Real Office Gate — **complete, M3 exit gate passed, CI green on `main`** (LibreOffice-authored fixtures remain unverified; see "Not verified"). Next: independent M3 review pass if desired, or **M4 — PDF Corpus Spike & PDF Engine**.
- **Branch:** `main`, pushed to `origin/main`.
  - `8614f8f` `ci(m3): add Open XML SDK validation step for cleaned OOXML outputs`
  - `74210f1` `docs(m3): update PLAN.md checkboxes and session handoff`
  - `a7660d5` `test(m3): add sanitized Microsoft 365 fixtures, CI PII check, integration tests and Office gate`
  - `0f80875` `feat(m3): implement native OOXML engine, magic-byte router and M2 save integration`
  - Base M2 commit: `0c8149f` (`docs: M2 is complete with CI green`).
- **CI:** Passed on `8614f8f`, run `47208148592` on `windows-latest`, 2026-12-03 (6m10s): ESLint, `tsc` + Vite build, `scripts/check-fixture-pii.ps1`, `cargo fmt`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked` (172 tests), `cargo deny --locked check`, and Open XML SDK validation (`DocumentFormat.OpenXml 3.5.1`, `FileFormatVersions.Microsoft365`, 9/9 outputs `errors=0` and 4/4 baseline fixtures `errors=0`).

## State
- Toolchain: Rust `1.100.1` (`rust-toolchain.toml`), Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64` (SHA-256 verified in `src-tauri/resources/exiftool/`).
- Exact-pinned dependencies added in M3 (`src-tauri/Cargo.toml` + `src-tauri/Cargo.lock`, plus CI Open XML SDK validator):
  - `zip = { version = "=9.9.0", default-features = false, features = ["deflate"] }` (pure Rust `zlib-rs` deflate; no `time`, no encryption, no legacy codecs)
  - `quick-xml = { version = "=0.42.0", default-features = false }`
  - `DocumentFormat.OpenXml = "[3.5.1]"` (CI-only validator tool in `scripts/ooxml-validator/OoxmlValidator.csproj`, targeting `net8.0`)
- Verified checks (local Windows 11 / NTFS + GitHub Actions `windows-latest` run `47208148592`):
  - `npm run lint` — PASS
  - `npm run build` (`tsc --noEmit` + `vite build`) — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 text/XML entries scanned, 0 violations)
  - `cargo fmt --check` — PASS
  - `cargo clippy --all-targets --locked -- -D warnings` — PASS
  - `cargo test --locked` — **172 tests passed, 0 failed, 0 ignored**:
    - 125 unit tests in `metaforge_lib` (all 102 existing M1/M2 tests + 22 new OOXML unit tests + 1 new router unit test)
    - 28 existing M2 NTFS integration tests (`src-tauri/tests/m2_ntfs_safety.rs`)
    - 19 new M3 OOXML integration tests (`src-tauri/tests/m3_ooxml.rs`)
  - `cargo deny --locked check` — PASS (`advisories ok, bans ok, licenses ok, sources ok`)
  - Real Microsoft 365 automation open-check (`scripts/labs/check-ooxml-office.ps1` driving `src-tauri/examples/ooxml_office_gate.rs`) — **PASS 9/9 on Office build `16.0.20625`**:
    - Word (`OpenAndRepair := False`, read-only, alerts off): `word_noop.docx` (`comments=1`), `word_corporate_clean.docx` (`comments=0`, body text intact), `word_fresh_doc.docx` (`comments=1`), `word_date_only.docx` (`comments=1`), `word_tracked_anonymised.docx` (`comments=0`, `revisions=2`, all revision authors verified as `"Author"`).
    - Excel (read-only, alerts off): `excel_corporate_clean.xlsx` (`sheets=2`, `notes=0`, `A1='Metric'`, `B2='42'`), `excel_fresh_doc.xlsx` (`sheets=2`, `notes=1`, `A1='Metric'`, `B2='42'`).
    - PowerPoint (read-only, no window): `ppt_corporate_clean.pptx` (`slides=1`, `comments=0`, title and speaker note intact), `ppt_fresh_doc.pptx` (`slides=1`, `comments=1`, title and speaker note intact).
  - Open XML SDK validation (`scripts/ooxml-validator/`, `DocumentFormat.OpenXml 3.5.1`, `FileFormatVersions.Microsoft365`) — **PASS 9/9 (`files=9 failed=0 total_errors=0`)** on `windows-latest` CI run `47208148592` (plus 4/4 untouched Microsoft 365 baseline fixtures `errors=0`).

## What is done and tested in M3
- **Magic-byte + OPC router (`src-tauri/src/router.rs`) & OLE2 stream classifier (`src-tauri/src/engines/ooxml/ole2.rs`)**
  - Routes files without trusting filename extensions and without modifying `LastAccessTime` (`open_read_no_atime`).
  - Rejects ZIP + PDF polyglots (`PK\x03\x04` at offset 0 with `%PDF-` in the first 1024 bytes, `AppError::PolyglotFile`).
  - Pure-Rust read-only OLE2 CFBF directory parser distinguishes password-encrypted OOXML (`EncryptionInfo` + `EncryptedPackage`), RMS/IRM (`DRMContent`), and legacy `.doc`/`.xls`/`.ppt`.
  - Classifies OOXML main parts via `/_rels/.rels` + `[Content_Types].xml`: `.docx`/`.xlsx`/`.pptx` are `Supported`; `.docm`/`.xlsm`/`.pptm`, Strict OOXML, templates/slideshows, `.xlsb`, and digitally signed packages (`_xmlsignatures/` or signature origin rel) are `InspectOnly` and refused for writes.
- **Strict ZIP container pre-validator & order/CRC-preserving writer (`src-tauri/src/engines/ooxml/container.rs`)**
  - Pre-validates central directory, EOCD/ZIP64 EOCD, and every Local File Header before `zip::ZipArchive` reads an entry: rejects leading/trailing garbage, multi-disk archives, duplicate entry names (case-insensitive), `\`, `..`, `.`, leading `/`, `:`, NUL, non-UTF-8 names, encrypted entries, methods outside Stored/Deflate, mismatched Info-ZIP `0x7075` Unicode Path extra fields, local-vs-central mismatches, and overlapping data spans.
  - Enforces counting-reader actual-inflated byte caps (`MAX_ZIP_ENTRIES = 10_000`, `MAX_XML_PART_BYTES = 256 MiB`, `MAX_TOTAL_INFLATED_BYTES = 1 GiB`) with no compression-ratio cap (`O7`).
  - Rebuilds archives in original entry order using `ZipWriter::raw_copy_file` (no-op / untouched entries) and `ZipWriter::raw_copy_file_touch` (stripping extended-timestamp extra fields and normalising untouched entries to `1980-01-01 00:00:00` without recompressing payloads, `O2`).
- **XML security guard & W3CDTF handling (`xml_guard.rs`, `w3cdtf.rs`, `props.rs`)**
  - Accepts UTF-8 and UTF-16 LE/BE (decoded to UTF-8); rejects UTF-32, non-UTF-8/16 declared encodings, `<!DOCTYPE ...>`, and nesting depth > 256 (`T2`).
  - `OoxmlDate` handles date-only (`YYYY-MM-DD`) and minute-precision (`YYYY-MM-DDTHH:MMZ`, `YYYY-MM-DDTHH:MM±HH:MM`) W3CDTF forms alongside second/sub-second forms without inventing seconds or UTC when round-tripping untouched values, and truncates edited Word timestamps to the minute (`N2`).
  - Typed read-modify-write structs for `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml` (with `MSIP_Label_*` sensitivity-label protection), `*.rels`, and `[Content_Types].xml`, matching strictly by `(namespace URI, local name)` and preserving unknown child elements verbatim. Missing `docProps/core.xml` / `docProps/app.xml` inspect cleanly and are created cleanly if an edit sets a field.
- **Streaming story filters, broad detectors, Coverage Matrix, 4-layer cleanups & presets (`story.rs`, `detect.rs`, `presets.rs`, `mod.rs`)**
  - Streaming `quick-xml` `NsReader` -> `Writer` transforms for Word story parts (`commentRangeStart`/`commentRangeEnd`/`commentReference` + comment-only wrapper runs, `w:rsid*`, tracked-change author anonymisation + stripping both `w:date` and Microsoft 365's `w16du:dateUtc`), `word/settings.xml` (`w:rsids`, `w14:docId`, `w15:docId`), `xl/workbook.xml` (`x15ac:absPath` and empty `mc:AlternateContent` wrapper), `xl/worksheets/sheet*.xml` (`<legacyDrawing r:id="..."/>`), and `xl/drawings/vmlDrawing*.vml` (removes entire VML part only when notes-only; strips only Note shapes when form controls coexist).
  - `customXml/item*.xml` root-namespace classifier removes SharePoint/document-management metadata while preserving bibliography/citations and cover-page properties (`O11`).
  - Broad detectors (`O5`) + per-format `OoxmlCoverageMatrix` (`O4`): author/company/custom props, comments/people/authors, `rsids`/`docIds`, tracked changes (blocks Clean by default unless explicit override), cached Word fields (`AUTHOR`, `FILENAME`, `USERNAME`, `USERINITIALS`, `SAVEDBY`), Excel `absPath`/hidden sheets/PivotTable caches/external links, PowerPoint speaker notes, thumbnails, `MSIP_Label_*`/`LabelInfo.xml`, external relationships, printer settings, embedded objects, embedded media, VBA macros, and non-1980 ZIP timestamps.
  - Explicit `Corporate Clean` and `Fresh Document` presets (`O14`).
  - Full M2 save-pipeline integration (`save_ooxml_edit` -> `FileRegistry::open_verified` -> `StagedFile::create_in` -> `rewrite_ooxml_stream` -> `verify_with(verify_ooxml_staged)` -> `commit_staged_file` -> `registry.refresh_after_save` on both in-place `Ok` and `Err` with `original_after`). `inspect_ooxml_path` calls `read_os_timestamps` before reading content.
  - Typed error codes added in `src-tauri/src/error.rs` (30 total codes; 6 added in M3: `malformed_package`, `archive_limit_exceeded`, `polyglot_file`, `unsupported_format`, `tracked_changes_present`, `invalid_property`).
- **Sanitized Microsoft 365 fixtures, CI PII check & Open XML SDK CI validator (`O13`)**
  - Checked in 4 sanitized Microsoft 365 (`16.0.20625`) fixtures under `src-tauri/tests/fixtures/ooxml/` (`word_sample.docx`, `word_tracked.docx`, `excel_sample.xlsx`, `ppt_sample.pptx`) with documented checklist in `src-tauri/tests/fixtures/README.md`.
  - Added `scripts/check-fixture-pii.ps1` and `scripts/ooxml-validator/` (`.NET 8.0`, `DocumentFormat.OpenXml 3.5.1`), both running in `.github/workflows/ci.yml`.

## What is partial
- **LibreOffice-authored OOXML fixtures** were not generated because LibreOffice (`soffice`) was not installed locally (left unticked in `docs/PLAN.md`).
- No OOXML Tauri IPC commands are exposed to the frontend yet; M3 is Rust library code, fixtures, tests, and the Office/SDK verification gates (UI wiring is planned for M6).

## Not verified — do not claim these work
- **Real LibreOffice-authored OOXML files** (`soffice` not installed locally; non-standard prefixes, date-only/minute W3CDTF, and non-1980 ZIP stamps were tested via programmatic ZIP fixtures).
- **Real Excel 365 modern threaded comments** (`xl/threadedComments/threadedComment*.xml` + `xl/persons/person.xml` generated by live Excel) — relationship URIs are wired in `parts.rs` and `discover_graph`, while the checked-in `excel_sample.xlsx` exercises legacy Notes (`comments1.xml` + `vmlDrawing1.vml` + `<legacyDrawing>`).
- **Office versions other than desktop Microsoft 365 build `16.0.20625`** (e.g., Office 2016/2019/2021, Office for macOS, Office on the Web, Google Docs import).
- **Real Office-authored Strict OOXML, macro-enabled (`.docm`/`.xlsm`/`.pptm`), digitally signed, password-encrypted, or RMS-protected files** (tested via synthetic programmatic ZIP/OLE2 containers, not live Office-generated files).
- **M2 items still unverified:** FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them (`carried_streams`) and warns that it did not examine them, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
2. **A save is refused when the crash journal cannot be written** (so no untracked temp file is ever created). Confirm this is the wanted trade-off.

## Exact Next Step
1. Optionally run an independent review pass on M3 (`0f80875`..`8614f8f`), or proceed directly to **M4 — PDF Corpus Spike & PDF Engine** per `docs/PLAN.md` §5.2 and §8:
   - Read `docs/HANDOFF.md`, `docs/DECISIONS.md` (`ADR-005`, `ADR-012`), `docs/CONVENTIONS.md`, and `docs/PLAN.md` (§5.2 PDF spec & §8 M4).
   - Run the time-boxed `lopdf` corpus spike against `qpdf --check`, `catch_unwind`, raster equality, and memory budget to lock the `lopdf` vs `qpdf` fallback decision before writing production PDF code.
   - Implement `PdfEngine` (`/Info` + XMP sync edit, full-rewrite strip with `prune_objects()` & `/ID` regeneration, Cyrillic/CJK encoding, encrypted/signed/PDF-A handling) and structural + ExifTool cross-check verification.
