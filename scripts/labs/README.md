# Lab scripts

These scripts reproduce the results marked **[T]** in `docs/PLAN_REVIEW.md` (Appendix A). They are evidence for the review and a starting point for the Office open-check it proposes (item S5). They are not part of the application or its test suite.

| Script | What it shows | Review items | Needs | Takes |
| --- | --- | --- | --- | --- |
| `ntfs-lab.ps1` | What each way of replacing a file keeps or loses (creation time, ACL entry, Mark-of-the-Web stream, attributes), read-only and hard-link cases, tunnelling, the change time after a timestamp edit, access time on read | F1, N4–N8, A.1–A.2 | PowerShell 7+ | a few seconds |
| `office-lab.ps1` | What Word, Excel and PowerPoint write into the ZIP container and document properties, how the three timestamp layers behave across saves, and which inconsistent packages each application refuses to open | N1–N3, O1, O2, O5, O6, O8, O9, T2, S5, A.3–A.6 | PowerShell 7+, desktop Microsoft Office | about a minute |
| `run-office-lab.ps1` | Runs `office-lab.ps1` with a time limit, in case a hidden Office dialog blocks | — | — | — |

## Run

```powershell
pwsh -File scripts/labs/ntfs-lab.ps1
```

```powershell
pwsh -File scripts/labs/run-office-lab.ps1
```

Options for the Office runner: `-SkipLaterMinuteSave` skips the test that waits for the next minute, `-OutFile <path>` also writes the output to a file, `-TimeoutSeconds <n>` changes the time limit (default 300).

## What the scripts touch

- Only synthetic files, created in a new folder under the system temp directory and deleted at the end. They never open existing documents.
- The Office lab starts hidden Word, Excel and PowerPoint instances through automation and closes them again. **Close Office first and keep it closed during the run.** The lab refuses to start while an Office application is open, and PowerPoint uses one shared process, so a presentation opened mid-run would be closed with it.
- The output contains no names, paths or account ids: only header fields, element names, yes/no facts and timestamps.
- If the Office lab is cut short, a `metaforge-office-lab-*` folder can be left in the temp directory. Its synthetic documents carry your Office user name, so delete it.

## Reading the output

`expected-output/` holds a recorded run from 2026-12-02 on Windows 11 build 26300 with Microsoft 365 build 16.0.20625.

In a re-run, the dates and times differ, and so does one generated file name (the PowerPoint comment part). Everything else should match on the same Windows and Office builds. A difference on another build is worth recording: none of these behaviours is guaranteed by documentation.

## Caveats

- Word is opened with repair disabled, so a corrupt package throws. Excel is opened in its default load mode with alerts off and may repair silently, so `OPENED` is weaker evidence for Excel. PowerPoint's open call has no repair switch.
- The NTFS lab tests the volume that holds the temp folder. FAT, exFAT, ReFS and network shares behave differently.
- One machine and one Office build.
