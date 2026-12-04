# M4 PDF Corpus Spike — lopdf, then qpdf

- **Date:** 2026-12-04
- **What was tested:** the same 500 public PDFs, against the exit criteria in `docs/PLAN.md` §5.2 and ADR-008, first with `lopdf 0.47.0` as the writer (load → prune → save), then with qpdf 12.4.2 as the writer (a full rewrite by the `qpdf` program).
- **Result, lopdf:** meets the load, panic and memory checks but not the raster check (6 of 723 sampled pages differ) or, strictly, the output check (1 output with a `qpdf --check` error, copied from an input that already had it). Five of the six page differences come from lopdf storing real numbers as `f32`. Under ADR-008 this means the writer behind `PdfEngine` switches to bundled qpdf.
- **Result, qpdf:** meets the load, crash and raster checks (100% clean load, 0 crashes, 0 of 722 sampled pages differ, 0 numbers changed). The output check has the same single error, copied from its input; refusing any output that `qpdf --check` reports errors in removes it. Peak memory of the qpdf process: 74.7 MB at most, 25.7 MB for the 124.6 MB file.
- **Decision state:** on 2026-12-04 the project owner confirmed the ADR-008 fallback: qpdf is the writer (ADR-008 outcome in `docs/DECISIONS.md`). The `PdfEngine` is not built yet; the notes at the end of this file are input for its design. The v1 size cap is still open (proposal under "Memory and time" in the qpdf part).

## Results against the exit criteria

| # | Criterion (PLAN §5.2) | Target | lopdf 0.47.0 | qpdf 12.4.2, `--stream-data=preserve` |
| --- | --- | --- | --- | --- |
| 1 | Clean load on valid unencrypted PDFs | ≥ 98% | 365 / 367 = **99.5%**: met | 367 / 367 = **100%**: met |
| 2 | Escaping panics | 0 | **0** (also 0 caught by `catch_unwind`, 0 worker crashes, 0 timeouts): met | **0** qpdf crashes, 0 worker crashes, 0 timeouts, 0 panics in the lopdf reload of the outputs: met |
| 3 | `qpdf --check` errors on outputs | 0 | **1** (the input has the same error): not met as written | **1**, the same file and error; **0** when outputs with `--check` errors are refused: met with that rule |
| 4 | Page-raster differences on sampled pages | 0 | **6** of 723 sampled pages: not met | **0** of 722: met |
| 5 | Peak memory | "acceptable", sets the v1 size cap | 503.7 MB peak for a 124.6 MB file; growth / file size median 5.8×, 95th percentile 24.7×, max 79.8× | qpdf process: max 74.7 MB (a 2.2 MB file), 25.7 MB for the 124.6 MB file; peak / file size median 4.3×, 95th percentile 16.6×, max 33.8× |

The full run outputs are in `scripts/labs/expected-output/pdf-corpus-spike.txt` (lopdf) and `pdf-corpus-spike-qpdf.txt` (qpdf).

## lopdf in detail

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
- The slowest file took 15.5–15.9 s in two runs for all checks (load, save, strict reload, two `qpdf --check` runs and rendering), the largest one. The whole run takes about 1.5 minutes with the default number of workers on a 20-thread machine.
- These figures are for lopdf. The qpdf figures are in the qpdf part below.

### Other lopdf findings

- **`/Size` after `prune_objects()`.** `prune_objects()` does not lower `Document::max_id`, and the writer sets the trailer's `/Size` from it. The first run gave 61 outputs whose `/Size` still counted the pruned objects, which qpdf warns about. Setting `max_id` to the highest kept object number before saving removed all 61 warnings. A lopdf writer would need this step.
- **Objects lopdf skips.** lopdf can leave out an object it fails to parse without returning an error. The harness compares the cross-reference table with the loaded objects (ignoring object streams and cross-reference streams, which lopdf consumes): 41 files have such entries, 12 of them saved. In `verapdf/.../isartor-6-1-7-t02-fail-a.pdf`, which qpdf checks without warnings, two such objects are missing, and in the output the catalog lost its `/Metadata` key and the page its `/Contents` key (the rendered page is still identical to the input's). This is the only change other than rounding that a key-by-key comparison of the 457 compared outputs found. None of those outputs refers to a missing object that its input did not already refer to.
- **Inherited errors.** The `Dialect-DictIsStream` output error above is the input's own error, written back.

### Refusal rules beyond ADR-008, if lopdf stays in the save path

Two more rules, both checked after loading, would refuse the files where lopdf lost data:

1. Refuse a file with a stream that has no `/Length`.
2. Refuse a file whose loaded objects refer to an object that is not loaded.

With both, 449 files are saved instead of 458 (9 more refused), the outputs have 0 `qpdf --check` errors, and 5 sampled pages still differ: the `f32` cases. No rule on the loaded document can catch those, because the number's original text is gone once lopdf has loaded it; 49 of the 457 compared outputs had at least one rounded number.

### Outcome under ADR-008

ADR-008 says: if lopdf fails the exit criteria, the writer behind `PdfEngine` switches to bundled qpdf. lopdf fails criterion 4, and criterion 3 as written. The cause of the criterion 4 failure is a fixed property of lopdf 0.47.0 (`f32` reals), not a bug that a save rule can work around.

What each path needs:

- **qpdf as writer (ADR-008 fallback).** Run this corpus again with qpdf writing the outputs, to confirm it meets criteria 3 and 4 and to measure its memory use. Then: choose how the app calls qpdf (bundled executable, like ExifTool), how edits reach it (for example `--update-from-json`), how both `/ID` strings are regenerated on Strip, and add qpdf to `THIRD-PARTY-NOTICES`. A qpdf Windows build of 12.4.2 or later (PLAN §5.2) has to be downloaded and checked first, which needs the project owner's approval. lopdf can still be used for reading.
- **lopdf with the `f32` limitation.** Needs the project owner to amend the raster criterion in ADR-008 and PLAN §5.2. Then: add the `max_id` step and the two refusal rules above, and document the precision limit in the README as PLAN §5.2 already plans.

The project owner chose the first path on 2026-12-04. The qpdf run follows.

## qpdf in detail

**Setup.** qpdf 12.4.2, the official Windows build (`qpdf-12.4.2-msvc64.zip`, fetched and SHA-256-checked by `scripts/fetch-qpdf.ps1`). For each file, a worker process first asks `qpdf --is-encrypted`; encrypted files are not written. Then it runs `qpdf --stream-data=preserve <input> <output>` with a 150-second limit and reads the qpdf process's peak working set. A write whose messages say that qpdf rebuilt the cross-reference table is refused and its output deleted, as ADR-008 requires. lopdf then reloads each output in strict mode, as a parser independent of qpdf. The driver's checks are the same as in the lopdf run (`qpdf --check` on input and output, page counts, rendering), with qpdf 12.4.2 as the checker. A second run used qpdf's default stream handling (`--stream-data=compress`); its results are the same except where noted.

### 1. Load

- qpdf wrote 494 of 500 files. It refused 6 (exit 2, no output), all of which `qpdf --check` also rejects: the 3 crawl files lopdf could not load either (no PDF header or no `startxref`), 2 pdf-differences test files with an unknown filter on a stream qpdf needs to read the file's structure, and 1 py-pdf file whose cross-reference table could not be found or rebuilt.
- All 367 valid unencrypted files were written without a rebuild (100%), including the two Isartor files that lopdf could load only by rebuilding. Of the 98 unencrypted files that qpdf passes with warnings, 90 were written without a rebuild; the other 8 were rebuilt and refused.
- qpdf rebuilt the cross-reference table for 14 files: those 8, and the 6 it then refused.

### 2. Crashes

No qpdf process ended abnormally, none hit the time limit, no worker died, and lopdf's strict reload of the outputs caught no panic.

### 3. `qpdf --check` on outputs

- 458 files were written. Not written: 28 encrypted, 8 rebuilt, 6 refused by qpdf.
- 1 output has a `qpdf --check` error: `pdfassoc-safedocs/Dialects/Dialect-DictIsStream.pdf` again. Its input fails `--check` with the same error ("file does not contain any pages"), but qpdf writes it with exit 0: a write copies the page tree without the checks `--check` makes. Refusing every output that `qpdf --check` reports errors in removes it, so the engine needs that check after each write.
- 11 outputs have warnings only, and each of their inputs already had warnings. No output of an input without warnings has any.
- lopdf reloads every output in strict mode, and no page count changed.

### 4. Rasters

All 722 sampled pages are identical to the input's (one page fewer than in the lopdf run, because the set of written files differs slightly). The four files whose pages lopdf changed were all written, and their pages are identical: `0000117`, `0000398` and `0000950` keep every number, and `issue1293r` keeps all 42 bytes of its stream without `/Length`.

### Object-graph comparison

Three pages at 50 dpi cannot show most changes, so each output was also compared with its input as an object graph, outside the harness. Both files were converted with `qpdf --json=2 --decode-level=generalized` and walked from the trailer in step, pairing objects by the path that reaches them (qpdf renumbers objects); for files up to 5 MB the decoded stream data was compared too. As a control, the same comparison on the lopdf outputs reported the `f32` changes and the lost keys described in the lopdf part.

| | `--stream-data=preserve` | default (`compress`) |
| --- | --- | --- |
| Files compared | 457 of 458 (qpdf's JSON of `CompactedPDFSyntaxTest.pdf` failed) | the same |
| Objects reached | 191,509 | the same |
| Numbers changed | **0** | **0** |
| Streams whose decoded data differs (26,473 compared, in 450 files) | **0** | **0** |
| Streams re-encoded (`/Filter` or `/DecodeParms` changed) | 1 (a catalog XMP stream, which qpdf always writes decoded) | 710, in 7 files |
| Other differences | 1: `/Extensions/ADBE/BaseVersion` `/1.7` → `/1.5` in `cc-main-2021-31/0000615.pdf` | the same |

- **Re-encoding.** By default qpdf compresses uncompressed streams and re-encodes LZW, ASCII85 and similar filters as Flate. The decoded data is the same, but the stored bytes change. `--stream-data=preserve` keeps them, which also keeps the structural verifier's stream comparison simple.
- **`/Extensions/ADBE`.** `0000615` has a `%PDF-1.5` header, catalog `/Version /1.7` and `/ADBE << /BaseVersion /1.7 /ExtensionLevel 5 >>`. qpdf writes the version it puts in the header into `/ADBE` (`QPDFWriter.cc`, the root-dictionary case of `unparseObject`, and `setMinimumPDFVersion(qpdf.getPDFVersion(), qpdf.getExtensionLevel())`), so `/BaseVersion` became `/1.5`. With `--min-version=1.7.5` the output keeps `/BaseVersion /1.7` and gets a `%PDF-1.7` header (checked on this file with 12.4.2).
- **Limit.** Both sides of the comparison are qpdf's own reading. Where qpdf reads an input differently from its bytes, for example a stream it treats as empty, the comparison cannot see it. The write warnings below show those cases.

### Warnings during the write

- 20 writes printed qpdf warnings (21 with the default), all from inputs that `qpdf --check` also warns about.
- 11 printed only warnings that qpdf itself describes as harmless or common: a missing cross-reference entry for the cross-reference stream, a wrong object count in the trailer, extra whitespace after `stream` (a stream that this shifts also gets a length warning, which is not on the list). The harness matches every warning line, not only the ones it stores, against these four message templates.
- "object has offset 0" is not on the list, although qpdf calls it "a common error handled correctly": qpdf then reads that object as null. In the 4 corpus files with this warning (`0000160`, `0000665`, `testAnnotations.pdf`, `testMicrosoftIRMServices.pdf`) the object is not in the file at all (no `N 0 obj` in the body, and not in an object stream), so nothing was lost. But a synthetic file whose page content stream is in the body with an offset-0 entry is written with only this warning and a page without content, and `qpdf --check` passes the output.
- 9 printed other warnings (10 with the default): those 4, and 5 in which qpdf changed or guessed data while writing:
  - `cc-main-2021-31/0000840.pdf`: "unable to recover stream data; treating stream as empty", so the output has an empty stream; also a duplicated trailer key `/Info`, of which qpdf keeps the last.
  - `UnknownFilter-PageContentStream.pdf`: tokens qpdf could not parse, kept as strings.
  - `CompactedPDFSyntaxTest.pdf`: an empty object read as null.
  - `UnknownFilter-objstm.pdf`: a stream with a filter qpdf does not know.
  - `pdfjs/issue1293r.pdf`: the stream without `/Length`, whose 42 bytes qpdf recovered.
  - Default only, `pdfjs/issue11651.pdf`: a damaged Flate stream that qpdf rewrote without filtering "to avoid data loss".
- The sampled pages of all of these are identical; the changes are on other pages, outside the page content, or too small to show at 50 dpi.
- Refusing every write with a warning outside the harmless list, and every output with `--check` errors, leaves 448 of 458 files saved (447 with the default), with 0 output errors and 0 differing pages. Refusing every write with any warning would leave 438 (437) and also refuse the 11 files with only harmless warnings, `0000117` among them. An engine could save the 4 offset-0 files too by checking that the object really is missing from the file before accepting the warning.

### 5. Memory and time

- Peak working set of the qpdf process (`GetProcessMemoryInfo` on the child): at most 74.7 MB, for the 2.2 MB Tika file with attachments that lopdf grew by 176 MB. The 124.6 MB file peaked at 25.7 MB (24.2 MB in the default run), so qpdf does not hold the whole file in memory. Peak / file size for the 36 files of 1 MB or more: median 4.3×, 95th percentile 16.6×, max 33.8×. The default run's figures are within 1.5 MB of these.
- The slowest file, the largest one, took 14–18 s for all checks in four qpdf runs (17.6 s in the recorded one). The whole run takes about 2 minutes.
- **v1 size cap (proposal, open).** qpdf's memory does not limit the size within the tested range. Proposal: a v1 cap of 128 MiB, just above the largest file tested (124.6 MB), confirmed or changed in the engine design. The engine's own reading will likely cost more than qpdf: if lopdf stays as the inspector, it took about 4× the file size for the largest file in the lopdf run.

## Notes for the engine

What the qpdf run and a reading of qpdf 12.4.2's manual and source found, as input for the `PdfEngine` design. Points marked (12.3.2) were tested with the MSYS2 qpdf 12.3.2 on synthetic files before the 12.4.2 build was fetched; the 12.4.2 release notes and source show no change in these areas, but the engine's tests should re-check them on 12.4.2.

**Writing**

- A plain `qpdf <in> <out>` writes only the objects reachable from the trailer, as a single revision: `/Prev` and `/XRefStm` are dropped and an incremental update is merged (manual, `--preserve-unreferenced`; `QPDFWriter.cc` `trimmed_trailer`; a synthetic incremental file, 12.3.2). Existing object streams are kept by default.
- Real numbers are stored as text (`QPDFObject_private.hh`: "Store reals as strings to avoid roundoff errors"). The corpus comparison found 0 changed numbers.
- Use `--stream-data=preserve`: stream bytes are copied as they are, except the catalog XMP, which qpdf always writes decoded.
- Exit codes: 0 no warnings, 3 warnings only, 2 errors. Exit 2 can leave a partial output file (12.3.2: an empty file in one case, files that fail `--check` in others), so write to a temp file and delete it on any non-zero exit. Never pass `--warning-exit-0` or `--no-warn`.
- A rebuilt cross-reference table shows as "Attempting to reconstruct cross-reference table". `--suppress-recovery` turns a broken table into exit 2 with no output, but then writes a stream with a wrong `/Length` as null (12.3.2), so a stream-length warning must never be allowed through.
- `qpdf --check` checks more than a write does: most inputs that `--check` warns about are written without any warning, and Dialect-DictIsStream is `--check` exit 2 but write exit 0. Keep `--check` of the output as a separate step.
- For refusals, match every warning line against qpdf's own message templates, not exit codes alone, and do not take qpdf's "a common error handled correctly" at its word: after "object has offset 0" qpdf reads the object as null even when it is in the file (12.4.2, synthetic file). The messages that mean qpdf changed data, seen in this corpus: "unable to recover stream data; treating stream as empty", "inserting key /QPDFFake1" (12.3.2, synthetic), "treating as string", "empty object treated as null", "giving up on reading object", "re-processed without filtering".

**Encryption**

- `--is-encrypted` exits 0 when the file is encrypted and 2 when it is not; `--requires-password` exits 0 when a password is needed, 3 when the file opens without one, 2 when it is not encrypted (manual). Both also exit 2 for a missing file or a non-PDF, so 2 alone does not prove a file is unencrypted; `qpdf --json=2 --json-key=encrypt` reports `"encrypted": true` or `false` explicitly (12.3.2).
- A plain write keeps the encryption, RC4-40 included, without a warning (12.3.2). `--deterministic-id` is refused for encrypted output.

**Edit and Strip**

- `--remove-info` keeps an `/Info` dictionary holding `/ModDate`, and also removes the catalog `/Metadata` (`QPDFJob.cc`). `--remove-metadata` removes only the catalog `/Metadata`. No option removes `/PieceInfo`, `/Thumb`, per-object `/Metadata` or `/LastModified`. So Strip and Edit both go through `--update-from-json`:
  - Each `"obj:N G R"` entry replaces the whole object; there is no per-key patch. `{"value": null}` empties an object, and the writer leaves out dictionary entries whose value is null (`QPDFWriter.cc`). Object numbers must come from qpdf's JSON of the same file: a patch built from another file gave exit 2 and a truncated output (12.3.2).
  - A replaced trailer must contain `/Size`: without it the output has no `/Size`, and `--check` on it rebuilds the table (12.3.2).
  - The JSON update runs before `--remove-info` and `--remove-metadata` (`QPDFJob.cc`), which would erase a new `/Info` or XMP, so an Edit must not combine them.
  - Strings: `"u:"` + UTF-8 is written as PDFDocEncoding when possible, otherwise UTF-16BE with a byte-order mark (Cyrillic, CJK and characters outside the BMP checked, 12.3.2). qpdf's JSON gives some strings as `"b:"` + hex, which the reader decodes itself.
  - Parse qpdf's JSON with serde_json's `arbitrary_precision` or `RawValue`, so number text is never rounded. qpdf 12.3.2 writes invalid JSON for a real such as `0000612.0`; 12.4.1 fixed leading zeros, so the engine needs 12.4.1 or later.
  - JSON without stream data grows with the object count, about 200 bytes per object (11.3 MB for the corpus's largest object count, 47,000 objects in a 2.2 MB file), not with the file size (0.04 MB for the 124.6 MB file).
- Each edit is two qpdf runs: one to read the JSON, one to write.

**`/ID`**

- qpdf keeps the input's first `/ID` string and derives the second from an MD5 of the current time in seconds, the output file name as given and the `/Info` strings (`QPDFWriter.cc` `generateID`). The write second can be recovered by trying candidate times (12.3.2), and the temp path, with the Windows user name, goes into the hash. `--deterministic-id` uses a digest of the written content instead.
- For Strip both strings must be new: give the trailer an `/ID` of two random `"b:"` values and pass `--deterministic-id` (qpdf keeps the supplied first string), then overwrite the second string in place with random bytes of the same length. Offsets do not change, and `--check` exits 0, both for a classic trailer and for a cross-reference stream (12.3.2).

**`/Extensions/ADBE`**

- Pass `--min-version=<BaseVersion>.<ExtensionLevel>` from the input's `/ADBE` when its `/BaseVersion` is newer than the header, or qpdf rewrites `/BaseVersion` (see the object-graph comparison). The header is then raised to the same version, which the catalog `/Version` already declares in the corpus case.

**Packaging**

- Run `qpdf.exe` as a separate program, like ExifTool, so a crash or a hang stays in that process; put it in a job object with a memory limit and kill-on-close (PLAN §5.3 plans the same for ExifTool).
- The zip's `bin/` holds `qpdf.exe`, `qpdf30.dll` (zlib, libjpeg-turbo and OpenSSL are linked into it, according to the release build's log; most likely zlib 1.3.2, libjpeg-turbo 3.2.0 and OpenSSL 3.6.4, from the build cache of that week), `fix-qdf.exe`, `zlib-flate.exe` and the MSVC runtime DLLs. MetaForge links its own runtime statically (Tauri's default), so nothing guarantees the runtime on the machine it runs on: ship the DLLs `qpdf.exe` needs next to it.
- `THIRD-PARTY-NOTICES`: qpdf (Apache-2.0, with the text of its `NOTICE.md`, which includes sphlib's MIT-style notice), OpenSSL (Apache-2.0), libjpeg-turbo (IJG licence and BSD-3-Clause; the notice must say "This software is based in part on the work of the Independent JPEG Group"), zlib. The zip has no licence files; take them from the upstream release tags.
- `scripts/fetch-qpdf.ps1` pins the zip's SHA-256 and checks it against the release's `.sha256` file. That file is also clearsigned with qpdf's GPG key (fingerprint `C2C96B10011FE009E6D1DF828A75D10998012C7E`, as in qpdf's README) and has a Sigstore bundle; check both when upgrading qpdf, with the `cosign verify-blob` command from qpdf's README.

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

- **Tools:** `lopdf 0.47.0` (`default-features = false`; a dev-dependency only), Rust 1.100.1, release build; for the lopdf run qpdf 12.3.2 as the checker, for the qpdf run the official qpdf 12.4.2 Windows build as writer and checker; poppler `pdftoppm` 26.08.0 from MSYS2 UCRT64 (`mingw-w64-ucrt-x86_64-qpdf`, `mingw-w64-ucrt-x86_64-poppler`); Windows 11 build 26300, 20 logical processors, 31.7 GB RAM.
- **Harness:** `src-tauri/examples/pdf_corpus_spike.rs`. For each file, a worker process loads it with `Document::load_mem_with_options` under `catch_unwind`, applies ADR-008's save rules (remove `/Prev` and `/XRefStm`, `prune_objects()`, no incremental save), resets `max_id`, saves, reloads the output in strict mode and reports its peak memory. Encrypted files and files with a rebuilt cross-reference table are loaded but not saved. The driver runs `qpdf --check` on input and output, compares page counts, renders pages 1, 2 and last of both and compares them. `/ID` regeneration is part of the Strip operation, not of this round trip, and was not tested. With `--writer qpdf`, the worker runs qpdf instead of lopdf as described in the qpdf part, and records qpdf's exit code and warning lines; `--writer-arg` passes options to it.
- **Counting:** "valid" means `qpdf --check` exit 0. Encrypted means encrypted according to lopdf or qpdf. The harness also counts streams without `/Length`, skipped objects and references to them, and shows what the extra refusal rules would change.
- **Checks outside the harness:** the `f32` controls, the key-by-key comparison of inputs and outputs, and the missing-reference count used qpdf's JSON output (`--json=2 --json-stream-data=none`) and small throwaway scripts that are not in the repository; so did the object-graph comparison of the qpdf outputs, and the qpdf behaviour in "Notes for the engine" that is not marked as read from the manual or source.

## Reproduce

```text
node scripts/labs/fetch-pdf-corpus.mjs <dest>
cd src-tauri
cargo run --release --locked --example pdf_corpus_spike -- <dest>/corpus <dest>/work --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe>
```

The qpdf run (from `src-tauri`, after `pwsh -File scripts/fetch-qpdf.ps1` in the repository root):

```text
cargo run --release --locked --example pdf_corpus_spike -- <dest>/corpus <dest>/work-qpdf --qpdf resources/qpdf/bin/qpdf.exe --pdftoppm <pdftoppm.exe> --writer qpdf --writer-arg --stream-data=preserve
```

The fetch script downloads only the files in the manifest (the crawl files are read out of the remote archive with range requests: about 300 MB transferred for 314 MB of PDFs), checks each SHA-256 and writes only inside `<dest>`. `--verify-only` checks an existing copy without downloading. Results go to `<dest>/work/results.jsonl` and `<dest>/work/summary.txt`. Delete `<dest>` when it is no longer needed: the documents may contain personal data.

On the same tools, a re-run should give the same counts. Memory and time figures vary slightly between runs.

## Limits

- One machine; one lopdf configuration and two qpdf configurations.
- The lopdf run used qpdf 12.3.2 as the checker. In the qpdf run, the writer and the checker are the same qpdf 12.4.2, so `qpdf --check` on its outputs is not an independent check. The independent checks there are lopdf's strict reload and poppler's rendering; the object-graph comparison relies on qpdf's own reading of both files.
- The qpdf run tested a plain rewrite. Edits, Strip and `/ID` replacement were tested only on synthetic files ("Notes for the engine").
- Rendering at 50 dpi, three pages per file, with one renderer (poppler). Higher resolutions, other pages or other renderers may find more differences.
- No ExifTool cross-check; it belongs to the engine's verification, which does not exist yet.
- 211 real-world files from one crawl archive; the rest are test suites, which are malformed more often than ordinary documents.
- The crawl trait labels come from the corpus's own metadata tables.
