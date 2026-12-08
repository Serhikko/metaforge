# MetaForge

MetaForge is a Windows desktop app that shows what your documents, PDFs, pictures and videos reveal about you, and changes or removes it on your own computer. Nothing is uploaded. Its rule: inspect everything, modify narrowly, verify every write.

**Status:** version 0.1.0, the first release (milestone M7: installers and final checks). Windows 10 and 11, 64-bit. The roadmap and the record of every milestone are in [docs/PLAN.md](docs/PLAN.md).

## What it does

Add files with the Open button or by dropping them on the window. For each file MetaForge shows three tabs:

- **Overview & Privacy**: what the file reveals (people, places, devices, dates, comments, hidden content), each finding marked by how much it gives away, and the changes that suit the format.
- **Timestamps**: the file's dates in three layers, with plain-English notes on why they differ: the dates inside the file (such as Word's created and modified), the dates of the entries in an Office file's ZIP archive, and the dates Windows keeps (created, modified, accessed and changed). You can set Created and Modified, and sync the dates inside a file with them.
- **All tags**: every tag ExifTool reads, read-only, searchable and copyable.

![MetaForge showing what a photo reveals: its location, the people it names, the camera, its titles and the programs that edited it](docs/images/photo-overview.png)

What it can change:

| Files | Changes |
|---|---|
| Word, Excel and PowerPoint (`.docx`, `.xlsx`, `.pptx`) | **Corporate Clean**, for sharing outside an organisation; **Fresh Document**, to make the file look newly made; **Edit properties**. In Word documents, tracked changes stop a clean-up, unless you choose to keep them with their authors anonymised. In Excel, a shared workbook's change history (legacy Track Changes) stops Corporate Clean, Fresh Document and the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does, until change tracking is turned off in Excel. |
| Macro-enabled Office files and add-ins (`.docm`, `.xlsm`, `.pptm`, `.xlam`, `.ppam`), binary workbooks (`.xlsb`), Office templates and slide shows, and Office files that are digitally signed or saved as Strict Open XML | Inspection only in this version, and Windows' Created and Modified dates. |
| PDF | **Strip metadata**, a full rewrite by qpdf, so earlier revisions are not carried over; **Edit document information** (title, author, subject, keywords, creating application, producer, dates). |
| Pictures (JPEG, PNG, WebP, HEIC, AVIF, TIFF, GIF, JPEG XL, PSD) | **Strip metadata** (the colour profile stays unless you choose to remove it); **Edit fields**: title, description, creator, copyright, keywords and date taken. |
| Video (MP4, MOV) | **Strip metadata** from the container. A deep scan lists the metadata inside the video stream, which Strip cannot remove. |
| Audio, Matroska and WebM, camera raw | Inspection only in this version, and Windows' Created and Modified dates. |

Every change is written to a staged copy first, which MetaForge reads back and checks; a review shows what will change before anything is saved. By default the result is saved as a copy beside the original, with `_clean` added to its name, and the original is not touched. You can pick another name and folder, or overwrite the original after confirming that this cannot be undone; overwriting keeps the file's permissions, its Created date and its "downloaded from the internet" mark.

![The review before a PDF is saved: each value Strip metadata removes, with its old value, and the size of the checked file](docs/images/pdf-review.png)

The pictures show MetaForge with synthetic files and fictional names.

## Coverage Matrix

What MetaForge removes, what it only reports, and what it does not look at, per kind of file. The app shows the full list for each file (the Coverage button on its Overview tab).

**Word** (`.docx`)
- Removed: from the core and extended properties, the author, last saved by, company, manager, template, hyperlink base, title, subject, keywords, description, dates and last printed date, while the revision number and editing time are reset to 1 and 0; custom properties, except when one of them is a sensitivity label (MSIP_Label_*), as then all of them stay; the thumbnail; comments with their authors, anchors and the pictures only they use; revision session IDs and document IDs in every part the document uses; SharePoint and document-management parts; tracked-change authors and dates, only if you choose to anonymise them; files nothing in the document refers to. ZIP entries are stored as Office stores them: dated 1980-01-01, without extra fields or comments. The other properties stay: the category, status, identifier, language and version; the name and version of the program that saved the file; the statistics and the titles list (TitlesOfParts), which can hold the document's title.
- Detected only: tracked changes and deleted text, which stop a clean-up until they are accepted or rejected in Word or anonymised; sensitivity labels; bibliography and cover-page parts; links to other files (attached templates, network and local paths); printer settings; cached fields such as AUTHOR, FILENAME and USERNAME; embedded pictures (their own EXIF is not stripped) and embedded objects, including the workbooks behind charts; unknown relationship types.
- Not examined: the visible text, headers, footers, watermarks and hidden text; cropped parts of pictures; the inside of embedded objects and printer settings; the identifiers of paragraphs and drawings, which a copy shares with its original.

**Excel** (`.xlsx`)
- Removed: the same core and extended properties as for Word, and the custom properties (all of them stay when one is a sensitivity label); the thumbnail; the folder the workbook was last saved in; the workbook's document, sheet and window identifiers (on sheets, windows, tables, pivot tables, notes, filters, hyperlinks and data validations) in every part the workbook uses, which a copy would share with its original; notes and threaded comments with their authors; SharePoint and document-management parts; files nothing refers to. ZIP entries are stored as Office stores them. The other properties stay, as for Word, and so does Excel's build number; the titles list names every sheet, hidden ones too, and the named ranges.
- Detected only: hidden and very hidden sheets; PivotTable caches; links to other workbooks and files; sensitivity labels; printer settings, embedded pictures and objects, including chart workbooks; a shared workbook's change history (legacy Track Changes: who made each change, when, and what the cells held before), which stops Corporate Clean, Fresh Document and the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does, until change tracking is turned off in Excel (which deletes it); unknown relationship types.
- Not examined: cell values, formulas, defined names, hidden rows and columns; data cached in PivotTables and charts; the identifiers of shapes and charts in drawings, which a copy shares with its original.

**PowerPoint** (`.pptx`)
- Removed: the same core and extended properties as for Word, and the custom properties (all of them stay when one is a sensitivity label); the slide thumbnail; modern and legacy comments with their authors; SharePoint and document-management parts; files nothing refers to. ZIP entries are stored as Office stores them. The other properties stay, as for Word; the titles list names the fonts, the theme and the slide titles.
- Detected only: speaker notes; sensitivity labels; links to other files, printer settings, embedded pictures and chart workbooks; unknown relationship types.
- Not examined: the visible slide text, objects off the slide, cropped parts of pictures; revision data inside binary extensions; the identifiers of slides and shapes, which a copy shares with its original.

**Other Office files** (macro-enabled files and add-ins, binary workbooks, templates and slide shows, Strict Open XML, digitally signed)
- Removed: nothing in this version. Their properties and privacy findings are shown, each as reported only: a macro-enabled file, add-in, template, slide show, Strict or signed file is examined as its program's documents are.
- Not examined: what the documents of the same program leave unexamined (above); macros; the records of binary workbooks; digital signatures.

**PDF**
- Removed: the document information (title, author, subject, keywords, creating application, producer, dates and any other entries); XMP metadata of the document and of its pages, pictures and fonts; the private data of the programs that made or edited it; details producers keep elsewhere (pdfTeX's entries, merged documents' information, layers' creator information); page thumbnails; objects nothing uses and earlier revisions saved as incremental updates. The permanent file identifier is replaced by new random values. Comment authors and dates are removed only with the anonymise option; the comments stay.
- Detected only: comment authors (without that option) and names written in comments or stamps; filled-in form fields; attached files, scripts and hidden layers; digital signatures (a changed file's signature is no longer valid) and PDF/A claims; a removed value that is still found in page text, bookmarks, comments or form fields.
- Not examined: what the pages show; metadata inside embedded pictures and attached files; the names and copyright notices inside fonts.

**Pictures** (JPEG, PNG, WebP, HEIC, AVIF, TIFF, GIF, JPEG XL, PSD)
- Removed: EXIF, with camera make, model, serial numbers and settings; GPS location; XMP and IPTC (titles, descriptions, keywords, creators, copyright notices, editing history); camera makers' notes; embedded previews and thumbnails; comments and other text chunks; the colour profile, only when you choose it.
- Detected only: metadata ExifTool reads but cannot write in that format, listed in All tags after a strip.
- Not examined: what the picture shows (faces, places, text, reflections); data hidden in its pixels.

**Video** (MP4, MOV)
- Removed: the container's tags (QuickTime user data, item lists and keys, XMP, titles, GPS place, device and software details); its six header dates are set to zero.
- Detected only: timed metadata inside the video stream, such as GPS tracks and camera telemetry; container metadata ExifTool cannot write.
- Not examined: what the video shows and what the sound records; metadata inside the compressed streams.

**Audio, Matroska and WebM, camera raw, animated PNG**
- Detected only: every tag ExifTool reads. MetaForge does not change these files in this version.

Two limits apply to every file:

- MetaForge cleans the file you share. It does not erase earlier copies: deleted files left on the disk, shadow copies, File History, or a sync service's version history.
- Changing a file's dates changes what Explorer and other programs show. It does not hide anything from a forensic examination, which can read other records Windows keeps (the NTFS change time and file-name dates, the change journal). MetaForge has no features for hiding traces.

## How it compares

- **ExifTool**, by Phil Harvey, reads pictures, video and audio for MetaForge, which installs it alongside. ExifTool writes changes to a PDF as an incremental update, which keeps the original metadata inside the file (ExifTool's documentation says such edits can be reversed). MetaForge strips PDFs with a full rewrite by qpdf instead. ExifTool can read Office files but not write them.
- **ExifCleaner** removes metadata from the files dropped on it, using ExifTool, on Windows, macOS and Linux. MetaForge also edits fields, explains timestamps, cleans Office files natively, rewrites PDFs in full, and shows what will change before it saves.
- **MAT2** is careful prior art for Office files: it removes revision session IDs and comments and normalises ZIP timestamps, as MetaForge does. It runs on Linux, from the command line or a file manager, and removes metadata only; MetaForge also inspects, explains and edits, on Windows.
- **ExifToolGUI** is a Windows editor for ExifTool's tags. It writes PDFs through ExifTool's incremental updates and cannot write Office files.

## Privacy and network

MetaForge reads and changes your files only on this computer. It has no account, no telemetry, no update check and no upload feature, and its window is locked down so it cannot load anything from the internet.

The window is drawn by Microsoft Edge WebView2, a Windows component that many apps share. MetaForge switches off WebView2's optional background connections, but WebView2 still sends Microsoft its own required diagnostic data, which Microsoft says apps cannot turn off. Microsoft describes that data in [Data and privacy in WebView2](https://learn.microsoft.com/microsoft-edge/webview2/concepts/data-privacy). Windows lets you limit it to the required minimum under **Settings > Privacy & security > Diagnostics & feedback**.

If WebView2 crashes, its crash report stays on your computer. MetaForge starts WebView2 with its `IsCustomCrashReportingEnabled` option, which stops WebView2 from sending crash reports to Microsoft; the reports are kept in MetaForge's data folder, under `%LOCALAPPDATA%\org.metaforge.desktop\EBWebView\Crashpad`. A crash of MetaForge's own process is handled by Windows Error Reporting, as for any other program, following your Windows settings.

`scripts/check-network.ps1` checks this on a built app: it fails if anything other than that one WebView2 diagnostic connection leaves the app. `scripts/check-webview-environment.ps1` checks that WebView2 runs with its crash-report uploads turned off. In a test with MetaForge, its bundled programs and WebView2's `msedgewebview2.exe` blocked in Windows Firewall, its end-to-end check (222 checks with PDF, Office, picture, video and audio files) still passed. Installing MetaForge where WebView2 is missing needs an internet connection once (see Install).

## Security design

- **The window has no access to files.** The interface (React, in WebView2) can call only MetaForge's own commands (one capability file, no file system, shell, dialog or HTTP permissions). Files are chosen in Windows' own dialogs or dropped on the window, and the interface knows them only by opaque IDs: no path ever travels from the interface to the program.
- **Metadata is shown as text, never as markup.** A strict content security policy allows no inline scripts and nothing from outside the app, prototypes are frozen, and building markup from strings (`innerHTML`, `dangerouslySetInnerHTML`) is banned by ESLint. An end-to-end check adds files whose tags carry a script payload, a right-to-left override and line breaks, and fails if anything from them runs or becomes an element.
- **The window stays closed to the internet.** It runs in WebView2's incognito mode with background features off; navigation to anything but the app, new windows and downloads are refused.
- **The bundled programs are pinned and contained.** ExifTool and qpdf are fetched at build time at fixed versions checked by SHA-256, and run as separate programs with fixed options and a cleared environment: ExifTool without a user configuration file or Perl settings from the computer, its file names and values passed on standard input rather than on the command line.
- **Every write is verified, and the original is safe until you confirm.** Changes are written to a staged copy in the destination folder, read back and checked (a new parse of the structure, and ExifTool or qpdf as a second reader) before the review is shown; the original is replaced only after you confirm, with Windows' `ReplaceFileW`. A journal lets MetaForge remove staged copies left by a crash, at its next start or when it is uninstalled.
- **Hostile files have limits.** PDFs are read up to 512 MiB, an Office file's parts are limited to 256 MiB each and 1 GiB in all when unpacked (a workbook's sheets and other Excel parts, which are read as streams, to their declared sizes and 8 GiB in all), and slow cases found in review (such as 100,000 authors in one XMP packet) are handled in linear time.
- **Continuous checks.** Every push runs ESLint, the TypeScript check, `cargo clippy` with warnings as errors, the Rust and interface tests, `cargo deny` (security advisories, licences, sources), a scan for secrets and personal data, a check of the test fixtures for personal data, and a validation of cleaned Office files with Microsoft's Open XML SDK. GitHub Actions are pinned to full commit SHAs.

The decisions behind these choices are recorded in [docs/DECISIONS.md](docs/DECISIONS.md).

## Install

Download the installer from the [Releases](https://github.com/Serhikko/metaforge/releases) page:

- `MetaForge_0.1.0_x64-setup.exe` installs MetaForge for your account only, in `%LOCALAPPDATA%\MetaForge` unless you choose another folder, without administrator rights.
- `MetaForge_0.1.0_x64_en-US.msi` installs it for every account on the computer, in `C:\Program Files\MetaForge`, and needs administrator rights.
- `SHA256SUMS.txt` holds the SHA-256 checksums of both.

**Check the download before you run it.** In PowerShell, in the folder you downloaded to:

```powershell
(Get-FileHash .\MetaForge_0.1.0_x64-setup.exe -Algorithm SHA256).Hash.ToLower()
```

```powershell
Get-Content .\SHA256SUMS.txt
```

The hash must match the line for that file. The installers are built by this repository's Release workflow on GitHub's own runners, which records signed build provenance for them. With the [GitHub CLI](https://cli.github.com/) you can check that a download came from that workflow:

```powershell
gh attestation verify .\MetaForge_0.1.0_x64-setup.exe --repo Serhikko/metaforge
```

**The installers are not code-signed.** Windows SmartScreen may show "Windows protected your PC". After checking the hash, choose **More info**, then **Run anyway**.

**WebView2.** MetaForge's window needs the Microsoft Edge WebView2 runtime, which Windows 11 includes. If it is missing, as on some Windows 10 computers, the installer downloads Microsoft's WebView2 bootstrapper and installs it, which needs an internet connection that once.

**Uninstalling** (Settings > Apps) also deletes MetaForge's data folder, `%LOCALAPPDATA%\org.metaforge.desktop`: WebView2's data, MetaForge's working files, its crash journal and your theme choice. Nothing in it is your own document, but after a crash it can hold private copies of files MetaForge worked on, or their paths. The setup's uninstaller says so on its first page; its tick box only decides whether the setup also forgets the folder it installed MetaForge in. Before the folder goes, MetaForge deletes the staged copies a crash left beside your documents, which the journal names, as it does when it starts. Only the data folder of the account that uninstalls MetaForge is deleted: other accounts that used the MSI keep theirs, and each can delete its own `%LOCALAPPDATA%\org.metaforge.desktop`. Installing a newer version clears the data folder too when the older version is removed first: the setup's default choice, and always with the MSI.

## Develop

Requirements: Windows 10/11, [Rust via rustup](https://rustup.rs/) (the pinned toolchain in `rust-toolchain.toml` installs automatically), Visual Studio Build Tools with the C++ workload, Node.js 24.

```powershell
npm ci
pwsh -File scripts/fetch-exiftool.ps1   # pinned ExifTool, SHA-256 verified, into src-tauri/resources/exiftool/
pwsh -File scripts/fetch-qpdf.ps1       # pinned qpdf and its licence texts, SHA-256 verified, into src-tauri/resources/qpdf/
npm run tauri dev
```

Checks (as CI runs them):

```powershell
npm run lint; npm run build; npm test
cd src-tauri; cargo fmt --check; cargo clippy --all-targets -- -D warnings; cargo test; cd ..
pwsh -File scripts/check-secrets.ps1; pwsh -File scripts/check-fixture-pii.ps1
node scripts/gen-licences.mjs --check
```

Release build: `pwsh -File scripts/build-release.ps1` builds both installers so that the program holds no local folder names, checks the program and its interface for them, and writes `SHA256SUMS.txt`. Checks of a built app: `scripts/check-e2e.ps1` (drives the app end to end with synthetic files), `scripts/check-webview.ps1`, `scripts/check-network.ps1` and `scripts/check-webview-environment.ps1`. `node scripts/gen-licences.mjs` rewrites `THIRD-PARTY-LICENSES.txt` after a dependency changes.

Project documents: [docs/HANDOFF.md](docs/HANDOFF.md) (current state), [docs/DECISIONS.md](docs/DECISIONS.md) (architecture decisions), [docs/CONVENTIONS.md](docs/CONVENTIONS.md) (security and code rules).

## Licence

MIT (see [LICENSE](LICENSE)). The programs and fonts MetaForge bundles, and Microsoft's WebView2 loader linked into it, are described in [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES), and every Rust crate and npm package compiled into it is listed with its licence texts, and the loader's, in [THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt). The installers put all three in the installation folder.

MetaForge builds on ExifTool by Phil Harvey, qpdf by Jay Berkenbilt and Manfred Holger, and Tauri; MAT2 showed the way for cleaning Office files.
