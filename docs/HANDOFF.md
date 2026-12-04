# Session Handoff

- **Last updated:** 2026-12-04
- **Current Milestone:** M4 — PDF Corpus Spike & PDF Engine — **engine slice 1 done: inspection and Strip through qpdf.** The spike chose qpdf 12.4.2 as writer (ADR-008 fallback, confirmed by the project owner). `src-tauri/src/engines/pdf/` now inspects PDFs and strips their metadata with the PLAN §5.2 save rules; Edit, the remaining verifier checks, the Tauri commands/UI and the qpdf bundling are still to do.
- **Branch:** `main`. `origin/main` is at `0db1499` (CI run on `2358f9e` green; `0db1499` is docs only). Local commits not yet pushed (each push needs the project owner's approval):
  - `234d220` `chore(security): scan for secrets and personal data before every commit and in CI`
  - this commit: `feat(m4): inspect and strip PDFs through the bundled qpdf`
- **M3:** complete (2026-12-04). Its open items (LibreOffice fixtures, the "Not verified" list below) are unchanged.

## State
- Toolchain: Rust `1.100.1`, Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64`, qpdf `12.4.2` (official Windows build, installed by `pwsh -File scripts/fetch-qpdf.ps1` into the gitignored `src-tauri/resources/qpdf/`; re-run it on a fresh clone, or the M4 tests are skipped locally).
- **Security rules (2026-12-04):** the project owner's rules are in `docs/CONVENTIONS.md` §2 ("Secrets & Git Hygiene"). `scripts/check-secrets.ps1` scans every tracked text file for credentials, user-profile paths and email addresses and checks that commits use a GitHub noreply address; run it before every commit and push (CI runs it too). Stage named files only.
- **PDF engine, slice 1** (`src-tauri/src/engines/pdf/`):
  - `qpdf.rs` — the only way MetaForge starts qpdf: no shell, cleared environment (`platform::child_process_env`, shared with ExifTool), no console window, a kill-on-close job object that also caps qpdf at 1 GiB of memory, a 120 s deadline per run, capped output. qpdf's working folder is MetaForge's private temp folder and it is given bare file names of private copies, so no user folder or Windows user name reaches its arguments, its messages or its `/ID` hash. `judge` reads every message line: exit 2 is refused (as encrypted on "invalid password"); a rebuilt cross-reference table or any warning outside the harmless list makes the file "needs repair".
  - `json.rs` — qpdf's JSON v2 as a tree whose leaves stay exact JSON text (`serde_json` `raw_value` feature, not `arbitrary_precision`), so `612.50` goes back as `612.50`; whole-object replacement documents for `--update-from-json`; nesting deeper than 64 is refused.
  - `mod.rs` — `inspect_pdf` / `inspect_pdf_reader` return a `PdfReport` (version, pages, encrypted, needs repair, `/Info` entries with text decoded, `/ID`, XMP, per-object metadata, `/PieceInfo`, thumbnails, comment authors, form values, signature, attachments, scripts, hidden layers, PDF/A output intent). `save_pdf_strip` copies the verified original into a private file (size cap 128 MiB, magic-byte router incl. polyglot refusal, free-space check), refuses encrypted, damaged, and signed-unless-confirmed files, removes `/Info` and every `/Metadata`, `/PieceInfo`, `/LastModified`, `/Thumb` entry via `--update-from-json`, writes with `--stream-data=preserve --deterministic-id` (plus `--min-version` for a newer `/Extensions/ADBE`), replaces the second `/ID` string in place with random bytes (the first is MetaForge's random value), runs `qpdf --check` and a re-read on the private output, then copies it into a staged file beside the original, compares it byte for byte and commits through the M2 pipeline. The outcome's warnings say what Strip keeps (comments' authors, form values, attachments, scripts, hidden layers, pictures' own metadata, a lost PDF/A claim, a broken signature).
  - New errors: `PdfEncrypted`, `PdfDamaged`, `PdfSigned`, `PdfToolUnavailable`, `PdfToolFailed`. `safety::staging::PrivateTempFile` holds private copies (deleted on drop, swept at start-up by name pattern).
  - Not wired to Tauri commands or the UI yet (the OOXML engine is not either).
- Verified locally on this commit (Windows 11 build 26300):
  - `cargo fmt --check` — PASS; `cargo clippy --all-targets --locked -- -D warnings` — PASS
  - `cargo test --locked` — 232 passed, 0 failed (163 unit, 28 M2, 30 M3, 11 M4 with the real qpdf 12.4.2)
  - `cargo deny --locked check` — PASS
  - The M4 tests use synthetic, fictional PDFs built by the test: rich document (every metadata kind, Cyrillic and CJK titles), incremental update, object and cross-reference streams (made by qpdf), `/ADBE` 1.7 extension level 3 on a 1.6 header, encrypted with and without a user password, damaged cross-reference table, signature field, non-PDF and ZIP+PDF polyglot, missing qpdf. They check that the original is unchanged, the output passes an independent `qpdf --check`, the author's name is gone from the output bytes, content bytes and number text are unchanged, both `/ID` strings are new and differ between two runs, in-place save keeps the registry entry usable, and the private folder is left empty.

## Not verified — do not claim these work
- qpdf stopped by the deadline or the memory cap: neither was triggered in a test (no hanging or memory-hungry input was built).
- Strip on the 500-file spike corpus or on real documents (only synthetic files so far); signed real documents, real PDF/A files, real encrypted files from other writers.
- Checks 5 and 6 of the structural verifier (search for removed values in decoded strings and streams; ExifTool cross-check).
- The qpdf fetch step in CI (added in this commit; the script has only run locally so far).
- Which MSVC runtime DLLs `qpdf.exe` needs at minimum; the versions of the libraries linked into `qpdf30.dll`; the GPG and Sigstore signatures of the 12.4.2 checksum file.
- Rendering at other resolutions, pages other than 1, 2 and last, and renderers other than poppler (spike).
- M3 items still unverified: Word and PowerPoint gate outputs opened by hand; real documents beyond the checked-in fixtures cleaned and opened in Office; other kinds of damage Office may repair quietly; real LibreOffice-authored OOXML; real Excel 365 threaded comments; Office builds other than `16.0.20625`; real Strict, macro-enabled, signed, encrypted or RMS files.
- M2 items still unverified: FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Where things are
- `src-tauri/src/engines/pdf/` — the engine (`mod.rs`, `qpdf.rs`, `json.rs`); `src-tauri/tests/m4_pdf.rs` — its integration tests.
- `docs/M4_PDF_SPIKE.md` — the spike report and "Notes for the engine", which slice 1 follows.
- `src-tauri/examples/pdf_corpus_spike.rs`, `scripts/labs/` — the spike harness and corpus scripts. The corpus itself (third-party documents) is outside the repository in the project owner's user profile; **never commit anything from it.**
- `scripts/fetch-qpdf.ps1`, `scripts/check-secrets.ps1`.

## Open decisions for the project owner
1. **v1 PDF size cap.** Slice 1 enforces the proposed 128 MiB (`MAX_PDF_BYTES`); confirm or change.
2. **lopdf as a reader.** Slice 1 reads only through qpdf's JSON (untrusted files parsed outside MetaForge's process, no `f32`); lopdf stays a dev-dependency of the spike harness. Confirm, or ask for lopdf as an in-process inspector.
3. **Signed PDFs.** Slice 1 refuses to strip a signed PDF unless the caller confirms (`allow_breaking_signature`), then says the copy's signature is no longer valid. Confirm this is the wanted behaviour.
4. **Unused files in Fresh Document.** Only Corporate Clean removes files the document does not use. Should Fresh Document remove them too?
5. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them and warns, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
6. **A save is refused when the crash journal cannot be written.** Confirm this is the wanted trade-off.
7. **Push** `234d220` and the engine commit(s).

## Exact Next Step
1. PDF Edit: `/Info` + XMP sync through `--update-from-json` (`u:` strings, PDF/A identification kept with a warning), then the optional comment-author anonymisation.
2. Verifier checks 5 and 6, then run Strip over the spike corpus as a regression check (outputs refused vs saved, `--check`, rasters).
3. Bundle qpdf (DLL list via `dumpbin /dependents`, installer resources, `THIRD-PARTY-NOTICES`), then Tauri commands for PDF inspect/strip.
