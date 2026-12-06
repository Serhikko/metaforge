# Lab scripts

These scripts reproduce the results marked **[T]** in `docs/PLAN_REVIEW.md` (Appendix A), the M3 Office open-check (item S5) and the M4 PDF corpus spike (`docs/M4_PDF_SPIKE.md`). They are evidence, not part of the application or its test suite.

| Script | What it shows | Review items | Needs | Takes |
| --- | --- | --- | --- | --- |
| `ntfs-lab.ps1` | What each way of replacing a file keeps or loses (creation time, ACL entry, Mark-of-the-Web stream, attributes), read-only and hard-link cases, tunnelling, the change time after a timestamp edit, access time on read | F1, N4–N8, A.1–A.2 | PowerShell 7+ | a few seconds |
| `office-lab.ps1` | What Word, Excel and PowerPoint write into the ZIP container and document properties, how the three timestamp layers behave across saves, and which inconsistent packages each application refuses to open | N1–N3, O1, O2, O5, O6, O8, O9, T2, S5, A.3–A.6 | PowerShell 7+, desktop Microsoft Office | about a minute |
| `run-office-lab.ps1` | Runs `office-lab.ps1` with a time limit, in case a hidden Office dialog blocks | — | — | — |
| `check-ooxml-office.ps1` | The M3 Office open-check: builds MetaForge's nine gate outputs (`src-tauri/examples/ooxml_office_gate.rs`), opens each in Word, Excel or PowerPoint and checks its content, and checks that each application refuses four broken copies it would offer to repair | S5 | PowerShell 7+, the Rust toolchain, desktop Microsoft Office | under a minute after the build |
| `fetch-pdf-corpus.mjs` + `pdf-corpus-manifest.tsv` | Downloads the 500 public PDFs of the M4 corpus spike (pinned commits, SHA-256 checked) into a folder you name; the spike itself is `src-tauri/examples/pdf_corpus_spike.rs`, which runs them through lopdf or qpdf as the writer | M4 (ADR-008) | Node.js 22 or later (it uses `zlib.crc32`; tested with 24), about 345 MB of disk; for the spike also the Rust toolchain, qpdf (`scripts/fetch-qpdf.ps1`) and `pdftoppm` | a few minutes to download; about 2 minutes per spike run |
| `src-tauri/examples/pdf_strip_corpus.rs` | The M4 regression run: MetaForge's own PDF inspection and Strip (copy mode, through the M2 save pipeline, one worker process per file, with the engine's own checks of each copy: among them its search for the values Strip removed and its cross-check with ExifTool) over the same corpus, then an independent check of every saved copy (`qpdf --check`, page count, no stripped entry or trailer `/Info` left, pages 1, 2 and last rendered identical to the original; for a copy whose check reports warnings, `qpdf --check` on its original must report each of them at least as often, and every page is rendered), a count of the notes saying that a removed value is still found elsewhere in a copy (by wording, with numbers as N; the notes never give the value), and a comparison with the plain qpdf spike run; with `--anonymise-comments`, Strip also anonymises comment authors and the check looks for comments that still name an author or carry a date | M4 (PLAN §5.2) | as the spike, plus a finished qpdf spike run for `--baseline` and ExifTool 13.64 (`scripts/fetch-exiftool.ps1`) | 2 to 4 minutes with 6 workers, after a minute of building |
| `src-tauri/examples/pdf_edit_corpus.rs` | The same for Edit: every PDF edited with one request (a title in accented Latin letters, a subject of two Chinese characters, the author cleared, every other field kept; signed files confirmed), then the Strip run's independent checks of each copy, plus its `/Info` (the new title and subject, no author, every other entry of the original unchanged and none added), its catalog XMP packet (there exactly when the original has one, with the new values, no author, the original's PDF/A identification, read in its namespace under any prefix with part, conformance, amendment and revision, and no PDF/UA identification), its `/ID` (the first string the original's exactly when the outcome says so, and always when the original's is one Edit keeps unless a note says why not; the second new), the notes that go with them (counted by wording, with numbers as N in those saying where a previous value is still found, and the copies with such a note counted too), and where the original's author still occurs in the copy (in the new packet only in fields the request left alone; in other XMP streams, and whether the engine's note says so; counted, never written). Shares its checking code with the Strip run (`src-tauri/examples/corpus/`); its own reading of packets, strings and identifiers has unit tests that `cargo test` runs | M4 (PLAN §5.2) | as the Strip run | about the same as the Strip run |

## Run

```powershell
pwsh -File scripts/labs/ntfs-lab.ps1
```

```powershell
pwsh -File scripts/labs/run-office-lab.ps1
```

Options for the Office runner: `-SkipLaterMinuteSave` skips the test that waits for the next minute, `-OutFile <path>` also writes the output to a file, `-TimeoutSeconds <n>` changes the time limit (default 300).

```powershell
pwsh -File scripts/labs/check-ooxml-office.ps1
```

The open-check prints `REAL_OFFICE_GATE_PASSED=9/9 BROKEN_COPIES_REFUSED=4/4` and exits with 0 when everything passes. Cargo's build lines go to the error stream and contain the temp folder's path; keep them out of a recorded run.

The PDF corpus spike (paths are examples; keep the corpus outside the repository):

```powershell
node scripts/labs/fetch-pdf-corpus.mjs C:\pdf-corpus
```

```powershell
cargo run --manifest-path src-tauri/Cargo.toml --release --locked --example pdf_corpus_spike -- C:\pdf-corpus\corpus C:\pdf-corpus\work --qpdf C:\msys64\ucrt64\bin\qpdf.exe --pdftoppm C:\msys64\ucrt64\bin\pdftoppm.exe
```

That runs lopdf as the writer, as in the first spike. To have qpdf write the outputs, fetch the pinned qpdf build and add `--writer qpdf`; each `--writer-arg` passes one option to the writing qpdf. This is the configuration recorded in `expected-output/pdf-corpus-spike-qpdf.txt` (run from `src-tauri`, so the relative qpdf path works and no local path reaches the output):

```powershell
pwsh -File scripts/fetch-qpdf.ps1
```

```powershell
cargo run --release --locked --example pdf_corpus_spike -- C:\pdf-corpus\corpus C:\pdf-corpus\work-qpdf --qpdf resources/qpdf/bin/qpdf.exe --pdftoppm C:\msys64\ucrt64\bin\pdftoppm.exe --writer qpdf --writer-arg --stream-data=preserve
```

The Strip regression run, also from `src-tauri`, with the qpdf spike run above as the baseline (recorded in `expected-output/pdf-strip-corpus.txt`):

```powershell
cargo run --release --locked --example pdf_strip_corpus -- C:\pdf-corpus\corpus C:\pdf-corpus\work-strip --qpdf resources/qpdf/bin/qpdf.exe --pdftoppm C:\msys64\ucrt64\bin\pdftoppm.exe --exiftool resources/exiftool/exiftool.exe --jobs 6 --baseline C:\pdf-corpus\work-qpdf\results.jsonl
```

Add `--anonymise-comments` (and a new work folder) to have Strip anonymise comment authors as well; the check of each copy then also counts comments that still name an author other than "Author" or still carry a date (recorded in `expected-output/pdf-strip-corpus-anonymise.txt`).

The Edit regression run, the same way (recorded in `expected-output/pdf-edit-corpus.txt`):

```powershell
cargo run --release --locked --example pdf_edit_corpus -- C:\pdf-corpus\corpus C:\pdf-corpus\work-edit --qpdf resources/qpdf/bin/qpdf.exe --pdftoppm C:\msys64\ucrt64\bin\pdftoppm.exe --exiftool resources/exiftool/exiftool.exe --jobs 6 --baseline C:\pdf-corpus\work-qpdf\results.jsonl
```

The fetch script exits with 0 when every file in the manifest is present with the right SHA-256; `--verify-only` checks without downloading and `--sources a,b` limits it to some sources. pdftoppm, and the qpdf 12.3.2 used as the checker in the lopdf run, came from MSYS2 (`pacman -S mingw-w64-ucrt-x86_64-qpdf mingw-w64-ucrt-x86_64-poppler`). `scripts/fetch-qpdf.ps1` installs the official qpdf 12.4.2 Windows build into the gitignored `src-tauri/resources/qpdf/` after checking its pinned SHA-256, and does nothing when that version is already there. `scripts/fetch-exiftool.ps1` does the same for ExifTool 13.64 (into `src-tauri/resources/exiftool/`), which the Strip and Edit runs give the engine (`--exiftool`) for its cross-check of each copy. The spike prints the summary to standard output and also writes `work/summary.txt` and `work/results.jsonl`; progress goes to the error stream.

## What the scripts touch

- Only synthetic files, created in a new folder under the system temp directory and deleted at the end. They never open existing documents.
- The Office lab starts hidden Word, Excel and PowerPoint instances through automation and closes them again. **Close Office first and keep it closed during the run.** The lab refuses to start while an Office application is open, and PowerPoint uses one shared process, so a presentation opened mid-run would be closed with it.
- The output contains no names, paths or account ids: only header fields, element names, yes/no facts and timestamps.
- If the Office lab is cut short, a `metaforge-office-lab-*` folder can be left in the temp directory. Its synthetic documents carry your Office user name, so delete it.
- The Office open-check writes its outputs (made from the checked-in synthetic fixtures) and their broken copies to a new `mf-office-gate-*` folder in the temp directory, opens them through automation with alerts off, and deletes the folder at the end. It also refuses to start while Word, Excel or PowerPoint is open.
- **The PDF corpus is the exception: it holds third-party documents**, from public test suites and a web crawl, which may contain personal data. The fetch script, the spike and the Strip and Edit runs write only inside the folders you give them. Never put the PDFs, the cleaned or edited copies, rendered pages or `results.jsonl` in the repository, never open them with anything but the spike's tools, and delete the folder when the work is done. The spike replaces local paths in the qpdf messages it records with `<input>` / `<output>`; the Strip and Edit runs replace each file's scratch folder and the user profile folder in the messages they record with `<scratch>` / `<profile>`. The Edit run looks for the original's author in each copy but records only where it was found, never the name. For a worker that crashed, both runs record at most the line saying where it panicked (or that it overflowed its stack), never its panic message, which can quote the document.

## Reading the output

`expected-output/` holds recorded runs on Windows 11 build 26300 with Microsoft 365 build 16.0.20625: the NTFS and Office labs from 2026-12-02, and the Office open-check (`ooxml-office-gate.txt`, standard output only) from 2026-12-04 on commit `da87af5` (engine `3ba607b`). `pdf-corpus-spike.txt` is the PDF spike's summary from 2026-12-04 with lopdf 0.47.0 as the writer (checker qpdf 12.3.2 from MSYS2, pdftoppm 26.08.0), and `pdf-corpus-spike-qpdf.txt` the summary of the same day's run with qpdf 12.4.2 as writer and checker (`--writer qpdf --writer-arg --stream-data=preserve`, the command above). `pdf-strip-corpus.txt` is the Strip regression run's summary from 2026-12-06 (the command above, with that qpdf run as the baseline; the same counts as the first run of 2026-12-04 and the runs after files with object streams began to be changed through a copy without them, except that inspection now lists `/Info` entries for 358 files, not 359: in one file `/Info` points to the page tree, whose entries are not document information), and `pdf-strip-corpus-anonymise.txt` the same day's run with `--anonymise-comments`. `pdf-edit-corpus.txt` is the Edit regression run's summary from the same day (the command above), recorded again after its checks were made stricter (the only change: the PDF/A-4 claims now show their revision); both Strip runs, re-run on that code, gave the same results file by file. After a second review, all three runs were re-run again and gave the same results file by file (timing aside). All three summaries were recorded again the same day, on commit `f878dc2`, once the engine checked each copy for the values it removed and with ExifTool (checks 5 and 6 of PLAN §5.2; the runs now give the engine ExifTool 13.64): the same results file by file, and the summaries now also give the ExifTool version, list the notes saying that a removed value is still found elsewhere in a copy (by wording, with numbers as N; the Strip runs also count the copies with one), and show the time and memory the two checks add. After a review of the two checks, all three were recorded once more, on commit `ea27b72`: the same results file by file, apart from the same 2 copies in each run, whose notes changed with check 5's new readings of page text (one copy gained such a note, and in another the note names one more page); the Edit summary now counts the copies with one too. After a second review of the two checks, all three were recorded again on commit `0bc50a9`: the same results file by file, and the same summaries apart from time and memory. All three were recorded once more on commit `c630832`, once Strip removed the details producers keep outside `/Info` (ADR-017): the Strip summaries count the files holding such details (18), and each copy is checked for them too; only those 18 files changed (one more file saved and one more refused, and fewer notes about other parts of the document), and the Edit summary's note about other metadata names these details (63 copies instead of 57). The files they list by name are the ones plain qpdf saved and MetaForge refused. A re-run with the same tools gives the same counts; memory figures vary slightly, and time figures with what else the computer is doing: on `ea27b72` the engine's inspection, whose code had not changed, and its Strip or Edit took 1.6 to 1.7 times as long as on `f878dc2`, and the whole runs 1.5 to 1.6 times; on `0bc50a9`, on a quieter computer, inspection and Strip or Edit took 0.6 to 0.94 times as long as on `ea27b72`.

In a re-run, the dates and times differ, and so does one generated file name (the PowerPoint comment part). Everything else should match on the same Windows and Office builds. A difference on another build is worth recording: none of these behaviours is guaranteed by documentation.

## Caveats

- Word is opened with repair disabled, so a corrupt package throws. Excel is opened in its default load mode with alerts off. PowerPoint's open call has no repair switch.
- On Microsoft 365 build 16.0.20625 (checked 2026-12-04), files of these kinds were opened by hand (`winword.exe`, `excel.exe` or `powerpnt.exe` with the file name) and each application offered to repair them: Word and PowerPoint with comment parts missing behind their links, Excel with rows out of order or with text in a number cell. Through automation with the settings above, each application refused files of the same kinds. Two other broken workbooks (an unknown element in a sheet; a comments part missing behind its links) opened through automation and also opened by hand without any dialog. So in every case tried, `OPENED` did not hide a repair, but only these kinds of damage were tried. `check-ooxml-office.ps1` repeats the refusal test on every run.
- The NTFS lab tests the volume that holds the temp folder. FAT, exFAT, ReFS and network shares behave differently.
- The PDF spike compares pages 1, 2 and last at 50 dpi with one renderer; see the limits in `docs/M4_PDF_SPIKE.md`.
- One machine and one Office build.
