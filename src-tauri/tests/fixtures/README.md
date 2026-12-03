# Test Fixtures & Sanitization Checklist

All fixtures in this directory are **synthetic** and **sanitized** before commit (PLAN.md §5.1 `O13`). Never check in real personal, client, or academic documents.

## Included OOXML Fixtures (`ooxml/`)

Generated with desktop Microsoft 365 (Office build `16.0.20625`), then sanitized so every author, modifier, account identifier, folder path, company, and custom property uses strictly fictional values:

| File | Producer | Contents Exercised |
|---|---|---|
| `ooxml/word_sample.docx` | Microsoft 365 Word (`16.0.20625`) | Body paragraphs, header/footer parts, comment (`comments.xml`, `commentsExtended.xml`, `commentsIds.xml`, `commentsExtensible.xml`, `people.xml`), `w:rsid*` + `w:rsids`, `w14:docId` + `w15:docId`, `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml` |
| `ooxml/word_tracked.docx` | Microsoft 365 Word (`16.0.20625`) | Tracked insertion (`w:ins`) and tracked deletion (`w:del` / `w:delText`) with `w:author`, `w:date`, and `w16du:dateUtc`, plus `word/people.xml` |
| `ooxml/excel_sample.xlsx` | Microsoft 365 Excel (`16.0.20625`) | Visible `Summary` sheet + hidden `HiddenData` sheet, legacy cell note (`comments1.xml` + `vmlDrawing1.vml` + `<legacyDrawing>`), `x15ac:absPath` (synthetic folder path), `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml` |
| `ooxml/ppt_sample.pptx` | Microsoft 365 PowerPoint (`16.0.20625`) | Slide 1 with title text, modern comment (`ppt/comments/modernComment_*.xml` + `ppt/authors.xml`), speaker note (`notesSlide1.xml`), embedded slide thumbnail (`docProps/thumbnail.jpeg`), `docProps/core.xml`, `docProps/app.xml`, `docProps/custom.xml` |

> Note: LibreOffice was not installed in the environment where these fixtures were generated, so LibreOffice-authored OOXML files are not yet included. Non-Office producer behaviors (non-standard XML namespace prefixes, date-only / minute-precision W3CDTF dates, non-1980 ZIP timestamps, data descriptors) are exercised by programmatic fixtures in `src-tauri/tests/m3_ooxml.rs`.

## Mandatory Sanitization Checklist (for any future fixture)

Before committing any binary or archive fixture under `src-tauri/tests/fixtures/`:

1. **Core properties (`docProps/core.xml`):** Replace `dc:creator` and `cp:lastModifiedBy` with fictional names (`Alex Mercer`).
2. **Extended properties (`docProps/app.xml`):** Replace `Company`, `Manager`, and any non-default `Template` path with fictional values (`Northwind Research Lab`, `Morgan Hale`).
3. **Custom properties (`docProps/custom.xml`):** Only synthetic keys/values (e.g. `ProjectCode = NW-2026-01`).
4. **Comments, authors & people (`comments*.xml`, `people.xml`, `authors.xml`, `commentAuthors.xml`):** Replace all author names, initials, `providerId`, and `userId` with fictional values (`Alex Mercer`, `AM`, `SyntheticProvider`, `alex.mercer@example.invalid`). The only accepted `providerId` values are `SyntheticProvider` and Office's `None` (local account); no 16-hex-digit `userId`, no `Windows Live`, no `d.docs.live.net/` or `-my.sharepoint.com/personal/` addresses, and no `DESKTOP-`/`LAPTOP-` computer names.
5. **Local paths (`x15ac:absPath`, external rels, attached templates):** Replace with `C:\Synthetic\Northwind\...`; zero real `C:\Users\...`, `/Users/...`, `/home/...`, or UNC shares.
6. **Tracked changes (`w:ins`, `w:del`, etc.):** Replace `w:author` with fictional names.
7. **Printer settings & thumbnails:** No real printer queue blobs (`printerSettings*.bin`) and no thumbnails rendered from personal documents.
8. **Automated verification:** Both `cargo test --locked` (`checked_in_fixtures_contain_no_personal_data_leaks` in `src-tauri/tests/m3_ooxml.rs`) and `scripts/check-fixture-pii.ps1` (run by `.github/workflows/ci.yml`) unzip and scan every OOXML archive in this directory for the patterns above, and also flag the current Windows user name and computer name.
