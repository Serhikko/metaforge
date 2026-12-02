# MetaForge — Round 2 Skeptical Review of `docs/PLAN.md`

- **Perspective:** principal Rust/Tauri engineer and security auditor
- **Date:** 2026-12-02 · **Reviewed:** the Round 1 draft of `docs/PLAN.md` (2026-12-01)
- **Status:** Input for Round 3 reconciliation. `docs/PLAN.md` and `docs/DECISIONS.md` are untouched; every proposed change is collected in §6. Once Round 3 has folded the accepted items into those two files, this review is archival and need not be read at session start.

---

## 1. Verdict

The plan is a good product brief and a thin engineering spec. Its instincts are right: Save-as-Copy by default, no shell, in-memory OOXML handling, refusing incremental PDF updates, a startup orphan sweep, thin commands over testable engines, and an honest list of open trade-offs.

Several load-bearing assumptions are nevertheless false on a current Windows 11 + Microsoft 365 machine, and three of them undercut headline features:

1. **ZIP entry timestamps are not a timestamp layer in Office files.** Office writes 1980-01-01 into every entry, and the next save in Word erases anything else (N1).
2. **The mismatch detector as specified flags essentially every real file.** Word stores minutes, not seconds, and copying a file legitimately splits the layers (N2, N3).
3. **ExifTool cannot write MP3, FLAC, WAV or MKV at all** (nor AVI or OGG), so the edit and "Strip All" the plan promises for audio and Matroska cannot be built on it (E1).

Two security controls are weaker than the plan believes: the ExifTool tag-name regex admits file-moving pseudo-tags and file-importing options (E2), and "atomic replace" silently drops ACLs and Mark-of-the-Web depending on which Windows API implements it (F1).

None of this needs a different architecture. It needs the plan corrected before code exists.

### The twelve changes that matter most

| # | Change | Findings |
| --- | --- | --- |
| 1 | Treat ZIP entry times as a privacy field to normalise to 1980-01-01, not a layer to sync | N1, O2 |
| 2 | Replace tolerance-based "mismatch detection" with explained rules and per-producer precision | N2, N3 |
| 3 | Take audio and Matroska out of edit/strip scope; generate the capability table from ExifTool | E1 |
| 4 | Tag names for writes come from a server-side catalogue; the regex is only a syntax check | E2 |
| 5 | Paths never arrive from JS: Rust mints opaque file IDs from native drop and dialog events | T4, W1 |
| 6 | Choose the replace primitive deliberately (`ReplaceFileW`) and write down what is preserved | F1 |
| 7 | PDF: lopdf is now a defensible start, with mandatory prune + `/ID` + trailer handling and a corpus spike with exit criteria | T1 |
| 8 | Replace the byte-scan "Verified Clean" with structural verification and payload invariants | P1, F2 |
| 9 | OOXML: discover parts by relationship type, detect broadly, remove narrowly, publish a coverage matrix | O1, O4, O5 |
| 10 | ExifTool hygiene: `-config ""` first, clean environment, temp-copy writes, colour- and orientation-preserving strip | E3–E6 |
| 11 | Session undo: tie backup lifetime to a delete-on-close handle, or cut it from v1 | F4, S3 |
| 12 | Claims match tests: no "forensic", "verified clean" or "zero outbound" without a test behind it; state that timestamp edits are detectable | N4, W8, S6 |

---

## 2. How to read this

**Evidence tags** on each finding:

- **[T]** — tested on this machine on 2026-12-01 and 2026-12-02 (Windows 11 build 26300, NTFS, Microsoft 365 build 16.0.20625) with throwaway synthetic files. Raw results in Appendix A; the scripts and a recorded run are in `scripts/labs/`.
- **[S]** — read in the primary source or official documentation during this review. Versions and sources in Appendix B.
- **[K]** — reviewer knowledge, not re-verified in this pass. Each should be confirmed by the spike or test named in its fix before it is treated as fact.

**Severity:** **Blocker** = resolve in Round 3, before M1. **High** = resolve before the milestone that builds it. **Medium**, **Low** = fix in passing.

**Disclosure.** A broad primary-source research pass was cut short before it finished. The sources it had already downloaded were checked directly against the key claims, so [K] items are more numerous than intended. A second, independent pass then fact-checked this document against those sources and the test outputs. Its corrections are applied, and the gaps it found in the tests were closed with further runs. Two of the starting assumptions were wrong and are corrected here: current lopdf does reconstruct damaged cross-reference tables, and ExifTool's large-file support is on by default. A third is unsettled: the Windows ExifTool launcher appears to run Perl in-process rather than as a child process, but I saw that only in a summary of its author's description, so E12 asks for a process-tree check.

**Not reviewed:** UI/UX detail, macOS/Linux behaviour, performance tuning.

---

## 3. The five Section 8 trade-offs

### T1 — PDF engine: `lopdf` vs `qpdf` vs hybrid

**Verdict.** `lopdf` alone is an acceptable *starting* engine, but only with the mandatory handling below, and ADR-008 should be decided by a time-boxed corpus spike rather than by argument. Reject the "lopdf for edits + `qpdf --linearize` for scrub" hybrid: it means two parsers that can disagree, and linearisation is not what removes old data.

**The plan's premise is partly outdated [S].** lopdf 0.47.0 (2026-11-04) reconstructs damaged cross-reference tables (and reports it through `xref_recovery`), enforces nesting and decompression limits, can write object streams and cross-reference streams (`save_modern`, `SaveOptions`), drops the original object-stream, xref-stream and linearisation objects on save, and has password and `was_encrypted()` APIs.

**What is still wrong or risky:**

1. **Real numbers are stored as `f32` [S].** Every real in every dictionary and array is parsed to single precision and re-serialised, so values with more than about seven significant digits change silently on any save. Ordinary office PDFs survive; geospatial and measurement dictionaries and CAD transforms do not. qpdf keeps numeric tokens as written [K].
2. **A save is not a scrub [S].** `save()` writes every object held in memory. Unreachable objects, such as an Info dictionary or XMP stream that an incremental update made before MetaForge saw the file replaced under a different object number, are written back unless `prune_objects()` is called. The plan prunes only on "Strip All", so an ordinary edit can re-emit old metadata.
3. **The trailer is copied as-is [S].** `/ID` survives and links the scrubbed copy to the original. Upstream has an open bug where saving corrupts an existing `/Prev` pointer (#575, Sept 2026).
4. **Young, fast-moving code [S].** Nine releases in 2026, MSRV 1.88. `reader.rs` grew from 54 KB (0.43, June) to 122 KB (0.47, November), so the recovery logic is months old. At least 88 open issues, including panics on malformed input (#440, #441), a 2024 request to replace panics with errors (#285), and encryption bugs (#574, #584, #608). The repository has no fuzz targets, and I found no OSS-Fuzz project for it. qpdf has been in OSS-Fuzz for years.
5. **Whole file in memory [S].** Loading reads the file to the end and then builds an object tree.
6. **Encryption semantics [S].** lopdf decrypts on load when it can (an empty user password, or a password that was supplied). After that, `is_encrypted()` is false and `was_encrypted()` is true. When it cannot decrypt, the load still succeeds but returns before loading any objects, `is_encrypted()` is true and `was_encrypted()` is false. Neither call alone describes the file. If the plan's "detect `/Encrypt` and refuse" checks only `is_encrypted()`, an owner-password-only PDF is silently saved unprotected. If it checks only `was_encrypted()`, a password-locked PDF passes as an empty document.

**qpdf facts for the comparison [S].** Version 12.4.2 (2026-09-26), Apache-2.0. A normal rewrite discards objects not reachable from the trailer (`--preserve-unreferenced` is the opt-out). `--remove-info` keeps `/ModDate`, and `--remove-metadata` removes only the catalog-level `/Metadata`, so those two flags alone are not a full strip. It preserves encryption unless `--decrypt` is given, has `--deterministic-id`, and exits 0, 2 (errors) or 3 (warnings only). The official Windows zips are 24–29 MB including development files (28.2 MB for the 64-bit MSVC build); the runtime subset is smaller and should be measured.

**Do this:**

- **(a)** Lock ADR-008 as: lopdf pinned to an exact version behind a `PdfEngine` trait; qpdf is the test oracle from day one and the documented fallback writer.
- **(b)** On every save, edit or strip: remove stale trailer keys (`Prev`, `XRefStm`), call `prune_objects()`, then save. On Strip, regenerate both `/ID` strings. Never use `IncrementalDocument`.
- **(c)** Decide the refuse-or-warn list now. Signed (any signature field or `/ByteRange`): warn that saving invalidates the signatures. `is_encrypted() || was_encrypted()`: refuse in v1. `xref_recovery` = reconstructed: read-only in v1. PDF/A marker in XMP: warn that Strip removes conformance. Larger than a cap chosen from the spike's memory numbers: refuse.
- **(d)** Replace the byte scan with structural verification (P1).
- **(e)** Spike, at most two days, as the first task of M4, before any PDF engine code. Run load → prune → save over at least 300 real-world PDFs from a public corpus (not committed). Record load failures, panics (behind `catch_unwind`), `qpdf --check` on each output, page-raster equality before and after, size change and peak memory. Write the exit criteria before running, for example: at least 98 % load, no escaping panic, no raster difference, no `qpdf --check` error. If it fails, ship qpdf as the writer. That amends LOCKED ADR-001 ("Native Rust for PDF") and needs the project owner's sign-off.
- **(f)** If lopdf ships, document the `f32` limitation.

### T2 — OOXML XML mutation: streaming vs DOM

**Verdict.** Hybrid, but not "a DOM for the small parts". Use a typed read-modify-write model for the five small well-known parts and a streaming event filter for story parts. Do not add a general DOM crate.

**Why:**

- `docProps/core.xml` is unforgiving **[T]**. Opened through automation (Word with repair disabled, Excel in its default load mode), both refuse a file whose `dcterms:created` lacks `xsi:type="dcterms:W3CDTF"`. Word also refuses a duplicated core property, a non-numeric `cp:revision`, a value that is not a date, and a DOCTYPE declaration in that part. Word accepts date-only, offset and fractional-second forms. "Insert the missing element" must therefore mean "ensure exactly one, correctly typed", which is a typed writer's job.
- quick-xml events carry their raw bytes, so passing unmodified events through a `Writer` should leave untouched XML byte-identical **[K — prove with test 4 below]**.
- Namespace prefixes are arbitrary. `dc:` is a convention, and Strict OOXML uses different namespace URIs (`http://purl.oclc.org/ooxml/...`) **[K]**. Matching on literal prefixes is a latent bug.
- Sheet XML can be hundreds of megabytes. A DOM costs several times the file size **[K]**.

**Do this:**

1. `core.xml`, `app.xml`, `custom.xml`, `*.rels` and `[Content_Types].xml`: parse into typed structs that keep unknown child elements verbatim, and re-serialise canonically. Office rewrites these parts on every save anyway. Unit-test against the rejection list in Appendix A.6.
2. Story parts (document, headers, footers, footnotes, endnotes, comments, sheets, slides): quick-xml `NsReader` → small state machine → `Writer`, with a depth-tracked skip for removals and attribute rewriting for anonymisation. Match on namespace URI plus local name.
3. Reject any part that contains a DOCTYPE, uses an encoding other than UTF-8 or UTF-16, or nests deeper than a fixed limit.
4. Property test over every part of every fixture: a no-op edit produces byte-identical output.
5. Copy unchanged ZIP entries raw (O2), so XML fidelity only matters for parts that are actually edited.

### T3 — ExifTool packaging and updates on Windows

**Verdict.** `bundle.resources` plus `std::process::Command` is correct (not `externalBin`, not the shell plugin). The "hundreds of small files" concern is minor. The real gaps are provenance, update cadence, config and environment isolation, and licence notices.

**Facts [S].** The official package is `exiftool-13.64_64.zip` (11.2 MB): `exiftool(-k).exe`, which must be renamed, plus `exiftool_files/`. exiftool.org publishes SHA-256, SHA-1 and MD5 for each file in `checksums.txt`. The "production" release is 13.55; later versions are development releases. 2026 had five security-relevant releases: 13.50 (macOS only), 13.53 (Windows only), 13.54, 13.59, and 13.60 (HTML injection in `-htmlDump`). The official install notes warn that Windows Defender can make exiftool hang or run slowly. Tauri's `resource_dir()` on Windows is simply the directory containing the executable.

**Do this:**

1. Add `scripts/fetch-exiftool.ps1`, pinned to an exact version and its SHA-256 from `checksums.txt`. Developers and CI use the same script, and the build fails on a mismatch. This is the integrity control.
2. Skip a runtime SHA-256 check. It would cover one executable while Perl loads hundreds of module and DLL files, and it runs inside the trust domain it claims to check. A startup `-ver` probe for presence and version is fine.
3. Map the resource explicitly (`"resources/exiftool/": "exiftool/"`) and resolve it through `BaseDirectory::Resource` in both dev and production. The plan's separate dev path is unnecessary **[S for the Windows resource directory; confirm `tauri dev` copies resources at M1]**. Normalise with `dunce::simplified` before handing the path to the child.
4. Write a version policy into the README: pin the newest release that contains every published security update, whether or not it is marked production, and bump whenever release notes mention a security update. Today that means 13.60 or later, not the production 13.55, which predates two of the five fixes above. Keep a "bump ExifTool" checklist (update hash, run the fixture suite). With no auto-updater, which is right for an offline tool, this is the only patch channel for a parser with a CVE history. Say so.
5. Ship `THIRD-PARTY-NOTICES` (ExifTool, the bundled Perl runtime, qpdf if adopted) and choose MetaForge's own licence now. The repository has none.
6. Cross-platform readiness is one abstraction: the launcher as `(program, leading_args, env)`. Windows runs `exiftool.exe`; macOS and Linux run a system `perl` with the `exiftool` script. Nothing more is needed in v1.

### T4 — Session path allow-list and drag-and-drop

**Verdict.** Do not verify paths that come from JS. Never accept them. The plan's question assumes dropped paths arrive through the `tauri://drag-drop` event, which is the JS-side view of an event Rust receives natively.

**Facts [S] (Tauri 2.13.0).** Rust receives `WindowEvent::DragDrop(DragDropEvent)` with `Enter`, `Over`, `Drop { paths, .. }` and `Leave` (also as `WebviewEvent::DragDrop`). The dialog plugin has a Rust API (`pick_files`, `blocking_pick_files`, `save_file`, `blocking_save_file`). The event-name validator accepts names such as `tauri://drag-drop`, so a Rust listener registered through the generic event system could plausibly be fed by frontend `emit` (**[K]**: I did not trace the emit path end to end). Application commands can be put behind capabilities through `tauri_build::AppManifest::commands`. With the native drop handler enabled, HTML5 drag-and-drop does not work inside the webview on Windows.

**Design:**

1. **Path ingress exists only in Rust:** the native drop event, a Rust-invoked open dialog, and process arguments if file associations are ever added. Each produces a random 128-bit `FileId` mapped to `{ path, file identity (volume serial + file ID), size, mtime at open }`. The UI receives `{ id, display name, parent folder for display }`.
2. **Commands take a `FileId` and a typed intent.** No command accepts a path. Save-as destinations come from a Rust-invoked save dialog, which is also the user's authorisation. Save-as-Copy names are derived in Rust.
3. **Before every read or write,** re-open the file and compare identity, size and mtime. A mismatch produces "file changed on disk — reload". This is the defence against swap races and against clobbering edits made in Word in the meantime.
4. **Capability file:** one window; no `fs`, `shell`, `opener` or `http` plugins; no dialog permission for JS; event permission limited to listening; commands declared through the app manifest; `withGlobalTauri` left off.
5. **Drop rules:** directories are rejected with a message in v1. A `.lnk` is treated as the shortcut file itself, and the UI says so. Paths under temp, mail or browser cache folders get a "this is a temporary copy" warning **[K]**. UNC paths are fine because they can only come from a native event.
6. **Windows consequences for the plan:** sidebar re-ordering cannot use HTML5 drag-and-drop while the native handler is on **[S]**. Never run elevated, because Explorer cannot drop onto an elevated window **[K]**. Add an `on_navigation` guard that allows only the app origin, so a dropped file can never navigate the webview if the handler is ever disabled **[S: API exists; K: behaviour]**.
7. **Isolation pattern:** not for v1. The realistic compromise path is covered in W2.

### T5 — Large media files and undo

**Verdict.** Yes to a threshold and to progress, but with one policy table rather than a streaming-event framework.

**Facts.** ExifTool writes by producing a new temporary file and renaming it **[K]**, so every write costs at least one full copy in I/O and free space regardless of save mode. A wall-clock per-command timeout (the plan suggests 30 s for images, configurable for large videos) is the wrong model for 5 GB on a USB stick: no fixed number fits. ExifTool's large-file support is enabled by default **[S]**.

**Do this:**

1. Check free space before any write: one file size on the target volume, plus one more on the undo volume if undo is kept.
2. Keep an undo backup only below a cap (the proposed 250 MB is reasonable). Above it, in-place overwrite needs an explicit "this cannot be undone" confirmation. Or cut undo (S3).
3. Get progress without a new protocol by polling the size of the temp output against the source size. The watchdog becomes "no growth for N seconds", not wall-clock time.
4. Cancel means kill the process and delete the temp output. The original is untouched because ExifTool only ever writes a temp copy (E5).
5. Keep long writes off the persistent reader: one `-stay_open` process for interactive reads, and a one-shot process per write job. Otherwise a 5 GB write freezes inspection of every other file.
6. Make `-ee` (embedded and timed metadata) an opt-in "deep scan" for video. The documentation warns it can increase processing time substantially **[S]**.
7. v1 video scope: inspect, plus a container-level strip with an honest residual report (E9). No per-tag video editing.
8. Detect cloud placeholder files (OneDrive Files On-Demand) and ask before reading, because inspection would trigger a multi-gigabyte download **[K]**.

---

## 4. Flaws the plan missed

### 4.1 Timestamps and NTFS

**N1 · Blocker · [T]** — **The ZIP layer is not a timestamp layer.** Every entry in files saved by current Word, Excel and PowerPoint carries 1980-01-01 00:00:00 in both the local and central headers. A normal save in Word resets any other value back to 1980 (tested). For Office-authored files "Layer 2" is therefore a constant, a mismatch against the other layers is guaranteed, and "Set All 3 Layers" writes a value Office never writes and erases on the next save. Non-1980 values do occur, from other producers and from any tool that re-zips **[K]**, which makes them a privacy leak (a real save or processing time), not a layer to synchronise.
**Fix:** rename Layer 2 to "Archive metadata". Inspect it (min/max, whether it matches the Office convention) and offer one action, "Normalise to 1980-01-01", which is what Office writes and what MAT2 does **[S]**. Treat 1980 as "not set", never as a mismatch. Cut "set ZIP entries to a chosen date" from v1. This narrows LOCKED ADR-002 and needs the project owner's agreement (§6).

**N2 · Blocker · [T]** — **The tolerances are wrong.** Word writes `dcterms:created` and `dcterms:modified` truncated to the minute (…T20:14:00Z for a file written at 20:14:15). Excel and PowerPoint keep seconds. A 1–2 second tolerance flags every genuine Word document, and "Sync OS → Internal" would write seconds that Word never writes.
**Fix:** a per-producer precision table (Word: minute. Excel, PowerPoint, PDF: second. ZIP: 2 s, local time. EXIF: second, zone-less unless an offset tag exists. NTFS: 100 ns. FAT/exFAT: coarser **[K]**). Compare at the coarser precision of the pair. When writing Word core properties, truncate to the minute.

**N3 · High · [T]** — **A "mismatch" is the normal state.** Copying a file gives it a new creation time while keeping the modified time, so Created ends up later than Modified. Editing and saving in Word a minute later kept the file-system creation time and `dcterms:created`, and moved only the two modified values. Add downloads, e-mail, archive extraction and cloud sync **[K]**, and almost every real file has diverging layers. An amber badge on nearly every file is noise, and it reads as an accusation.
**Fix:** replace the pairwise diff with a small rule set that explains. Examples: "file-system Created is later than Modified — typical of a copied or downloaded file" (info); "internal modified is more than a day later than the file-system modified time" (notable); "internal created is after internal modified", "date in the future", "1980 or 1601 sentinel value" (anomaly). Each rule has an id, a severity and a plain-English sentence, lives in Rust, and is table-tested.

**N4 · High · [T][K]** — **Timestamp edits are detectable. Do not imply otherwise.** After setting Created, Modified and Accessed to 2001–2002 the way the plan intends, the NTFS change time still showed the real moment of the edit, readable with one API call **[T]**. That field is not conclusive on its own, because a program that sets out to can rewrite it through a different documented API. The durable record is the `$FILE_NAME` times, the USN journal and the log file, which an ordinary program cannot rewrite **[K]**.
**Fix:** (1) one sentence in the UI and README: edits change what Explorer and most applications show, and are not hidden from forensic examination. (2) Do not add features whose only purpose is to defeat that, rewriting the change time included. (3) Lead with the inspector that explains why layers differ, and position editing as repair. "Make all the dates agree", pitched to students and lawyers without that sentence, invites exactly the wrong reading of the project.

**N5 · Medium · [T]** — **Layer 3 has four times; the plan models two.** Last-access updates are enabled on this machine, and reading a test file moved its access time from 2002 to the moment of the read. The inspector alters what it inspects.
**Fix:** show Accessed and Changed read-only. Record them before the first read, and open inspected files so the handle does not update access time (`SetFileTime` with the documented "do not update" sentinel) **[K]**.

**N6 · High** — **The IPC representation of time is unspecified.** FILETIME ticks exceed JavaScript's safe integer range, JS `Date` has millisecond resolution, and EXIF and ZIP times have no zone. NTFS round-trips 100 ns exactly **[T]**, so any truncation through the frontend is an observable change.
**Fix:** one Rust enum (`Instant { secs, nanos }`, `Local { fields }`, `WithOffset { .. }`) serialised as strings. The frontend sends intents ("set X to…", "copy A to B", "leave") and never echoes untouched values back. All formatting happens in one place.

**N7 · Medium · [S][T]** — **`set_times` details.** Opening a read-only file for write fails; an attributes-only handle works (tested). `std::fs::set_times` (stable since Rust 1.99, October 2026) opens with attribute-write access and backup semantics, so use it, or `OpenOptionsExt::access_mode`. `File::set_times` rejects a zero FILETIME.
**Fix:** pin the toolchain in `rust-toolchain.toml`. Current floors: lopdf 1.88, zip 1.89, `fs::set_times` 1.99.

**N8 · Medium · [T]** — **File-system tunnelling.** Deleting a file and creating a new one with the same name shortly afterwards gave the new file the old creation time. So did "rename away, then rename in". A replacing `MoveFileEx` and a POSIX-semantics rename did not.
**Fix:** tests must never recreate a same-named file in the same directory and then assert on creation time; use a fresh directory per test. Do not implement saving as a two-step swap (F1).

**N9 · Medium** — **File-system times do not travel.** E-mail attachments and web uploads carry bytes, not NTFS times **[K]**; a copy resets Created **[T]**. "Sync Internal → OS" only matters for local, USB and network-share workflows.
**Fix:** say so next to the Sync controls. Define the Save-as-Copy default explicitly: the copy gets current times unless the user chooses to carry or set them. Carrying the original's times onto a "clean" copy is itself leaking metadata.

**N10 · Medium · [K]** — **Volumes differ.** FAT32 and exFAT, which means most USB sticks, store coarser local-time stamps. Network shares may not store a creation time. Cloud-synced folders (OneDrive backs up Documents and Desktop by default on many Windows 11 setups) re-stamp files and keep earlier versions.
**Fix:** detect the volume's file system and show its precision. On cloud-synced paths, warn that the provider keeps earlier versions.

**N11 · Low · [K]** — **DST.** Convert UTC to local time with the zone rules in force on that date, not the current offset, or historic times shift by an hour.

### 4.2 Tauri v2, IPC and Windows packaging

**W1 · High · [S]** — **Application commands are not capability-gated unless you opt in.** §7 claims capabilities are limited to dialog, drag-drop and explicit commands, but that only binds your own commands if they are declared through `AppManifest::commands` and then allowed in a capability **[K: the default exposes app commands to every window]**.
**Fix:** declare every command in `build.rs` and allow each one explicitly. Review the capability file as code.

**W2 · High** — **The threat model names "frontend compromise" but not its vector.** This app renders attacker-controlled strings, namely every metadata value of every dropped file, in a privileged webview.
**Fix:** lint-ban `dangerouslySetInnerHTML` and `innerHTML`. Set a CSP with `script-src 'self'`, `object-src 'none'`, `base-uri 'none'`, `form-action 'none'`, and `connect-src` limited to Tauri's IPC endpoints **[K: exact tokens]**. Cap and virtualise values, so a 50 MB XMP packet or 100,000 tags cannot freeze the UI. Render control and bidirectional characters visibly. Add a fixture with script payloads in every editable field as a permanent regression test.

**W3 · Medium · [K]** — **A strict CSP collides with the chosen UI stack.** Radix and shadcn set inline `style` attributes, and starter templates often pull a web font from a CDN.
**Fix:** allow `style-src 'self' 'unsafe-inline'` while keeping scripts strict, and bundle fonts locally. Decide this in M1 rather than discover it in M6.

**W4 · High · [K]** — **Child-process hygiene is missing.** Without `CREATE_NO_WINDOW`, a console window flashes when a GUI process spawns a console program. Without a job object set to kill on close, a crashed app leaves ExifTool running with open file handles. Without a concurrent stderr drain, a full pipe buffer deadlocks the protocol.
**Fix:** one `spawn_sidecar()` helper that sets the creation flag, the job object, `env_clear()` plus a minimal environment (E3), a private working directory, and reader tasks for both pipes.

**W5 · High · [K]** — **`RunEvent::Exit` is not a guarantee.** It does not run on kill, crash or power loss, and should not be relied on at logoff or shutdown. The plan's startup sweep covers this only if the app is ever started again.
**Fix:** see F4.

**W6 · Medium · [S]** — **Ship one installer.** NSIS installs per-user without admin rights by default, which suits locked-down university machines. MSI adds a second upgrade, uninstall and QA matrix. WebView2 defaults to the download bootstrapper, so the installer fetches the runtime when it is missing.
**Fix:** NSIS only in v1, which drops the `.msi` named in LOCKED ADR-005 and so needs the project owner's agreement (§6). Record the WebView2 mode next to the "offline" claim. `embedBootstrapper` and `offlineInstaller` exist if a fully offline install matters.

**W7 · High** — **Code signing is absent from the plan.** An unsigned installer that bundles a Perl runtime will meet SmartScreen warnings and antivirus heuristics **[K]**. For a privacy tool, that costs trust at the first click.
**Fix:** decide in M1, not M7. Options: Azure Artifact Signing (Tauri's signing guide describes a `signCommand` setup for it; I saw that only in a summary, so re-check), SignPath Foundation for open source, or a purchased certificate. Check eligibility and price at decision time. A certificate carries the holder's legal name, which another privacy tool's README treats as a deliberate trade-off **[S]**. If unsigned, publish hashes and winget/Scoop manifests, and say why.

**W8 · High** — **"Zero outbound network requests" is asserted, not tested.** WebView2 is a full browser engine. wry disables SmartScreen and related features by default through browser arguments, and those defaults are lost if `additionalBrowserArgs` is ever set **[S]**. The runtime has update and diagnostic behaviour the app does not fully control **[K]**.
**Fix:** (1) M1 exit test: run the built app through a full session behind an outbound-deny firewall rule or packet capture that includes the `msedgewebview2.exe` children. (2) Set `incognito: true` on the window so the webview keeps no profile data from sessions that displayed user metadata **[S: option exists]**. (3) Claim only what the test shows.

**W9 · Medium · [K]** — **Controlled Folder Access** (Windows ransomware protection) blocks untrusted apps from writing in Documents, Pictures and Desktop, which is exactly where Save-as-Copy writes.
**Fix:** map that access-denied case to a specific message ("Windows blocked the save — allow MetaForge or choose another folder") and offer the save dialog.

**W10 · Medium · [K]** — **Long operations and panics.** Commands must be async with `spawn_blocking`. A panic inside a command has to become a typed error, or the frontend call can hang.
**Fix:** `catch_unwind` at the engine boundary, progress through a `Channel`, and cancellation tokens. A panic counts as a bug to fix, not an outcome to tolerate.

**W11 · Low · [S]** — **Tauri v3 is in alpha** (3.0.0-alpha.6) while 2.13 is stable. Build on 2.x with exact pins.

**W12 · Low** — **Decide file associations in or out.** "Open with MetaForge" adds a second path-ingress channel (process arguments and the single-instance callback), which must mint `FileId`s the same way. Recommendation: out for v1.

### 4.3 OOXML

**O1 · Blocker** — **Finding parts by path is wrong twice.** First, part names are conventions. The normative link is the relationship *type*, in both the Transitional and Strict URI families **[K]**. Second, the plan's list is already stale for Microsoft's own output **[T]**: current PowerPoint writes modern comments to `ppt/comments/modernComment_*.xml` with authors in `ppt/authors.xml`, not `ppt/commentAuthors.xml`. The plan would leave author identities in the file.
**Fix:** a registry of `{ relationship type → handler }`, walked from `/_rels/.rels`. Unknown part types are reported, not guessed. Fixtures from at least three producers.

**O2 · High · [T][S]** — **Re-zipping changes the container and can add metadata.** Office writes a recognisable container (Appendix A.3). The `zip` crate's default write timestamp is the current time when its `time` feature is enabled **[S]**, so by default every rewritten entry would record when MetaForge processed the file. A partial rewrite also yields a mixed container: in a .NET test, touched entries got different header fields and real timestamps and moved to the end, though Word still opened the file.
**Fix:** copy untouched entries with `raw_copy_file` **[S]** (compressed bytes and CRC preserved). Write touched entries with an explicit 1980-01-01 timestamp and no extra fields. Keep the original entry order. Never write "now". Do not claim the output is indistinguishable from Office output.

**O3 · Blocker · [S]** — **The `zip` crate is the riskiest dependency in the plan, not a detail.** Version 9.9.0 (2026-11-28). Five major versions since September 2025. MSRV 1.89. At least ten security advisories were published in November 2026 alone, including a high-severity denial of service in `ZipArchive::new` on a small crafted file (GHSA-w972-8m6f-772m, 2026-11-30), traversal bugs in extraction, and header-consistency bypasses. Upstream's security policy says that only the latest release is supported and that header-consistency enforcement is off by default in 9.x.
**Fix:** pin the exact version. `default-features = false` with deflate only: no legacy codecs, no encryption, no `time`. Never call extraction APIs. Run `cargo-deny` advisories in CI from M1. Run your own strict pre-validation over the central directory before the crate reads entries (O6). Budget time for major-version bumps. Revisit after M3 whether a small strict OPC-only reader/writer (stored and deflate only) would be less risk than this churn.

**O4 · High · [S]** — **"Deep Sanitize" overpromises.** Microsoft's Document Inspector covers comments, revisions, versions and annotations; properties and personal information; headers, footers and watermarks; hidden text; custom XML; invisible content. Excel adds hidden rows, columns and worksheets, hidden names, PivotTables and macros. PowerPoint adds revision tracking data, off-slide content and presentation notes. The plan removes comments, people, custom properties, thumbnails and custom XML.
**Fix:** publish a coverage matrix per format in the UI and the README, with three columns: Removed, Detected only, Not examined. Name the action after what it does. Detect broadly, because presence checks are cheap. Remove narrowly: only what has a tested graph cleanup.

**O5 · High · [T][K]** — **Leak locations: what fresh Microsoft 365 files contain, and what the plan covers.**
Present in freshly written files and not in the plan **[T]**: `w:rsid*` attributes and `w:rsids`, which are revision-session identifiers that link documents derived from one another (MAT2 strips them **[S]**); `w14:docId` and `w15:docId`; `x15ac:absPath` in `xl/workbook.xml`, which is the absolute folder the workbook was last saved in and usually contains the Windows user name; speaker-notes parts.
Already in the plan and confirmed present **[T]**: `word/people.xml` (new detail: its `presenceInfo` holds an account provider and a user id); `Company`, `Template` and `TotalTime` in `app.xml`; the slide thumbnail in `.pptx`.
From knowledge, to confirm with fixtures **[K]**: `cp:lastPrinted`, a third internal date the timestamp model lacks; `TargetMode="External"` relationships such as the attached template, which hold local or UNC paths; printer settings parts with printer and queue names; sensitivity-label metadata (`docMetadata/LabelInfo.xml`, `MSIP_Label_*`), where removal may breach corporate policy; pivot caches holding a copy of the source data; connections and external links; workbooks embedded behind charts; cropped-picture remnants; cached field results such as AUTHOR and FILENAME in body text.
**Fix:** each becomes a detector in M3: a finding with a location and a plain-English risk. v1 removal is limited to rsids, docIds, `absPath`, people, comments, custom properties, thumbnails, the SharePoint and document-management custom XML parts (O11), and tracked-change author and date attributes (O10).

**O6 · High · [T][S]** — **Parser-differential hardening.** Word and Excel both refuse a package with a duplicated main-part entry, and Word refuses a DOCTYPE in `docProps/core.xml` (other parts were not tested). A sanitizer that accepts what the consumer rejects, or reads a different entry than the consumer does, is how scrub bypasses happen.
**Fix:** reject before parsing: duplicate names (case-insensitive); names with a backslash, `..` or a leading slash; encrypted entries; methods other than stored and deflate; any local-versus-central header disagreement; a Unicode-path extra field that differs from the raw name (the subject of a November 2026 advisory); data before the first local header or after the end record; multi-disk archives. One typed error: "not a well-formed Office file".

**O7 · High · [S][K]** — **The zip-bomb limits reject real files and miss real bombs.** A 100:1 ratio cap is exactly Apache POI's default **[S]**, which is known for false "zip bomb detected" errors on real spreadsheets **[K]**, because XML compresses extremely well. Declared sizes can lie. A 500 MB total excludes decks with embedded video.
**Fix:** drop the ratio rule. Bound the bytes actually inflated with a counting reader (for example 256 MB per XML part and 1 GB in total). Keep the 10,000-entry cap. Never inflate media when writing; copy it raw. If an embedded-media detector is added (S2), it reads through the same counting reader and byte budget.

**O8 · High · [T]** — **Corruption rules differ per application, and the plan specifies only Word.** Word fails when comment parts are removed but their anchors remain, yet tolerates stale content-type overrides and dangling relationships. PowerPoint fails on a dangling relationship to a removed comment part, yet tolerates a stale override. Excel fails on a `<legacyDrawing>` whose relationship was removed, yet opened a file whose comments part was simply missing.
**Fix:** write the cleanup spec as a table per application (part → relationships → content type → in-part references). Always remove all four. Test every row against the real application.

**O9 · High · [T][K]** — **Excel notes are a four-piece structure:** the comments part, a VML drawing holding the note shapes, the `<legacyDrawing>` element in the sheet, and two relationships. All were present in the test file. The VML drawing can also host form controls, and threaded comments add `threadedComments`, `persons` and placeholder legacy notes **[K]**.
**Fix:** remove only the note shapes, or the whole drawing if nothing else is in it. Spec this before M3.

**O10 · High · [K]** — **Tracked changes.** `w:author` on `w:ins` and `w:del` in `word/document.xml` is a fraction of the problem. About two dozen revision elements carry author and date (moves, property changes, table changes) across every story part, and deleted text stays in `w:delText`. Anonymising authors while shipping the deleted text is the classic leak.
**Fix for v1:** detect, count and block ("contains N tracked changes including deleted text — accept or reject them in Word first"), with an explicit override. Rewrite author and date attributes across all story parts. Do not implement "accept all changes" natively.

**O11 · Medium · [K]** — **Deleting all of `customXml/` breaks things users care about:** bibliography sources (citations, and students are a target audience), data-bound content controls, and cover-page properties.
**Fix:** classify by root namespace. Remove SharePoint and document-management property parts by default; detect the rest.

**O12 · Medium · [K]** — **Lookalike inputs must be decided, not discovered:** macro-enabled files, templates, `.xlsb`, Strict OOXML, digitally signed packages, and OLE2-wrapped files. The last may be password-encrypted, rights-managed, or a renamed legacy `.doc`, and the plan's "decrypt in Office first" message is wrong for two of those three.
**Fix:** route on the main part's content type, reached through `/_rels/.rels`, not on directory names. One table: supported, read-only, or refused with a message.

**O13 · High · [T]** — **The fixture policy is ambiguous.** CONVENTIONS allows either programmatically generated fixtures or stored "sanitized dummy fixtures", and PLAN M3 asks for "real fixture" files. Neither says that fixtures must be Office-authored, or what sanitised means for a file Office wrote. Programmatic fixtures lack exactly the quirks that matter. But Office-authored fixtures embed the author's Office user name, account id and save path.
**Fix:** commit Office-authored synthetic fixtures, with a sanitisation checklist and a CI check that greps the unzipped fixtures for the developer's name, user name and machine name. Dogfood the tool on its own fixtures.

**O14 · Medium** — **"Corporate Clean" and "Fresh Document" are named but never defined.**
**Fix:** one table in PLAN (field → action per preset) before M3, or ship a single preset.

### 4.4 PDF

**P1 · Blocker · [K]** — **The byte-scan "Verified Clean" is unsound in both directions.** False clean: object streams compress ordinary objects, and strings may be hex, UTF-16 or escaped, so a raw scan cannot see them. False alarm: the author's name on the title page.
**Fix:** verify structure on the re-parsed output. (1) The trailer has no Info dictionary, or only the keys the user kept. (2) No `/Metadata` on the catalog, with per-object metadata streams reported. (3) Every object is reachable from the trailer. (4) There is a single revision. (5) Old values are searched in decoded strings and decompressed streams in every encoding, and reported by *location* (metadata structure versus page content) rather than as a boolean. (6) Cross-check by reading the output with ExifTool, an independent parser, and with `qpdf --check` in CI. Wording: "No document-level metadata structures remain", never "verified clean".

**P2 · High · [K]** — **The scrub inventory is too small.** Beyond the Info dictionary and catalog XMP: the trailer `/ID`; XMP document and instance IDs and history; per-object metadata streams; annotation author, date and contents (PDF comments are the same class of leak the plan handles for OOXML and ignores here); application-private data (`/PieceInfo`); embedded files; page thumbnails; embedded JPEG streams that still carry EXIF or XMP (ExifTool's `-ee` reads these **[S]**); form values; scripts; hidden layers; signature dictionaries.
**Fix:** detectors for all of them in v1. Removal for Info, all `/Metadata`, `/PieceInfo` and thumbnails; `/ID` is regenerated as in T1(b). Annotation-author anonymisation optional. The rest goes in the coverage matrix.

**P3 · High · [K]** — **Info and XMP can disagree.** If only one is edited, viewers may show the other. Editing XMP in place means editing RDF/XML with several equivalent serialisations, which is not a v1 job.
**Fix:** on edit, regenerate a minimal XMP packet from the edited fields, or drop XMP. If PDF/A markers are present, carry them over and warn.

**P4 · Medium · [S]** — **Text encoding.** Non-ASCII Info values need the right text-string encoding. lopdf provides `text_string()` and `decode_text_string()`.
**Fix:** use them, and test with Cyrillic and CJK names.

**P5 · Medium · [S]** — **ExifTool stays read-only for PDF.** Its own support table marks PDF writing with a caveat, and another tool built on it documents that the original metadata remains recoverable. This confirms ADR-001's reasoning.
**Fix:** use ExifTool's PDF *reading* as the independent cross-check in P1.

**P6 · Low · [K]** — **Routing.** The PDF header may follow leading junk, and PDF+ZIP polyglots exist.
**Fix:** require ZIP magic at offset 0 for OOXML, and reject a file that qualifies as both.

### 4.5 ExifTool

**E1 · Blocker · [S]** — **The format promise is false.** ExifTool's supported-types table lists MP3, FLAC, WAV, AVI, OGG/Opus, AAC, AIFF, ASF/WMA/WMV, Matroska/WebM, MPEG and M2TS as read-only. Writable: JPEG, PNG, WebP, HEIC/AVIF, TIFF, GIF, JXL, PSD, DNG and the major RAW formats, MP4/MOV/M4A. The plan lists `mp3` and `flac` (§2) and MKV, MP3, FLAC and WAV (§4) under edit and "Strip All".
**Fix:** a per-format capability table (inspect / edit / strip) built from ExifTool's own `-listwf` at startup and shown in the UI. Audio and Matroska are inspect-only in v1, which narrows the media coverage named in LOCKED ADR-001 and needs the project owner's agreement (§6). Do not add a second tagging engine in v1.

**E2 · Blocker · [S]** — **`^[A-Za-z0-9:_-]+$` is not an injection defence.** All of the following match it, and none is a plain metadata write. `FileName` and `Directory` rename or move the file and accept a full path. `HardLink` and `SymLink` create links. `FilePermissions`, `FileModifyDate` and `FileCreateDate` change the file system. `Geotag` reads a track-log file. The names `json`, `j` and `csv` followed by `=` are parsed as *import tags from this file* (the option parser matches them before tag assignment). A trailing `-`, which the regex admits, turns the assignment into the `-=` operator (remove from a list, or conditional delete-or-replace) instead of a plain write. A compromised frontend that controls a tag name and a value therefore gets file-move and file-read primitives through ExifTool.
**Fix:** for writes, the frontend never sends a free-form tag name. Rust accepts a tag only from a server-side catalogue: (tags read from this file ∪ a curated editable list) ∩ ExifTool's writable list − a denylist (the `System` group, the names above, anything not shaped `Group:Tag`). Always emit the fully qualified `-Group:Tag=`. Preset tag names are Rust constants. Keep the regex as a syntax check only.

**E3 · High · [S]** — **Config and environment isolation.** ExifTool auto-loads `.ExifTool_config`, which is arbitrary Perl, from the application directory or the home directory. Home is resolved from `EXIFTOOL_HOME`, `HOME`, `HOMEDRIVE`+`HOMEPATH`, and finally the *current directory*. A stray config changes behaviour; a hostile one is code execution in the sidecar. Loading is disabled by `-config ""`, which must be the first command-line argument and cannot appear in the argfile.
**Fix:** spawn `exiftool.exe -config "" -stay_open True -@ - -common_args …`. Call `env_clear()` and then set only what is required, with nothing Perl-related, so a user's own Perl installation cannot affect the bundled one **[K]**. Use an app-private empty working directory.

**E4 · High · [S]** — **Value passing is underspecified** ("`-escapeC` / escaped syntax"). The argfile is one argument per line with no quoting. Leading whitespace is stripped. A line starting with `#` is a comment, unless it starts with `#[CSTR]`, which makes the rest of the line a C-escaped string. `-ec` is a global switch that un-escapes every written value and also changes read output.
**Fix:** write every assignment as a `#[CSTR]-Group:Tag=<escaped value>` line. Escape backslash, CR, LF and control bytes, and reject NUL. Never enable `-ec`. Property-test the encoder with values such as a newline followed by `-FileName=x`, leading spaces, `#`, `<`, `=`, and non-BMP characters, asserting that the value read back equals the value sent.

**E5 · High · [S]** — **ExifTool must never touch the user's original.** By default it leaves `<file>_original` beside the file: an un-scrubbed copy, which is the exact leak ADR-004 exists to prevent.
**Fix:** one flow for both save modes: copy the original to an app temp file on the target volume → run `exiftool -overwrite_original` on the temp → verify (F2) → place it as the copy or replace the original (F1). Sweep `*_exiftool_tmp` leftovers on error.

**E6 · High · [S][K]** — **"Strip All" changes how photos look unless designed.** Per the documentation, `-all=` keeps the Adobe APP14 segment but removes colour-space information, so colours can change, and the documented remedy is to copy back the `ColorSpaceTags` shortcut **[S]**. It also removes Orientation, so portrait phone photos display rotated **[K]**.
**Fix:** strip means "remove everything, then copy back colour-space tags and Orientation" (confirm the exact arguments in M5), with an opt-in "also remove the colour profile". The fixture test compares decoded pixels and displayed orientation before and after.

**E7 · Medium · [S]** — **Read output silently hides duplicates.** With `-j`, tags with identical JSON names are suppressed unless family-4 group names make them unique.
**Fix:** request unique names (confirm the exact `-G` form in M5), use `-struct`, and return both print and numeric values. Decode stdout as bytes with lossy UTF-8; never assume valid UTF-8.

**E8 · Medium · [K]** — **Do not add a fingerprint.** When ExifTool writes XMP it records its toolkit string unless told not to.
**Fix:** add `-XMPToolkit=` to writes. Never write a MetaForge "Software" or "Producer" value. Decide whether an edit touches `ModifyDate` or `MetadataDate` (default: no).

**E9 · High · [S][K]** — **A video strip is partial by nature.** Timed and streamed metadata, such as GPS and telemetry tracks from dashcams, action cameras and drones, is read only with `-ee` **[S]** and is not removed by `-all=` **[K]**. QuickTime dates are UTC by specification but are often written as local time, and ExifTool's `QuickTimeUTC` option is off by default **[S]**.
**Fix:** after a video strip, run an `-ee` pass and report residual location and time tags as "could not be removed". Label the action "container tags only". Keep QuickTime dates out of naive mismatch rules.

**E10 · Medium · [K]** — **The Layer 1 model is too small for media.** "Internal created/modified" maps to three EXIF tags, but files carry many more dates: sub-second and offset tags, GPS date and time, IPTC, XMP including `MetadataDate` and history, PNG time chunks, QuickTime track and media dates, maker notes.
**Fix:** `TimestampReport.internal` becomes a list of `{ group, tag, value, kind }` taken from ExifTool's `Time` group. "Set dates" shows exactly which tags will change and which cannot.

**E11 · Medium · [S]** — **Framing.** Use a random numeric nonce per request instead of a monotonic counter (`-executeNUM` is echoed as `{readyNUM}`). Keep stdout JSON-only. Use `-echo4` to mark the end of each command on stderr. Treat any deviation as a desync: kill and respawn.

**E12 · High · [S][K]** — **Hostile-file parsing.** There were five security-relevant ExifTool releases in 2026 **[S]**. ExifTool chooses its parser from file content, so "we only route media to it" does not shrink the attack surface **[K]**.
**Fix:** the pin-and-bump policy in T3; a kill-on-close job object, plus an active-process limit of one once a process-tree check at M5 confirms the launcher starts no child; a per-read watchdog; a sidecar crash is an ordinary typed error.

**E13 · Medium · [S]** — **A free invariant.** ExifTool can hash image and media data (`ImageDataHash`, MD5 by default).
**Fix:** assert the payload hash is equal before and after every write, after confirming format coverage in M5.

**E14 · Low · [S]** — **Paths.** Keep `-charset filename=utf8`. Long-path support is switched on automatically on Windows when the required module is present.
**Fix:** add a fixture with a path longer than 260 characters and non-ASCII names, and strip any verbatim prefix before passing paths.

**E15 · Low** — **RAW writes.** Route RAW as inspect-only in v1: a damaged RAW is unrecoverable, and few users need the feature.

### 4.6 Save model, undo and the file system

**F1 · Blocker · [T]** — **"Atomically replace" hides a choice with security consequences.** Measured on NTFS, replacing an original that had Created = 2001, an explicit ACL entry, a `Zone.Identifier` stream (Mark-of-the-Web) and the Hidden attribute:

| Primitive | Created | Explicit ACL entry | Mark-of-the-Web stream | Attributes |
| --- | --- | --- | --- | --- |
| `MoveFileEx(REPLACE_EXISTING)` — what Rust's `fs::rename` calls first **[S]** | temp file's | lost | lost | lost |
| POSIX-semantics rename (`FileRenameInfoEx`) | temp file's | lost | lost | lost |
| `ReplaceFileW` | original's | kept | kept | kept |
| Rename away, then rename in | original's (tunnelled) | lost | lost | lost |

Losing the ACL can widen access to a confidential file on a share. Losing Mark-of-the-Web removes Protected View and macro blocking from a downloaded Office file **[K]**. An EFS-encrypted original would be replaced by a plaintext temp file **[K; not testable on Windows Home]**.
**Fix:** in-place save uses `ReplaceFileW`. The fallback, where it fails, is `MoveFileEx` plus an explicit copy of the security descriptor and attributes, with a warning. Read-only originals: replacement fails with access denied under every primitive tested, `ReplaceFileW` included **[T]**, so ask, then clear and restore the attribute. Hard links: the other names keep the *old* content under both `MoveFileEx` and `ReplaceFileW` **[T]**, so detect a link count above one and warn. For Save-as-Copy, decide and document what is carried. Recommendation: carry Mark-of-the-Web, because it is a security marker, and surface it as a finding, because it records where the file was downloaded from **[K]**.

**F2 · High** — **"Verify non-empty/valid header" is far too weak** for a tool whose failure mode is a corrupted thesis.
**Fix:** per-engine verification before replace. Re-open the output with the same engine. Check payload invariants (OOXML: every non-target part has identical name, CRC and size. Media: equal `ImageDataHash`. PDF: equal page count and equal hashes of non-metadata streams). Run the structural absence checks (P1). Only then replace.

**F3 · Medium** — **Compute the Before/After diff from the written temp file, re-read,** not from the intended edits. It then shows side effects (tool-added tags, a dropped colour profile) and becomes the user-facing form of F2.

**F4 · High · [K]** — **The undo store.** The exit hook is unreliable (W5). Un-scrubbed originals can sit in `%LOCALAPPDATA%` indefinitely after a crash. Backing up a 3 GB file across volumes is slow. "Wiped" means deleted, not erased. Uninstalling may leave the folder behind.
**Fix, if undo is kept:** create each backup with delete-on-close semantics and hold the handle for the session, so the OS removes it when the process ends for any reason short of power loss (the `tempfile` crate does this on Windows). Keep the startup sweep for the power-loss case. Add a size cap. Say "deleted", not "wiped". Otherwise cut undo (S3).

**F5 · Medium · [K]** — **Claims about the disk.** After an in-place overwrite, the old bytes remain in freed clusters, shadow copies, File History and cloud version history.
**Fix:** one sentence in the UI: MetaForge cleans the file you share; it does not erase earlier copies from your disk or cloud.

**F6 · Medium · [K]** — **Locks.** The plan handles "file open in Word". Also read with full sharing so MetaForge never blocks Office from saving, hold no handles on user files between operations, and detect changes since open (T4, step 3).

**F7 · Low** — **The `_metaforge` suffix advertises the tool in the file name.** Make it a setting. A save dialog also solves it.

---

## 5. Scope: cut, simplify, re-order

**S1 — The plan is four products:** an OOXML sanitizer, a PDF scrubber, a media tag editor over dozens of formats, and a timestamp tool — plus undo, diff, presets, two themes and two installers. With two contributors alternating and no CI, the likely outcome is four engines at 80 %. For a privacy tool, one missed field is a broken promise. Suggested v1 principle: **inspect everything, modify little, prove what you modified.**

**S2 — Cut or defer:**

| Item | v1 decision | Why |
| --- | --- | --- |
| Audio and Matroska edit/strip | Inspect only | ExifTool cannot write them (E1) |
| Video tag editing | Cut; keep container-level strip with a residual report | E9, T5 |
| RAW writes | Inspect only | E15 |
| Inline editing in "All Raw Tags" | Read-only table | Removes the arbitrary tag-name surface (E2) |
| Setting ZIP entry dates | Replace with "normalise" | N1 |
| Embedded-media EXIF scrub inside OOXML | Detect only | Puts temp files and a second engine in the loop |
| Tracked-change handling | Detect, block, anonymise authors | O10 |
| MSI installer | Cut; NSIS only | W6 |
| Unified `MetadataDocument` super-model | Per-engine DTOs plus a thin display projection | Avoids a lowest-common-denominator schema |
| Magic-byte table for media | Route OOXML and PDF natively; let ExifTool identify the rest | Less code, one authority |
| Isolation pattern, runtime SHA check | Do not build | T4, T3 |

**S3 — Session undo (LOCKED ADR-004; the project owner decides).** It is a non-default mode's safety net and it carries the plan's largest privacy-leak surface. Option A: cut it from v1, with in-place overwrite needing an explicit "cannot be undone" confirmation. Option B: keep it minimal as in F4. Recommendation: A.

**S4 — Add (cheap, high value):** CI at M1 (`windows-latest`: fmt, clippy with warnings denied, tests, `tsc`, `cargo-deny`); `rust-toolchain.toml` and exact pins for `tauri`, `zip`, `lopdf` and `quick-xml`; `LICENSE` and third-party notices; the coverage matrix; exit criteria for every milestone.

**S5 — Shift real-application verification left.** M7 is too late to learn that Excel repairs your output. An Office automation check is practical for local pre-release runs **[T]**: ten read-only opens of a document through Word automation took 2.1 seconds, and Word (opened with repair disabled) and PowerPoint (whose open call has no repair switch) both throw on a corrupt package. Excel throws on hard failures but opened some inconsistent files, so treat an Excel "opened" as weaker evidence. `scripts/labs/office-lab.ps1` is a starting point. Run the Open XML SDK validator in CI as a schema-level check: necessary, not sufficient **[K]**. Each engine milestone (M3, M4, M5) ends with its own real-application gate.

**S6 — Re-verify the competitor table before it becomes a README.** ExifCleaner's current README describes a security-hardened v4 that uses ExifTool's stay-open protocol, rejects MKV at intake and documents the PDF limitation **[S]**, and its release list runs to v4.8.0, so "largely unmaintained, blind strip-only" needs a re-check. MAT2 already removes rsids, cleans comment anchors and normalises ZIP timestamps **[S]**; cite it as prior art. Drop "forensic" and "verified clean" from positioning (P1, F5, N4).

**S7 — Suggested milestone order.** M1: scaffold, CI, the `FileId` IPC skeleton, the signing decision, the offline test. M2: the safety layer, with the F1 table turned into tests, and the timestamp rule engine. M3: OOXML read and detect, then core/app edit, then the narrow sanitize. M4: PDF spike, then engine. M5: ExifTool for images (inspect, edit, strip), then the inspect-only formats and the container-level video strip with its residual report. M6: UI. M7: packaging.

---

## 6. Proposed decision changes for Round 3

| ADR | Now | Proposal | Owner sign-off |
| --- | --- | --- | --- |
| 001 Hybrid engines | LOCKED | Keep. Media *write* scope narrows in v1: audio and Matroska inspect-only (E1), RAW inspect-only (E15), video limited to a container-level strip (S2). Add: qpdf is permitted as a test oracle, and becomes the PDF writer only if the M4 spike fails its exit criteria | **Yes** for the write scope; for qpdf only if the fallback triggers |
| 002 3-layer signature feature | LOCKED | Keep three-layer *inspection*. Layer 2 editing becomes "normalise ZIP times". The headline becomes the inspector that explains differences. Add the "edits are detectable" statement | **Yes** |
| 003 docx/xlsx/pptx | LOCKED | Keep. Add the supported / read-only / refused table (O12) | No |
| 004 Save model and undo | LOCKED | Keep Save-as-Copy as the default. Choose S3 option A or B. Replace "auto-wiped" with "deleted" | **Yes** |
| 005 Windows-first | LOCKED | Keep Windows-first. Drop the `.msi` the ADR names and ship the NSIS `.exe` only (W6) | **Yes** |
| 006 UI | LOCKED | Keep | No |
| 007 ExifTool bundling | PROPOSED | Lock: resources + pinned SHA-256 fetch script, no runtime hash check, `-config ""`, clean environment, newest release that contains all published security updates (T3, E3) | No |
| 008 PDF engine | PROPOSED | Lock: pinned lopdf behind a trait, with mandatory prune, `/ID` and trailer handling, structural verification, and a spike that decides the fallback (T1) | No |
| 009 (new) | — | IPC contract: opaque `FileId`s, Rust-side path ingress only, app-manifest-gated commands (T4, W1) | No |
| 010 (new) | — | In-place replace uses `ReplaceFileW`, with a written metadata-preservation policy (F1) | No |
| 011 (new) | — | OOXML container: relationship-type discovery, raw copy of untouched entries, 1980 stamps, strict ZIP pre-validation, pinned `zip` (O1–O3, O6) | No |
| 012 (new) | — | ExifTool write contract: server-side tag catalogue, `#[CSTR]` lines, temp-copy writes, generated capability table (E1, E2, E4, E5) | No |
| 013 (new) | — | Claims policy: coverage matrix; no "forensic", "verified clean" or "zero outbound" without a test (O4, P1, W8) | No |

**Questions for the project owner:**

1. Undo: cut from v1 (A), or keep it minimal (B)?
2. Do you need "set ZIP entry dates to a chosen value", or is "normalise to 1980" enough?
3. Is inspect-only acceptable in v1 for audio, MKV and RAW, and strip-only (no tag editing) for video?
4. Signing: are you willing to publish under a certificate that carries your legal name, or do you prefer unsigned with published hashes for v1?
5. If lopdf fails the spike, do you accept bundling qpdf (a C++ sidecar) for PDF writes?
6. Which licence will MetaForge use?
7. Is a single NSIS `.exe` installer acceptable for v1, with no `.msi`?

---

## Appendix A — Empirical results

Machine: Windows 11 build 26300, NTFS, PowerShell 7.7, Microsoft 365 build 16.0.20625 (x64). Office runs on 2026-12-01 and 2026-12-02. The NTFS results quoted are from the final run on 2026-12-02 and matched two earlier runs. All files were synthetic, created in a temp folder and deleted afterwards. Caveats: one machine, one Office build. Office was driven through automation with alerts off: Word with repair explicitly disabled, Excel in its default load mode, PowerPoint windowless (its open call has no repair switch). An Excel "opened" may include a silent repair. To reproduce, run the scripts in `scripts/labs/` (see the README there); `scripts/labs/expected-output/` holds a recorded run.

**A.1 Replace primitives** — see the table in F1.

**A.2 Other NTFS observations**

| Observation | Result |
| --- | --- |
| Delete a file, then create a new one with the same name | New file had the old creation time (tunnelling) |
| `MoveFileEx` or `ReplaceFileW` onto a read-only target | Access denied (both) |
| POSIX rename onto a read-only target | Error 5; succeeded only with the ignore-read-only flag |
| Open a read-only file for write | Denied (error 5). Opening for attribute access and setting times succeeded |
| `MoveFileEx` replace over a Hidden target | Succeeded; Hidden attribute lost |
| Change time after setting Created/Modified/Accessed to 2001–2002 | Showed the real time of the edit |
| 100 ns timestamp round trip | Exact |
| Plain file copy | Created = now; Modified, attributes and alternate stream carried over; explicit ACL entry not copied |
| Hard link, then replace one name (`MoveFileEx` or `ReplaceFileW`) | The other name still held the old content |
| Last-access updates | Enabled ("System Managed"); reading a file moved its access time from 2002 to the time of the read |

**A.3 ZIP container as written by Office** (docx 16 entries, xlsx 13, pptx 37 for a bare deck and 46 with a comment and speaker notes)

| Field | Value |
| --- | --- |
| Entry timestamp, local and central headers | 1980-01-01 00:00:00 on every entry |
| Version made by / needed | 0x002D / 20 (10 for the stored thumbnail) |
| General-purpose flags, method | 0x0006, deflate (the thumbnail is stored, flags 0) |
| Central extra field, external attributes | none, 0 |
| Local extra field | 0xA220 padding on five entries per file (three of 264 bytes, two of 520) |
| Order | `[Content_Types].xml`, `_rels/.rels`, main part, …, `docProps/core.xml` and `docProps/app.xml` last (the pptx thumbnail sits earlier) |

After a .NET `ZipArchive` rewrite of some parts: the touched entries had made-by 0x0014, flags 0x0000 and the real wall-clock time, and moved to the end. Word still opened the file. After a normal save in Word, every entry was back to 1980.

**A.4 Timestamps as Office writes them**

| Case | Internal (`dcterms`) | File system |
| --- | --- | --- |
| Word, first save | created = modified = …T20:14:00Z | created = written = …T20:14:15Z |
| Word, file-system times set to 2001/2002, then edited and saved 3 s later | still …T20:14:00Z (same minute, so not informative) | created = 2001-01-01 (kept), written = now |
| Word, second run, first save | created = modified = …T02:24:00Z, revision 1 | created = written = …T02:24:11Z |
| Word, second run, edited and saved in the next minute | created = …T02:24:00Z (kept), modified = …T02:25:00Z, revision 2 | created = …T02:24:11Z (kept), written = …T02:25:04Z |
| Excel, first save | …T20:14:20Z | …T20:14:20Z |
| PowerPoint, first save | …T20:14:22Z | …T20:14:22Z |

**A.5 Content of freshly written files**

- docx: `w:rsid*` attributes, `w:rsids`, `w14:docId` and `w15:docId` present. `people.xml` present; its `presenceInfo` has provider and user-id attributes. Comment parts: comments, commentsExtended, commentsIds, commentsExtensible.
- xlsx: `x15ac:absPath` present in `workbook.xml`. A note produces `comments1.xml`, `vmlDrawing1.vml`, `<legacyDrawing>` and two sheet relationships (comments, vmlDrawing).
- pptx: a comment produces `ppt/comments/modernComment_*.xml` and `ppt/authors.xml`. Notes produce `notesSlides` and `notesMasters`. `docProps/thumbnail.jpeg` present.

**A.6 What the applications tolerate** (Word opened with repair disabled; Excel in its default load mode; PowerPoint windowless). Ten read-only opens of a document through Word automation took 2.1 s.

| Word | Result |
| --- | --- |
| Comment parts deleted, anchors left (with or without relationships and overrides) | Fails |
| Full cleanup (parts, overrides, relationships, anchors) | Opens |
| Stale overrides left, or dangling relationships left (anchors removed) | Opens |
| Only anchors removed, comment parts still in the package | Opens, shows 0 comments — the data is still in the file |
| core.xml: `xsi:type` removed / not a date / duplicate property / non-numeric revision / DOCTYPE added | Fails |
| core.xml: date-only, `+02:00` offset, or seven fractional digits | Opens |
| `core.xml` and `app.xml` deleted | Opens |
| Duplicate `word/document.xml` entry, in either order | Fails |

| Excel | Result |
| --- | --- |
| Comments part deleted, everything else left | Opens |
| Comments part, its relationship and override removed; VML and `<legacyDrawing>` left | Opens |
| VML and its relationship removed, `<legacyDrawing r:id>` left | Fails |
| Full cleanup | Opens |
| Duplicate `xl/workbook.xml` entry; `xsi:type` removed from core.xml | Fails |

| PowerPoint | Result |
| --- | --- |
| Comment and author parts deleted; relationships and overrides left | Fails |
| Parts and overrides removed; relationships left (dangling relationship) | Fails |
| Parts and relationships removed; overrides left (stale override) | Opens |
| Parts, relationships and overrides removed | Opens |

## Appendix B — Versions and sources

| Component | Version read | Source |
| --- | --- | --- |
| lopdf | 0.47.0 (2026-11-04), MSRV 1.88 | crates.io; `github.com/J-F-Liu/lopdf` source (`reader.rs`, `writer.rs`, `processor.rs`, `object.rs`, `document.rs`) and issue tracker |
| qpdf | 12.4.2 (2026-09-26) | `qpdf.readthedocs.io` CLI reference and release notes |
| zip | 9.9.0 (2026-11-28), MSRV 1.89 | crates.io; `github.com/zip-rs/zip2` source, `SECURITY.md`, GitHub security advisories |
| quick-xml | 0.42.0 (2026-08-22) | crates.io (version only) |
| ExifTool | 13.64 (2026-11-16); production release 13.55 | `exiftool.org`: supported-types table, application documentation, Extra tags, config and install pages, version history, `checksums.txt`; `exiftool` script source |
| Tauri / wry | 2.13.0 (3.0.0-alpha.6 exists) / 0.58.2 | `github.com/tauri-apps/tauri` (`tauri-utils` config and platform, `tauri-runtime`, `tauri-build`, event code), `plugins-workspace` dialog plugin, `wry` |
| Rust | 1.100.1 (2026-11-27) | `RELEASES.md`; std Windows file-system source |
| Apache POI | `ZipSecureFile` defaults | `poi.apache.org` source |
| MAT2 | `libmat2/office.py`, `archive.py` | MAT2 repository |
| Document Inspector | — | Microsoft Support article on removing hidden data |
| ExifCleaner | README; release list to v4.8.0 | `github.com/szTheory/exifcleaner` |
