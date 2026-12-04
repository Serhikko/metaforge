# Session Handoff

- **Last updated:** 2026-12-04
- **Current Milestone:** M4 — PDF Corpus Spike & PDF Engine — **spike done, writer decided: qpdf.** lopdf `0.47.0` failed the raster criterion (`f32` reals). The project owner confirmed ADR-008's fallback on 2026-12-04, and the same 500 PDFs were run with qpdf 12.4.2 writing the outputs: it meets the criteria with the refusal rules now in PLAN §5.2. No engine code exists yet; the next step is the `PdfEngine` design.
- **Branch:** `main`. `origin/main` is at `2358f9e`; CI run `47264226966` ("Windows checks") passed on it on 2026-12-04. The M4 spike commits on it:
  - `2358f9e` `fix(m4): apply the review of the qpdf writer mode and the qpdf fetch script`
  - `6ad6614` `test(m4): run the PDF corpus with qpdf as the writer and record the decision`
  - `e1f5fd7` `docs(m4): record the lopdf corpus spike results and make the corpus reproducible`
  - `c633a61` `test(m4): add the PDF corpus spike harness for the lopdf decision`
  - This commit (docs only, records the push and CI) is local until the project owner approves a push.
- **M3:** complete (2026-12-04); see `docs/PLAN.md` M3 and the git history for the three review rounds. Its open items (LibreOffice fixtures, the "Not verified" list below) are unchanged.

## State
- Toolchain: Rust `1.100.1`, Node.js `v24.16.0`, `cargo-deny 0.22.2`, ExifTool `13.64`. For M4: the official qpdf `12.4.2` Windows build, installed by `pwsh -File scripts/fetch-qpdf.ps1` into the gitignored `src-tauri/resources/qpdf/` (SHA-256 pinned; re-run it on a fresh clone); qpdf `12.3.2` and poppler `pdftoppm` `26.08.0` from MSYS2 UCRT64 (`C:\msys64\ucrt64\bin`), used by the spike only.
- Dependencies: `lopdf =0.47.0` (`default-features = false`) and the `Win32_System_ProcessStatus` feature of `windows-sys` are **dev-dependencies only**, for the spike example. The app does not use them.
- The spike harness has a qpdf-writer mode: `--writer qpdf [--writer-qpdf <qpdf.exe>] [--writer-arg <option>]...`. The worker checks encryption with `qpdf --is-encrypted`, runs `qpdf <options> <in> <out>`, with one 150-second limit for both qpdf runs (shorter than the driver's 180 s, so a hanging qpdf is stopped by the worker and never outlives it), measures the qpdf process's peak memory, refuses a write that rebuilt the cross-reference table, records qpdf's warning lines and, for a failed write, qpdf's own reason, and reloads the output with lopdf in strict mode. Every warning line is sorted into a short "harmless" list (without "object has offset 0") or the rest; the summary shows what each refusal rule would leave.
- A review of the qpdf mode and `scripts/fetch-qpdf.ps1` (six findings, each confirmed by a reproduction) led to `2358f9e`: "object has offset 0" removed from the harmless list (qpdf reads such an object as null, even when it is in the file), warnings classified over all lines instead of the first 60, nested time limits, qpdf's fatal message kept, and both fetch scripts now delete their version marker before reinstalling and read an empty marker without failing.
- Verified locally on `2358f9e` (Windows 11 build 26300):
  - `npm run lint` — PASS; `npm run build` — PASS
  - `scripts/check-fixture-pii.ps1` — PASS (4 archives, 98 entries, 0 violations)
  - `cargo fmt --check` — PASS; `cargo clippy --all-targets --locked -- -D warnings` — PASS (includes the spike example)
  - `cargo test --locked` — 207 passed, 0 failed (149 unit, 28 M2, 30 M3)
  - `cargo deny --locked check` — PASS
  - `pwsh -File scripts/fetch-qpdf.ps1` — installed qpdf 12.4.2 after the SHA-256 check (292 files, 83.3 MB)
  - The spike over the corpus with the fixed harness: qpdf writer with `--stream-data=preserve` (`scripts/labs/expected-output/pdf-corpus-spike-qpdf.txt`) and with default stream handling; lopdf again with the new summary labels (`pdf-corpus-spike.txt`; same counts as `e1f5fd7`'s run, slowest file 15.9 s instead of 15.5 s; the fixes do not touch lopdf mode)
  - The fixed worker on synthetic files: an offset-0 file and a file with 200 harmless warnings before a length warning are both classified "other"; a file without a header and a mistyped `--writer-arg` record qpdf's reason. A qpdf that hangs was not tried with the fixed code.
  - `scripts/fetch-qpdf.ps1` and `scripts/fetch-exiftool.ps1` with their tools installed: "already installed"; `fetch-qpdf.ps1` with an empty marker: goes on to reinstall

## What the qpdf run found (details in `docs/M4_PDF_SPIKE.md`)
- Configuration recorded: `--stream-data=preserve` (`scripts/labs/expected-output/pdf-corpus-spike-qpdf.txt`); a second run with qpdf's default stream handling gave the same criteria results.
- **Criterion 1:** 367/367 = 100%. **Criterion 2:** 0 qpdf crashes, 0 worker crashes, 0 timeouts, 0 panics in the lopdf reload. **Criterion 4:** 0 of 722 sampled pages differ, including the four files lopdf changed.
- **Criterion 3:** 1 output error, the same inherited `Dialect-DictIsStream.pdf` error as in the lopdf run (qpdf writes it with exit 0; only `--check` sees it). Refusing outputs with `--check` errors makes it 0.
- **Object-graph comparison** of 457 outputs with their inputs (outside the harness): 0 numbers changed, 0 of 26,473 decoded streams differ; 1 catalog XMP stream written decoded; 1 `/Extensions/ADBE/BaseVersion` rewritten (`/1.7` → `/1.5`), which `--min-version=1.7.5` avoids. The default stream handling re-encodes 710 streams in 7 files, so the engine uses `--stream-data=preserve`.
- **Warnings:** 20 writes printed warnings, all from inputs `--check` also warns about; 11 only harmless ones; 9 others: 5 where qpdf changed or guessed data (for example a stream "treated as empty"), and 4 with "object has offset 0", which the review showed can hide a dropped object (in these 4 files the object does not exist, so nothing was lost). Refusing those 9 and outputs with errors leaves 448 of 458 saved, with 0 errors and 0 differing pages.
- **Memory:** qpdf peak 74.7 MB at most (lopdf: 503.7 MB); 25.7 MB for the 124.6 MB file. Proposed v1 size cap: 128 MiB (open).
- **Notes for the engine** (end of `docs/M4_PDF_SPIKE.md`): exit codes and partial outputs, `/ID` (qpdf keeps the first string and derives the second from the time and output path), `--remove-info` keeping `/ModDate`, edits through `--update-from-json` (whole-object replacement, keep `/Size`, `u:`/`b:` strings, exact number text), encryption checks, packaging (separate program in a job object, MSVC runtime DLLs next to `qpdf.exe`, `THIRD-PARTY-NOTICES` list, signature checks on upgrade).

## Where things are
- `docs/M4_PDF_SPIKE.md` — the report: both runs, controls, the object-graph comparison, notes for the engine, corpus sources and licences, method, how to reproduce, limits.
- `src-tauri/examples/pdf_corpus_spike.rs` — the harness (worker process per file, lopdf or qpdf as writer, `qpdf --check`, page counts, `pdftoppm` renders, memory).
- `scripts/fetch-qpdf.ps1` — download, SHA-256 check and install of qpdf 12.4.2 into `src-tauri/resources/qpdf/` (gitignored).
- `scripts/labs/fetch-pdf-corpus.mjs` + `scripts/labs/pdf-corpus-manifest.tsv` — download and SHA-256 check of the 500 files at pinned commits; `scripts/labs/README.md` explains both runs.
- The corpus itself (third-party documents, 345 MB) is outside the repository, in a `metaforge-pdf-corpus` folder in the project owner's user profile, with the spike's outputs and renders. **Never commit anything from it.** Delete it when M4 no longer needs it; the fetch script can rebuild it.

## Not verified — do not claim these work
- Edits, Strip and `/ID` replacement with qpdf: only tested on synthetic files with qpdf 12.3.2 (and the `/ADBE` case with 12.4.2 on one file). The corpus run was a plain rewrite.
- `qpdf --check` on the qpdf outputs comes from the same qpdf that wrote them; the independent checks are lopdf's strict reload and poppler's rendering, and the object-graph comparison uses qpdf's own reading.
- Which MSVC runtime DLLs `qpdf.exe` needs at minimum (the zip ships eight); the exact versions of the libraries linked into `qpdf30.dll`; the GPG and Sigstore signatures of the 12.4.2 checksum file (checked during research only, not by the fetch script).
- `/Info` and XMP edits, Cyrillic/CJK strings in real files, signed and PDF/A handling: these belong to the engine, which does not exist yet.
- The ExifTool cross-check for PDFs.
- Rendering at other resolutions, pages other than 1, 2 and last, and renderers other than poppler.
- M3 items still unverified: Word and PowerPoint gate outputs opened by hand; real documents beyond the checked-in fixtures cleaned and opened in Office; other kinds of damage Office may repair quietly; real LibreOffice-authored OOXML; real Excel 365 threaded comments; Office builds other than `16.0.20625`; real Strict, macro-enabled, signed, encrypted or RMS files.
- M2 items still unverified: FAT32 / exFAT / network shares, real Controlled Folder Access denial, real OneDrive online-only file, real sync client attributes, and compiling `platform/unix.rs`.

## Open decisions for the project owner
1. **v1 PDF size cap.** Proposed 128 MiB (the largest file tested is 124.6 MB); confirm or change with the engine design.
2. **lopdf as a reader.** Whether lopdf stays as a read-only inspector or qpdf's JSON does all reading; decided with the engine design.
3. **Unused files in Fresh Document.** Only Corporate Clean removes files the document does not use. Should Fresh Document remove them too?
4. **Other named data streams on in-place overwrite.** `ReplaceFileW` keeps every named stream of the original. MetaForge lists them and warns, but does not remove them. Should Overwrite offer to remove streams other than the download marker?
5. **A save is refused when the crash journal cannot be written.**
6. **Push** this docs-only commit. Confirm this is the wanted trade-off.

## Exact Next Step
1. Design `PdfEngine` around the qpdf writer (PLAN §5.2 save rules; "Notes for the engine" in `docs/M4_PDF_SPIKE.md`): the sidecar runner (job object, temp output, exit codes, warning templates), the read path (qpdf JSON with exact number text, or lopdf), Strip and Edit as `--update-from-json` patches, both `/ID` strings replaced on Strip, `/ADBE` kept with `--min-version`, and the size cap.
2. Bundle qpdf: decide which DLLs ship (check with `dumpbin /dependents`), add the installer resources, and write the `THIRD-PARTY-NOTICES` entries.
