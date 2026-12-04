# Session Handoff

- **Last updated:** 2026-12-04
- **Current Milestone:** M4 — PDF Corpus Spike & PDF Engine — **spike run, decision pending.** lopdf `0.47.0` was run over 500 public PDFs (`docs/M4_PDF_SPIKE.md`). It meets the load, panic and memory checks but not the raster check, because it stores real numbers as `f32`. Under ADR-008 this means the writer behind `PdfEngine` switches to bundled qpdf. No engine code exists yet.
- **Branch:** `main`. `origin/main` is at `be95c10` (M3 complete; CI run `47247288091` green). Two commits are local until the project owner approves a push:
  - (this commit) `docs(m4): record the lopdf corpus spike results and make the corpus reproducible`
  - `c633a61` `test(m4): add the PDF corpus spike harness for the lopdf decision`
- **M3:** complete (2026-12-04); see `docs/PLAN.md` M3 and the git history for the three review rounds. Its open items (LibreOffice fixtures, the "Not verified" list below) are unchanged.

## State
- Toolchain: Rust `1.100.1`, Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64`. New for M4: qpdf `12.3.2` and poppler `pdftoppm` `26.08.0` from MSYS2 UCRT64 (`C:\msys64\ucrt64\bin`), used by the spike only.
- Dependencies: `lopdf =0.47.0` (`default-features = false`) and the `Win32_System_ProcessStatus` feature of `windows-sys` are **dev-dependencies only**, for the spike example. The app does not use them. `cargo deny` passes with them.
- Verified locally on this commit (Windows 11 build 26300):
  - `npm run lint` — PASS (the new `fetch-pdf-corpus.mjs` is linted too)
  - `npm run build` — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 entries, 0 violations)
  - `cargo fmt --check` — PASS
  - `cargo clippy --all-targets --locked -- -D warnings` — PASS (includes the spike example)
  - `cargo test --locked` — 207 passed, 0 failed (149 unit, 28 M2, 30 M3)
  - `cargo deny --locked check` — PASS
  - `node scripts/labs/fetch-pdf-corpus.mjs <dest> --verify-only` — 500/500 files present with the manifest's SHA-256. Earlier the same day, a fresh download of the 289 GitHub files at the pinned commits matched the manifest, and two crawl files fetched again by range request were byte-identical.
  - `cargo run --release --locked --example pdf_corpus_spike` over the corpus — finished in about 1.5 minutes; its summary is `scripts/labs/expected-output/pdf-corpus-spike.txt`.

## What the spike found (details in `docs/M4_PDF_SPIKE.md`)
- **Criterion 1, clean load:** 365/367 = 99.5% (target ≥ 98%). Met.
- **Criterion 2, panics:** 0 escaping, 0 caught, 0 crashes or timeouts. Met.
- **Criterion 3, `qpdf --check` on outputs:** 1 error, on `Dialect-DictIsStream.pdf`, whose input has the same error. Not met as written.
- **Criterion 4, rasters:** 6 of 723 sampled pages differ. Five are from `f32` rounding of page-box sizes (for example `841.889763779528 → 841.8898`); two controls show the rounding alone reproduces lopdf's output exactly, and a qpdf rewrite does not change the pixels. One is a stream without `/Length` that lopdf cut from 42 bytes to 1. Not met.
- **Criterion 5, memory:** peak 503.7 MB for a 124.6 MB file; growth per file size median 5.8×, 95th percentile 24.7×, max 79.8×. Recorded; the v1 size cap waits for the writer choice.
- **Also found:** `prune_objects()` leaves `max_id` alone, so `/Size` is wrong unless reset (fixed in the harness); lopdf can skip an object it cannot parse without an error, and the save then drops references to it (one veraPDF test file lost `/Metadata` and `/Contents`). Two refusal rules (stream without `/Length`; reference to an object not loaded) would remove those losses if lopdf stays in the save path; they cannot catch the `f32` cases.

## Where things are
- `docs/M4_PDF_SPIKE.md` — the report: results, controls, corpus sources and licences, method, how to reproduce, limits.
- `src-tauri/examples/pdf_corpus_spike.rs` — the harness (worker process per file, `qpdf --check`, page counts, `pdftoppm` renders, memory).
- `scripts/labs/fetch-pdf-corpus.mjs` + `scripts/labs/pdf-corpus-manifest.tsv` — download and SHA-256 check of the 500 files at pinned commits; `scripts/labs/README.md` explains both.
- The corpus itself (third-party documents, 345 MB) is outside the repository, in a `metaforge-pdf-corpus` folder in the project owner's user profile, with the spike's outputs and renders. **Never commit anything from it.** Delete it when M4 no longer needs it; the fetch script can rebuild it.

## Not verified — do not claim these work
- Anything about a qpdf writer: the corpus has not been run with qpdf writing the outputs. The only qpdf rewrites tested are the three control files.
- `/ID` regeneration, `/Info` and XMP edits, Cyrillic/CJK strings, signed and PDF/A handling: these belong to the engine, which does not exist yet.
- The ExifTool cross-check for PDFs.
- Rendering at other resolutions, pages other than 1, 2 and last, and renderers other than poppler.
- qpdf 12.4.2 or later (PLAN §5.2); only 12.3.2 was used.
- M3 items still unverified: Word and PowerPoint gate outputs opened by hand; real documents beyond the checked-in fixtures cleaned and opened in Office; other kinds of damage Office may repair quietly; real LibreOffice-authored OOXML; real Excel 365 threaded comments; Office builds other than `16.0.20625`; real Strict, macro-enabled, signed, encrypted or RMS files.
- M2 items still unverified: FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **PDF writer.** ADR-008's fallback applies: qpdf writes, lopdf may still read. The alternative is to amend the raster criterion (ADR-008 and PLAN §5.2) and keep lopdf with the `f32` limit documented. A qpdf writer also needs approval to download a qpdf Windows build (12.4.2 or later, Apache-2.0) to bundle.
2. **Push** `c633a61` and this commit.
3. **Unused files in Fresh Document.** Only Corporate Clean removes files the document does not use. Should Fresh Document remove them too?
4. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them and warns, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
5. **A save is refused when the crash journal cannot be written.** Confirm this is the wanted trade-off.

## Exact Next Step
1. Get the project owner's decision on the PDF writer (ADR-008; read `docs/M4_PDF_SPIKE.md` first).
2. If qpdf (the ADR-008 fallback): with approval, download and check a qpdf Windows build of 12.4.2 or later; add a qpdf-writer mode to `pdf_corpus_spike.rs` (full rewrite, no incremental update, with the same checks) and run the corpus again against criteria 3–5; set the v1 PDF size cap from the measured memory; then design `PdfEngine` around it (how edits reach qpdf, regenerating both `/ID` strings on Strip, `THIRD-PARTY-NOTICES`).
3. If lopdf with an amended criterion: add the `max_id` reset and the two refusal rules to the engine's save path, document the `f32` limit in the README, and start `PdfEngine` on lopdf.
4. With approval, push `main` and confirm CI is green.
