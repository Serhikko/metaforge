# Lab scripts

These scripts reproduce the results marked **[T]** in `docs/PLAN_REVIEW.md` (Appendix A). They are evidence for the review and a starting point for the Office open-check it proposes (item S5). They are not part of the application or its test suite.

| Script | What it shows | Review items | Needs | Takes |
| --- | --- | --- | --- | --- |
| `ntfs-lab.ps1` | What each way of replacing a file keeps or loses (creation time, ACL entry, Mark-of-the-Web stream, attributes), read-only and hard-link cases, tunnelling, the change time after a timestamp edit, access time on read | F1, N4–N8, A.1–A.2 | PowerShell 7+ | a few seconds |
| `office-lab.ps1` | What Word, Excel and PowerPoint write into the ZIP container and document properties, how the three timestamp layers behave across saves, and which inconsistent packages each application refuses to open | N1–N3, O1, O2, O5, O6, O8, O9, T2, S5, A.3–A.6 | PowerShell 7+, desktop Microsoft Office | about a minute |
| `run-office-lab.ps1` | Runs `office-lab.ps1` with a time limit, in case a hidden Office dialog blocks | — | — | — |
| `check-ooxml-office.ps1` | The M3 Office open-check: builds MetaForge's nine gate outputs (`src-tauri/examples/ooxml_office_gate.rs`), opens each in Word, Excel or PowerPoint and checks its content, and checks that each application refuses four broken copies it would offer to repair | S5 | PowerShell 7+, the Rust toolchain, desktop Microsoft Office | under a minute after the build |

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

## What the scripts touch

- Only synthetic files, created in a new folder under the system temp directory and deleted at the end. They never open existing documents.
- The Office lab starts hidden Word, Excel and PowerPoint instances through automation and closes them again. **Close Office first and keep it closed during the run.** The lab refuses to start while an Office application is open, and PowerPoint uses one shared process, so a presentation opened mid-run would be closed with it.
- The output contains no names, paths or account ids: only header fields, element names, yes/no facts and timestamps.
- If the Office lab is cut short, a `metaforge-office-lab-*` folder can be left in the temp directory. Its synthetic documents carry your Office user name, so delete it.
- The Office open-check writes its outputs (made from the checked-in synthetic fixtures) and their broken copies to a new `mf-office-gate-*` folder in the temp directory, opens them through automation with alerts off, and deletes the folder at the end. It also refuses to start while Word, Excel or PowerPoint is open.

## Reading the output

`expected-output/` holds recorded runs on Windows 11 build 26300 with Microsoft 365 build 16.0.20625: the NTFS and Office labs from 2026-12-02, and the Office open-check (`ooxml-office-gate.txt`, standard output only) from 2026-12-04 on commit `da87af5` (engine `3ba607b`).

In a re-run, the dates and times differ, and so does one generated file name (the PowerPoint comment part). Everything else should match on the same Windows and Office builds. A difference on another build is worth recording: none of these behaviours is guaranteed by documentation.

## Caveats

- Word is opened with repair disabled, so a corrupt package throws. Excel is opened in its default load mode with alerts off. PowerPoint's open call has no repair switch.
- On Microsoft 365 build 16.0.20625 (checked 2026-12-04), files of these kinds were opened by hand (`winword.exe`, `excel.exe` or `powerpnt.exe` with the file name) and each application offered to repair them: Word and PowerPoint with comment parts missing behind their links, Excel with rows out of order or with text in a number cell. Through automation with the settings above, each application refused files of the same kinds. Two other broken workbooks (an unknown element in a sheet; a comments part missing behind its links) opened through automation and also opened by hand without any dialog. So in every case tried, `OPENED` did not hide a repair, but only these kinds of damage were tried. `check-ooxml-office.ps1` repeats the refusal test on every run.
- The NTFS lab tests the volume that holds the temp folder. FAT, exFAT, ReFS and network shares behave differently.
- One machine and one Office build.
