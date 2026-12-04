# M4 PDF Corpus Spike — lopdf

- **Date:** 2026-12-04
- **What was tested:** `lopdf 0.47.0` load → prune → save over 500 public PDFs, against the exit criteria in `docs/PLAN.md` §5.2 and ADR-008.
- **Result:** lopdf meets the load, panic and memory checks but not the raster check (6 of 723 sampled pages differ) or, strictly, the output check (1 output with a `qpdf --check` error, copied from an input that already had it). Five of the six page differences come from lopdf storing real numbers as `f32`. Under ADR-008 this means the writer behind `PdfEngine` switches to bundled qpdf.
- **Decision state:** the outcome is recorded here; the `PdfEngine` writer is not built yet. The project owner either confirms the ADR-008 fallback (qpdf as writer), or amends the raster criterion to accept lopdf with the `f32` limitation. Either way, the next step is to run the same corpus with the chosen writer before engine code is written.

## Results against the exit criteria

| # | Criterion (PLAN §5.2) | Target | Result | Met |
| --- | --- | --- | --- | --- |
| 1 | Clean load on valid unencrypted PDFs | ≥ 98% | 365 / 367 = **99.5%** | Yes |
| 2 | Escaping panics | 0 | **0** (also 0 caught by `catch_unwind`, 0 worker crashes, 0 timeouts) | Yes |
| 3 | `qpdf --check` errors on outputs | 0 | **1** (the input has the same error) | No, as written |
| 4 | Page-raster differences on sampled pages | 0 | **6** of 723 sampled pages | No |
| 5 | Peak memory | "acceptable", sets the v1 size cap | 503.7 MB peak for a 124.6 MB file; growth / file size median 5.8×, 95th percentile 24.7×, max 79.8× | Recorded; cap not set yet |

The full run output is in `scripts/labs/expected-output/pdf-corpus-spike.txt`.

### 1. Load

- lopdf loaded 497 of 500 files. The 3 it could not load are crawl files that `qpdf --check` also rejects (exit 2): "failed parsing cross reference table" once, "couldn't parse input" twice.
- "Clean" means loaded without rebuilding the cross-reference table by scanning. Of the 367 files that qpdf passes without warnings (exit 0) and that are not encrypted, 365 loaded cleanly. The 2 others are veraPDF Isartor test files for broken trailers (`isartor-6-1-4-t01-fail-a.pdf`, `-t02-`), which lopdf loads only by rebuilding the table.
- On the 98 unencrypted files that qpdf passes with warnings (exit 3), 92 loaded cleanly; the 6 others needed a rebuild.
- All 156 valid unencrypted files from the web crawl loaded cleanly.
- Rebuilt by scanning: 14 files; offsets corrected: 2. Encrypted (by lopdf or qpdf): 28.

### 2. Panics

No panic, in loading or saving, on any file. Each file ran in its own worker process with a 180-second limit, so a crash or a hang would have been counted instead of stopping the run.

### 3. `qpdf --check` on outputs

- 458 files were saved. 28 encrypted files and 11 with a rebuilt cross-reference table were not saved, because ADR-008 refuses them.
- 1 output has a `qpdf --check` error: `pdfassoc-safedocs/Dialects/Dialect-DictIsStream.pdf`. qpdf reports the same error on the input (exit 2), so lopdf did not cause it, but criterion 3 counts outputs.
- 12 outputs have warnings only, and each of their inputs already had warnings (exit 3). No output of an input without warnings has any.
- Every output reloads in lopdf's strict mode, and no page count changed.

### 4. Rasters

Pages 1, 2 and the last page of each saved file were rendered at 50 dpi with `pdftoppm` (723 pages) and compared pixel for pixel with the same pages of the input. 717 are identical; 6 differ:

| File | Pages | Cause |
| --- | --- | --- |
| `cc-main-2021-31/0000117.pdf` | 1, 2, 4 | `f32` rounding of page box sizes |
| `cc-main-2021-31/0000398.pdf` | 1 | `f32` rounding of page box sizes |
| `cc-main-2021-31/0000950.pdf` | 1 | `f32` rounding of page box sizes |
| `pdfjs/issue1293r.pdf` | 1 | a stream without `/Length`: lopdf kept 1 of its 42 bytes |

**`f32` rounding.** lopdf 0.47.0 stores every real number as `f32` (`Object::Real(f32)`; no feature changes this), so numbers keep about seven significant digits. In these three files the rounded numbers are page sizes: `/MediaBox`, `/CropBox` and `/BleedBox` values such as `595.32001 → 595.32`, `841.91998 → 841.92`, `841.67999 → 841.68` and `841.889763779528 → 841.8898`. These changes are below 0.0001 pt, but they change how the renderer lines the page up with its pixel grid: 0000398 page 1 has 19,820 of 242,190 pixels different (largest channel difference 114 of 255); the largest channel difference over the five pages is 216. Whether a reader would notice was not judged; the criterion counts any difference.

Two controls show that the rounding alone causes these differences:

- A qpdf rewrite of each input (`qpdf --qdf --object-streams=disable`, then `fix-qdf`) renders identically to the input on all five pages. Rewriting the file is not what changes the pixels.
- Copying only lopdf's rounded numbers into the input with `qpdf --update-from-json` (6, 1 and 20 objects; stream data unchanged) gives a file that renders **byte-identically to lopdf's output** on all five pages.

Content streams are kept as bytes, so the rounding only affects numbers in dictionaries and arrays. Across the 457 saved files that qpdf could convert to JSON (one could not), 49 files had at least one rounded number, 6,187 numbers in all; the largest relative change was 9.7 × 10⁻⁸, and the largest absolute change 142.4, on a coordinate above 10⁹ in a py-pdf test file (`027-cropped-rotated-scaled`).

**Stream without `/Length`.** `pdfjs/issue1293r.pdf` has a content stream whose dictionary has no `/Length`. lopdf loads it with 1 byte of its 42, and the output keeps the shortened stream.

### 5. Memory and time

- Peak working set of a worker, measured with `GetProcessMemoryInfo`: 503.7 MB for the largest file (124.6 MB). Growth while handling one file, for the 37 files of 1 MB or more: median 5.8× the file size, 95th percentile 24.7×, max 79.8× (a 2.2 MB Tika test file with attachments, `testPDF_childAttachments.pdf`, grew by 176 MB).
- The slowest file took 15.5 s for all checks (load, save, strict reload, two `qpdf --check` runs and rendering), the largest one. The whole run takes about 1.5 minutes with the default number of workers on a 20-thread machine.
- These figures are for lopdf. The v1 maximum PDF size is set after the writer is chosen, since a qpdf writer has its own memory use.

## Other findings

- **`/Size` after `prune_objects()`.** `prune_objects()` does not lower `Document::max_id`, and the writer sets the trailer's `/Size` from it. The first run gave 61 outputs whose `/Size` still counted the pruned objects, which qpdf warns about. Setting `max_id` to the highest kept object number before saving removed all 61 warnings. A lopdf writer would need this step.
- **Objects lopdf skips.** lopdf can leave out an object it fails to parse without returning an error. The harness compares the cross-reference table with the loaded objects (ignoring object streams and cross-reference streams, which lopdf consumes): 41 files have such entries, 12 of them saved. In `verapdf/.../isartor-6-1-7-t02-fail-a.pdf`, which qpdf checks without warnings, two such objects are missing, and in the output the catalog lost its `/Metadata` key and the page its `/Contents` key (the rendered page is still identical to the input's). This is the only change other than rounding that a key-by-key comparison of the 457 compared outputs found. None of those outputs refers to a missing object that its input did not already refer to.
- **Inherited errors.** The `Dialect-DictIsStream` output error above is the input's own error, written back.

### Refusal rules beyond ADR-008, if lopdf stays in the save path

Two more rules, both checked after loading, would refuse the files where lopdf lost data:

1. Refuse a file with a stream that has no `/Length`.
2. Refuse a file whose loaded objects refer to an object that is not loaded.

With both, 449 files are saved instead of 458 (9 more refused), the outputs have 0 `qpdf --check` errors, and 5 sampled pages still differ: the `f32` cases. No rule on the loaded document can catch those, because the number's original text is gone once lopdf has loaded it; 49 of the 457 compared outputs had at least one rounded number.

## Outcome under ADR-008

ADR-008 says: if lopdf fails the exit criteria, the writer behind `PdfEngine` switches to bundled qpdf. lopdf fails criterion 4, and criterion 3 as written. The cause of the criterion 4 failure is a fixed property of lopdf 0.47.0 (`f32` reals), not a bug that a save rule can work around.

What each path needs:

- **qpdf as writer (ADR-008 fallback).** Run this corpus again with qpdf writing the outputs, to confirm it meets criteria 3 and 4 and to measure its memory use. Then: choose how the app calls qpdf (bundled executable, like ExifTool), how edits reach it (for example `--update-from-json`), how both `/ID` strings are regenerated on Strip, and add qpdf to `THIRD-PARTY-NOTICES`. A qpdf Windows build of 12.4.2 or later (PLAN §5.2) has to be downloaded and checked first, which needs the project owner's approval. lopdf can still be used for reading.
- **lopdf with the `f32` limitation.** Needs the project owner to amend the raster criterion in ADR-008 and PLAN §5.2. Then: add the `max_id` step and the two refusal rules above, and document the precision limit in the README as PLAN §5.2 already plans.

## Corpus

500 files, 345.1 MB, listed in `scripts/labs/pdf-corpus-manifest.tsv` (source, path, size, SHA-256). The PDFs are third-party documents and are not in the repository.

| Source | Files | Size | Licence or terms | Why |
| --- | --- | --- | --- | --- |
| Digital Corpora CC-MAIN-2021-31-PDF-UNTRUNCATED, archive `0000.zip` | 211 | 314.0 MB | No licence of its own; refers to Common Crawl's terms of use, and the documents keep their owners' rights | Real-world files from a 2021 web crawl |
| py-pdf/sample-files | 41 | 13.9 MB | CC BY-SA 4.0 | Varied producers, metadata and encodings |
| Apache Tika PDF test documents | 56 | 7.1 MB | Apache-2.0 repository | Attachments, annotations, encryption, XFA, broken files |
| pdf.js test files (one in fifteen, plus files whose names mark a needed trait) | 81 | 4.4 MB | Apache-2.0 repository; files keep their original copyright | Real bug reports, many of them malformed |
| veraPDF corpus: file structure, permissions, security | 41 | 4.0 MB | CC BY 4.0 | PDF/A and PDF/UA structure tests |
| PDF Association pdf-differences | 37 | 1.2 MB | Apache-2.0 | Parser edge cases (unknown filters, object streams) |
| PDF Association safedocs | 26 | 0.5 MB | Apache-2.0 | Syntax dialects, Unicode passwords |
| PDF Association pdf20examples | 7 | 0.1 MB | CC BY-SA 4.0 | PDF 2.0 files, including an incremental save |

The GitHub sources are pinned to commits in `scripts/labs/fetch-pdf-corpus.mjs`. The crawl files were picked from the corpus's published per-file metadata tables (Tika and pdfinfo) so that each trait PLAN §5.2 asks for is present: signed (7), forms (10), PDF/A (18), one incremental update (10), two or more (21), LibreOffice (17), Word (15), TeX (12), CJK text (20), Cyrillic text (20), no text layer (15), malformed or not a PDF (14), encrypted (6), JavaScript (3), the three files over 20 MB (20.9, 38.1 and 124.6 MB), and 50 more at a fixed interval through the archive. A file can count for several traits. The traits come from those tables and were not checked one by one.

## Method

- **Tools:** `lopdf 0.47.0` (`default-features = false`; a dev-dependency only), Rust 1.100.1, release build; qpdf 12.3.2 and poppler `pdftoppm` 26.08.0 from MSYS2 UCRT64 (`mingw-w64-ucrt-x86_64-qpdf`, `mingw-w64-ucrt-x86_64-poppler`); Windows 11 build 26300, 20 logical processors, 31.7 GB RAM.
- **Harness:** `src-tauri/examples/pdf_corpus_spike.rs`. For each file, a worker process loads it with `Document::load_mem_with_options` under `catch_unwind`, applies ADR-008's save rules (remove `/Prev` and `/XRefStm`, `prune_objects()`, no incremental save), resets `max_id`, saves, reloads the output in strict mode and reports its peak memory. Encrypted files and files with a rebuilt cross-reference table are loaded but not saved. The driver runs `qpdf --check` on input and output, compares page counts, renders pages 1, 2 and last of both and compares them. `/ID` regeneration is part of the Strip operation, not of this round trip, and was not tested.
- **Counting:** "valid" means `qpdf --check` exit 0. Encrypted means encrypted according to lopdf or qpdf. The harness also counts streams without `/Length`, skipped objects and references to them, and shows what the extra refusal rules would change.
- **Checks outside the harness:** the `f32` controls, the key-by-key comparison of inputs and outputs, and the missing-reference count used qpdf's JSON output (`--json=2 --json-stream-data=none`) and small throwaway scripts that are not in the repository.

## Reproduce

```text
node scripts/labs/fetch-pdf-corpus.mjs <dest>
cd src-tauri
cargo run --release --locked --example pdf_corpus_spike -- <dest>/corpus <dest>/work --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe>
```

The fetch script downloads only the files in the manifest (the crawl files are read out of the remote archive with range requests: about 300 MB transferred for 314 MB of PDFs), checks each SHA-256 and writes only inside `<dest>`. `--verify-only` checks an existing copy without downloading. Results go to `<dest>/work/results.jsonl` and `<dest>/work/summary.txt`. Delete `<dest>` when it is no longer needed: the documents may contain personal data.

On the same tools, a re-run should give the same counts. Memory and time figures vary slightly between runs.

## Limits

- One machine, one run configuration.
- qpdf 12.3.2 was used as the checker; PLAN §5.2 names 12.4.2 or later for the shipped oracle.
- Rendering at 50 dpi, three pages per file, with one renderer (poppler). Higher resolutions, other pages or other renderers may find more differences.
- No ExifTool cross-check; it belongs to the engine's verification, which does not exist yet.
- 211 real-world files from one crawl archive; the rest are test suites, which are malformed more often than ordinary documents.
- The crawl trait labels come from the corpus's own metadata tables.
