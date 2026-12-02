<#
.SYNOPSIS
  Shows what desktop Word, Excel and PowerPoint write into OOXML files, and which inconsistent packages they refuse to open.

.DESCRIPTION
  Evidence for docs/PLAN_REVIEW.md: findings N1, N2, N3, O1, O2, O5, O6, O8, O9, T2, S5 and Appendix A.3 - A.6.

  The script starts hidden Word, Excel and PowerPoint instances through automation, creates SYNTHETIC files in a new
  folder under the system temp directory, inspects and modifies copies of them, and deletes the folder at the end.
  It never opens existing documents and prints no personal values (no names, paths or account ids).

  Close every Office application first and leave them closed until it finishes. The script refuses to start while one
  is running, and PowerPoint uses a single process, so a presentation opened during the run would be closed with it.

  Run it through run-office-lab.ps1, which adds a time limit in case a hidden Office dialog blocks.
  Needs PowerShell 7+ and desktop Microsoft Office. Takes about 30 seconds, plus up to a minute for the later-minute save.

.PARAMETER SkipLaterMinuteSave
  Skip the test that waits for the clock to reach the next minute before saving a document a second time.
#>
param([switch]$SkipLaterMinuteSave)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
function Say($s) { [Console]::Out.WriteLine($s); [Console]::Out.Flush() }

if (Get-Process WINWORD, EXCEL, POWERPNT -ErrorAction SilentlyContinue) {
  Say 'ABORT: an Office application is running. Close Word, Excel and PowerPoint and run again.'
  exit 2
}

$lab = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-office-lab-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $lab | Out-Null
$m = [Type]::Missing

# ---------- ZIP helpers (read the headers directly; no library interpretation) ----------
function Get-ZipCd($path) {
  $b = [IO.File]::ReadAllBytes($path)
  $i = $b.Length - 22
  while ($i -ge 0 -and -not ($b[$i] -eq 0x50 -and $b[$i + 1] -eq 0x4b -and $b[$i + 2] -eq 5 -and $b[$i + 3] -eq 6)) { $i-- }
  if ($i -lt 0) { throw 'no end-of-central-directory record' }
  $count = [BitConverter]::ToUInt16($b, $i + 10)
  $p = [int][BitConverter]::ToUInt32($b, $i + 16)
  for ($n = 0; $n -lt $count; $n++) {
    $nameLen = [BitConverter]::ToUInt16($b, $p + 28); $extraLen = [BitConverter]::ToUInt16($b, $p + 30); $cmtLen = [BitConverter]::ToUInt16($b, $p + 32)
    $time = [BitConverter]::ToUInt16($b, $p + 12); $date = [BitConverter]::ToUInt16($b, $p + 14)
    $lho = [int][BitConverter]::ToUInt32($b, $p + 42)
    $lNameLen = [BitConverter]::ToUInt16($b, $lho + 26); $lExtra = [BitConverter]::ToUInt16($b, $lho + 28)
    [pscustomobject]@{
      Name       = [Text.Encoding]::UTF8.GetString($b, $p + 46, $nameLen)
      MadeBy     = '0x{0:X4}' -f [BitConverter]::ToUInt16($b, $p + 4)
      Need       = [BitConverter]::ToUInt16($b, $p + 6)
      Flags      = '0x{0:X4}' -f [BitConverter]::ToUInt16($b, $p + 8)
      Method     = [BitConverter]::ToUInt16($b, $p + 10)
      Stamp      = '{0:D4}-{1:D2}-{2:D2} {3:D2}:{4:D2}:{5:D2}' -f (1980 + ($date -shr 9)), (($date -shr 5) -band 15), ($date -band 31), ($time -shr 11), (($time -shr 5) -band 63), (($time -band 31) * 2)
      Extra      = $extraLen
      ExtAttr    = '0x{0:X8}' -f [BitConverter]::ToUInt32($b, $p + 38)
      LFlags     = '0x{0:X4}' -f [BitConverter]::ToUInt16($b, $lho + 6)
      LExtra     = if ($lExtra -ge 4) { '0x{0:X4}/{1}' -f [BitConverter]::ToUInt16($b, $lho + 30 + $lNameLen), $lExtra } else { 'none' }
      LStampSame = ([BitConverter]::ToUInt16($b, $lho + 10) -eq $time -and [BitConverter]::ToUInt16($b, $lho + 12) -eq $date)
    }
    $p += 46 + $nameLen + $extraLen + $cmtLen
  }
}
function Show-Zip($label, $path) {
  $cd = @(Get-ZipCd $path)
  Say ("--- {0}: {1} entries" -f $label, $cd.Count)
  $cd | Group-Object MadeBy, Need, Flags, Method, Stamp, Extra, ExtAttr, LFlags, LExtra, LStampSame | ForEach-Object {
    $e = $_.Group[0]
    Say ("    {0,2} entries: madeBy={1} need={2} flags={3} method={4} stamp={5} centralExtraLen={6} extAttr={7} localFlags={8} localExtra(id/len)={9} localStampSame={10}" -f $_.Count, $e.MadeBy, $e.Need, $e.Flags, $e.Method, $e.Stamp, $e.Extra, $e.ExtAttr, $e.LFlags, $e.LExtra, $e.LStampSame)
  }
  Say ("    order: " + (($cd | ForEach-Object Name) -join ' | '))
}
function Read-Entry($path, $name) {
  $z = [IO.Compression.ZipFile]::OpenRead($path)
  try { $e = $z.GetEntry($name); if (-not $e) { return $null }; $r = [IO.StreamReader]::new($e.Open()); try { $r.ReadToEnd() } finally { $r.Dispose() } } finally { $z.Dispose() }
}
function Get-Text($z, $name) { $r = [IO.StreamReader]::new($z.GetEntry($name).Open()); try { $r.ReadToEnd() } finally { $r.Dispose() } }
function Add-Text($z, $name, $text) { $e = $z.CreateEntry($name); $w = [IO.StreamWriter]::new($e.Open(), [Text.UTF8Encoding]::new($false)); try { $w.Write($text) } finally { $w.Dispose() } }
function Set-Text($z, $name, $text) { $z.GetEntry($name).Delete(); Add-Text $z $name $text }
# Copies $src to a new file in the lab folder and lets $edit change the copy through .NET's ZipArchive.
function New-Variant($src, $name, [scriptblock]$edit) {
  $dst = Join-Path $lab $name
  Copy-Item -LiteralPath $src -Destination $dst
  $z = [IO.Compression.ZipFile]::Open($dst, 'Update')
  try { & $edit $z } finally { $z.Dispose() }
  $dst
}
# One line with all three "layers": internal dates, file-system times, ZIP entry stamps.
function Layers($label, $path) {
  $core = Read-Entry $path 'docProps/core.xml'
  $d = ([regex]::Matches($core, '<dcterms:(created|modified)[^>]*>([^<]*)</dcterms:\1>') | ForEach-Object { $_.Groups[1].Value + '=' + $_.Groups[2].Value }) -join ' '
  $rev = ([regex]::Match($core, '<cp:revision>([^<]*)</cp:revision>')).Groups[1].Value
  $i = Get-Item -LiteralPath $path
  $cd = @(Get-ZipCd $path)
  $non1980 = @($cd | Where-Object { $_.Stamp -ne '1980-01-01 00:00:00' }).Count
  Say ("{0}" -f $label)
  Say ("    internal: {0} revision={1}" -f $d, $rev)
  Say ("    file system: created={0:yyyy-MM-ddTHH:mm:ss}Z written={1:yyyy-MM-ddTHH:mm:ss}Z | zip entries not stamped 1980-01-01: {2} of {3}" -f $i.CreationTimeUtc, $i.LastWriteTimeUtc, $non1980, $cd.Count)
}

$docx = Join-Path $lab 'word.docx'; $xlsx = Join-Path $lab 'excel.xlsx'; $pptx = Join-Path $lab 'ppt.pptx'
$word = $null; $xl = $null; $pp = $null
try {
  # =====================================================================================================
  # Word
  # =====================================================================================================
  $word = New-Object -ComObject Word.Application
  $word.Visible = $false; $word.DisplayAlerts = 0
  Say ("Windows build {0} | PowerShell {1} | Office build {2} | run at {3:yyyy-MM-dd HH:mm:ss}Z" -f [Environment]::OSVersion.Version.Build, $PSVersionTable.PSVersion, $word.Build, [datetime]::UtcNow)
  Say 'All files are synthetic and live in a new folder under the system temp directory.'

  # Saved first so that the later-minute save (section 6) has to wait as little as possible.
  $minuteDoc = Join-Path $lab 'minute.docx'
  $doc = $word.Documents.Add(); $doc.Content.Text = 'Synthetic test content for review'
  $doc.SaveAs2($minuteDoc, 16, $false, '', $false); $doc.Close(0)
  $minuteFirstSave = Get-Date

  $doc = $word.Documents.Add(); $doc.Content.Text = 'Synthetic test content for review'
  [void]$doc.Comments.Add($doc.Range(0, 9), 'Synthetic comment')
  $doc.SaveAs2($docx, 16, $false, '', $false); $doc.Close(0)

  Say ''
  Say '=== 1. Word: the three layers right after a first save ==='
  Layers 'word.docx (one comment), first save' $docx
  Show-Zip 'word.docx as written by Word' $docx

  Say ''
  Say '=== 2. Word: what a fresh file contains (names and yes/no only) ==='
  $core = Read-Entry $docx 'docProps/core.xml'
  Say ('core.xml date elements : ' + (([regex]::Matches($core, '<dcterms:(created|modified)[^>]*>[^<]*</dcterms:\1>') | ForEach-Object Value) -join '  '))
  Say ('core.xml child elements: ' + (([regex]::Matches($core, '<((?:dc|cp|dcterms):\w+)') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique) -join ', '))
  $app = Read-Entry $docx 'docProps/app.xml'
  Say ('app.xml child elements : ' + (([regex]::Matches($app, '<(\w+)[ >]') | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique) -join ', '))
  $d = Read-Entry $docx 'word/document.xml'; $st = Read-Entry $docx 'word/settings.xml'
  Say ('document.xml has w:rsid* attributes: ' + [bool]($d -match 'w:rsid') + ' | settings.xml has w:rsids: ' + [bool]($st -match '<w:rsids>') + ', w14:docId: ' + [bool]($st -match 'w14:docId') + ', w15:docId: ' + [bool]($st -match 'w15:docId'))
  Say ('comment anchors in document.xml: ' + (([regex]::Matches($d, '<w:(commentRangeStart|commentRangeEnd|commentReference)\b') | ForEach-Object { $_.Groups[1].Value }) -join ', '))
  $cm = Read-Entry $docx 'word/comments.xml'
  Say ('w:comment attributes: ' + ((([regex]::Matches($cm, '<w:comment\b([^>]*)>') | Select-Object -First 1).Groups[1].Value -replace '="[^"]*"', '') -replace '\s+', ' ').Trim())
  $ppl = Read-Entry $docx 'word/people.xml'
  if ($ppl) { Say ('people.xml present | presenceInfo has a provider attribute: ' + [bool]($ppl -match 'w15:providerId=') + ', a user-id attribute: ' + [bool]($ppl -match 'w15:userId=')) } else { Say 'people.xml absent' }

  Say ''
  Say '=== 3. Word: which inconsistent packages open (Documents.Open, read-only, OpenAndRepair:=False, alerts off) ==='
  function Test-WordOpen($label, $path) {
    try {
      $o = $word.Documents.Open($path, $false, $true, $false, $m, $m, $m, $m, $m, $m, $m, $false, $false)
      $t = ($o.Content.Text -replace '\s+', ' ').Trim(); $n = $o.Comments.Count
      $o.Close(0)
      Say ("{0,-66} OPENED  comments={1}  text='{2}'" -f $label, $n, $t.Substring(0, [Math]::Min(34, $t.Length)))
    } catch { Say ("{0,-66} FAILED  {1}" -f $label, (($_.Exception.Message -replace '\s+', ' ').Trim())) }
  }
  $partRx = '^word/(comments|commentsExtended|commentsIds|commentsExtensible|people)\.xml$'
  $ovrRx = '<Override\b[^>]*PartName="/word/(comments|commentsExtended|commentsIds|commentsExtensible|people)\.xml"[^>]*/>'
  $relRx = '<Relationship\b[^>]*Target="(comments|commentsExtended|commentsIds|commentsExtensible|people)\.xml"[^>]*/>'
  function Remove-Parts($z) { @($z.Entries | Where-Object { $_.FullName -match $partRx }) | ForEach-Object { $_.Delete() } }
  function Remove-Overrides($z) { Set-Text $z '[Content_Types].xml' ((Get-Text $z '[Content_Types].xml') -replace $ovrRx, '') }
  function Remove-Rels($z) { Set-Text $z 'word/_rels/document.xml.rels' ((Get-Text $z 'word/_rels/document.xml.rels') -replace $relRx, '') }
  function Remove-Anchors($z) {
    $x = Get-Text $z 'word/document.xml'
    $x = $x -replace '<w:commentRangeStart\b[^>]*/>', '' -replace '<w:commentRangeEnd\b[^>]*/>', ''
    $x = [regex]::Replace($x, '<w:r\b[^>]*>(?:(?!</w:r>).)*<w:commentReference\b[^>]*/>(?:(?!</w:r>).)*</w:r>', '', 'Singleline')
    Set-Text $z 'word/document.xml' $x
  }
  function Edit-Core($z, [scriptblock]$f) { Set-Text $z 'docProps/core.xml' (& $f (Get-Text $z 'docProps/core.xml')) }

  Test-WordOpen 'W0  untouched Word-written file' $docx
  Test-WordOpen 'W1  comment parts deleted; overrides, relationships, anchors left' (New-Variant $docx 'w1.docx' { param($z) Remove-Parts $z })
  Test-WordOpen 'W2  parts + overrides removed; relationships, anchors left' (New-Variant $docx 'w2.docx' { param($z) Remove-Parts $z; Remove-Overrides $z })
  Test-WordOpen 'W3  parts + overrides + relationships removed; anchors left' (New-Variant $docx 'w3.docx' { param($z) Remove-Parts $z; Remove-Overrides $z; Remove-Rels $z })
  Test-WordOpen 'W4  full cleanup (parts, overrides, relationships, anchors)' (New-Variant $docx 'w4.docx' { param($z) Remove-Parts $z; Remove-Overrides $z; Remove-Rels $z; Remove-Anchors $z })
  Test-WordOpen 'W5  parts + relationships + anchors removed; stale overrides left' (New-Variant $docx 'w5.docx' { param($z) Remove-Parts $z; Remove-Rels $z; Remove-Anchors $z })
  Test-WordOpen 'W6  parts + overrides + anchors removed; dangling relationships left' (New-Variant $docx 'w6.docx' { param($z) Remove-Parts $z; Remove-Overrides $z; Remove-Anchors $z })
  Test-WordOpen 'W7  only anchors removed (comment parts still in the package)' (New-Variant $docx 'w7.docx' { param($z) Remove-Anchors $z })
  Test-WordOpen 'W8  core.xml: xsi:type removed from dcterms:created' (New-Variant $docx 'w8.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<dcterms:created) xsi:type="dcterms:W3CDTF"', '$1' } })
  Test-WordOpen 'W9  core.xml: created = date only (2020-01-01)' (New-Variant $docx 'w9.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<dcterms:created[^>]*>)[^<]*', '${1}2020-01-01' } })
  Test-WordOpen 'W10 core.xml: created with a +02:00 offset' (New-Variant $docx 'w10.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<dcterms:created[^>]*>)[^<]*', '${1}2020-01-01T10:00:00+02:00' } })
  Test-WordOpen 'W11 core.xml: created with 7 fractional digits' (New-Variant $docx 'w11.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<dcterms:created[^>]*>)[^<]*', '${1}2020-01-01T10:00:00.1234567Z' } })
  Test-WordOpen 'W12 core.xml: created = not-a-date' (New-Variant $docx 'w12.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<dcterms:created[^>]*>)[^<]*', '${1}not-a-date' } })
  Test-WordOpen 'W13 core.xml: duplicate dc:title element' (New-Variant $docx 'w13.docx' { param($z) Edit-Core $z { param($c) $c -replace '</cp:coreProperties>', '<dc:title>A</dc:title><dc:title>B</dc:title></cp:coreProperties>' } })
  Test-WordOpen 'W14 core.xml: cp:revision = abc' (New-Variant $docx 'w14.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<cp:revision>)[^<]*', '${1}abc' } })
  Test-WordOpen 'W15 core.xml and app.xml deleted; relationships and overrides left' (New-Variant $docx 'w15.docx' { param($z) $z.GetEntry('docProps/core.xml').Delete(); $z.GetEntry('docProps/app.xml').Delete() })
  Test-WordOpen 'W16 duplicate word/document.xml entry: original first, altered second' (New-Variant $docx 'w16.docx' { param($z) Add-Text $z 'word/document.xml' ((Get-Text $z 'word/document.xml') -replace 'Synthetic test content', 'ALTERED second copy') })
  Test-WordOpen 'W17 duplicate word/document.xml entry: altered first, original second' (New-Variant $docx 'w17.docx' { param($z) $orig = Get-Text $z 'word/document.xml'; $z.GetEntry('word/document.xml').Delete(); Add-Text $z 'word/document.xml' ($orig -replace 'Synthetic test content', 'ALTERED first copy'); Add-Text $z 'word/document.xml' $orig })
  Test-WordOpen 'W18 DOCTYPE declaration added to core.xml' (New-Variant $docx 'w18.docx' { param($z) Edit-Core $z { param($c) $c -replace '(<\?xml[^>]*\?>)', '$1<!DOCTYPE x [<!ENTITY e "v">]>' } })

  $sw = [Diagnostics.Stopwatch]::StartNew()
  1..10 | ForEach-Object { $o = $word.Documents.Open($docx, $false, $true, $false, $m, $m, $m, $m, $m, $m, $m, $false, $false); $o.Close(0) }
  $sw.Stop()
  Say ("timing: 10 read-only opens of word.docx took {0:N1} s" -f $sw.Elapsed.TotalSeconds)

  Say ''
  Say '=== 4. Word: a package partly rewritten by another ZIP library, before and after a normal save in Word ==='
  $rez = New-Variant $docx 'rezipped.docx' { param($z) Set-Text $z 'word/document.xml' (Get-Text $z 'word/document.xml') }
  Show-Zip 'rezipped.docx (word/document.xml rewritten through .NET ZipArchive)' $rez
  $doc = $word.Documents.Open($rez, $false, $false, $false)
  $doc.Content.InsertAfter(' again'); $doc.Save(); $doc.Close(0)
  Layers 'rezipped.docx after an edit + save in Word' $rez

  Say ''
  Say '=== 5. Word: file-system times set to 2001/2002, then an edit + save in Word ==='
  $fsDoc = Join-Path $lab 'fstimes.docx'
  Copy-Item -LiteralPath $docx -Destination $fsDoc
  [IO.File]::SetCreationTimeUtc($fsDoc, [datetime]::new(2001, 1, 1, 0, 0, 0, [DateTimeKind]::Utc))
  [IO.File]::SetLastWriteTimeUtc($fsDoc, [datetime]::new(2002, 2, 2, 0, 0, 0, [DateTimeKind]::Utc))
  $doc = $word.Documents.Open($fsDoc, $false, $false, $false)
  $doc.Content.InsertAfter(' edited'); $doc.Save(); $doc.Close(0)
  Layers 'fstimes.docx after the save' $fsDoc

  Say ''
  Say '=== 6. Word: first save, then an edit + save in a LATER minute ==='
  if ($SkipLaterMinuteSave) {
    Say 'skipped (-SkipLaterMinuteSave)'
  } else {
    Layers 'minute.docx after its first save' $minuteDoc
    $target = $minuteFirstSave.Date.AddHours($minuteFirstSave.Hour).AddMinutes($minuteFirstSave.Minute + 1).AddSeconds(4)
    $remaining = [int][Math]::Ceiling(($target - (Get-Date)).TotalSeconds)
    if ($remaining -gt 0) { Say "waiting $remaining s for the next minute..."; Start-Sleep -Seconds $remaining }
    $doc = $word.Documents.Open($minuteDoc, $false, $false, $false)
    $doc.Content.InsertAfter(' edited'); $doc.Save(); $doc.Close(0)
    Layers 'minute.docx after an edit + save in the next minute' $minuteDoc
  }
  $word.Quit(0); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word); $word = $null

  # =====================================================================================================
  # Excel
  # =====================================================================================================
  $xl = New-Object -ComObject Excel.Application
  $xl.Visible = $false; $xl.DisplayAlerts = $false
  $wb = $xl.Workbooks.Add(); $ws = $wb.Worksheets.Item(1)
  $ws.Cells.Item(1, 1).Value2 = 'Synthetic'; [void]$ws.Range('B2').AddComment('Synthetic note')
  $wb.SaveAs($xlsx, 51); $wb.Close($false)

  Say ''
  Say '=== 7. Excel: layers, container and contents of a fresh workbook with one note ==='
  Layers 'excel.xlsx, first save' $xlsx
  Show-Zip 'excel.xlsx as written by Excel' $xlsx
  $wbx = Read-Entry $xlsx 'xl/workbook.xml'
  Say ('workbook.xml contains x15ac:absPath (absolute save folder): ' + [bool]($wbx -match 'x15ac:absPath'))
  Say ('sheet1.xml has <legacyDrawing>: ' + [bool]((Read-Entry $xlsx 'xl/worksheets/sheet1.xml') -match '<legacyDrawing'))
  $rels = Read-Entry $xlsx 'xl/worksheets/_rels/sheet1.xml.rels'
  Say ('sheet1 relationships behind the note: ' + (([regex]::Matches($rels, 'Type="[^"]*/([A-Za-z]+)"\s+Target="([^"]*)"') | ForEach-Object { $_.Groups[1].Value + ' -> ' + $_.Groups[2].Value }) -join ' ; '))

  Say ''
  Say '=== 8. Excel: which inconsistent packages open (Workbooks.Open read-only, default load mode, alerts off) ==='
  Say '    (with alerts off Excel may repair silently, so OPENED is weaker evidence than for Word)'
  function Test-ExcelOpen($label, $path) {
    try {
      $w = $xl.Workbooks.Open($path, 0, $true)
      $n = $w.Worksheets.Item(1).Comments.Count
      $v = $w.Worksheets.Item(1).Cells.Item(1, 1).Value2
      $w.Close($false)
      Say ("{0,-74} OPENED  notes={1}  A1='{2}'" -f $label, $n, $v)
    } catch { Say ("{0,-74} FAILED  {1}" -f $label, (($_.Exception.Message -replace '\s+', ' ').Trim())) }
  }
  $ovrC = '<Override\b[^>]*PartName="/xl/comments1\.xml"[^>]*/>'
  $relC = '<Relationship\b[^>]*Target="\.\./comments1\.xml"[^>]*/>'
  $relV = '<Relationship\b[^>]*Target="\.\./drawings/vmlDrawing1\.vml"[^>]*/>'
  $sheetRels = 'xl/worksheets/_rels/sheet1.xml.rels'
  Test-ExcelOpen 'X0 untouched Excel-written file' $xlsx
  Test-ExcelOpen 'X1 comments part deleted; relationship, override, VML, legacyDrawing left' (New-Variant $xlsx 'x1.xlsx' { param($z) $z.GetEntry('xl/comments1.xml').Delete() })
  Test-ExcelOpen 'X2 comments part + its relationship + override removed; VML + legacyDrawing left' (New-Variant $xlsx 'x2.xlsx' { param($z) $z.GetEntry('xl/comments1.xml').Delete(); Set-Text $z '[Content_Types].xml' ((Get-Text $z '[Content_Types].xml') -replace $ovrC, ''); Set-Text $z $sheetRels ((Get-Text $z $sheetRels) -replace $relC, '') })
  Test-ExcelOpen 'X3 VML part + relationships removed too; <legacyDrawing r:id> left in the sheet' (New-Variant $xlsx 'x3.xlsx' { param($z) $z.GetEntry('xl/comments1.xml').Delete(); $z.GetEntry('xl/drawings/vmlDrawing1.vml').Delete(); Set-Text $z '[Content_Types].xml' ((Get-Text $z '[Content_Types].xml') -replace $ovrC, ''); Set-Text $z $sheetRels (((Get-Text $z $sheetRels) -replace $relC, '') -replace $relV, '') })
  Test-ExcelOpen 'X4 full cleanup (comments, VML, both relationships, override, legacyDrawing)' (New-Variant $xlsx 'x4.xlsx' { param($z) $z.GetEntry('xl/comments1.xml').Delete(); $z.GetEntry('xl/drawings/vmlDrawing1.vml').Delete(); Set-Text $z '[Content_Types].xml' ((Get-Text $z '[Content_Types].xml') -replace $ovrC, ''); Set-Text $z $sheetRels (((Get-Text $z $sheetRels) -replace $relC, '') -replace $relV, ''); Set-Text $z 'xl/worksheets/sheet1.xml' ((Get-Text $z 'xl/worksheets/sheet1.xml') -replace '<legacyDrawing\b[^>]*/>', '') })
  Test-ExcelOpen 'X5 duplicate xl/workbook.xml entry appended' (New-Variant $xlsx 'x5.xlsx' { param($z) Add-Text $z 'xl/workbook.xml' (Get-Text $z 'xl/workbook.xml') })
  Test-ExcelOpen 'X6 core.xml: xsi:type removed from dcterms:created' (New-Variant $xlsx 'x6.xlsx' { param($z) Set-Text $z 'docProps/core.xml' ((Get-Text $z 'docProps/core.xml') -replace '(<dcterms:created) xsi:type="dcterms:W3CDTF"', '$1') })
  $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl); $xl = $null

  # =====================================================================================================
  # PowerPoint
  # =====================================================================================================
  $pp = New-Object -ComObject PowerPoint.Application
  $pres = $pp.Presentations.Add(0)
  $slide = $pres.Slides.Add(1, 2)
  $slide.NotesPage.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text = 'Synthetic speaker note'
  [void]$slide.Comments.Add(10, 10, 'Test User', 'TU', 'Synthetic comment')
  $pres.SaveAs($pptx, 24); $pres.Close()

  Say ''
  Say '=== 9. PowerPoint: layers, container and contents of a fresh deck with one comment and speaker notes ==='
  Layers 'ppt.pptx, first save' $pptx
  Show-Zip 'ppt.pptx as written by PowerPoint' $pptx
  $names = @(Get-ZipCd $pptx | ForEach-Object Name)
  Say ('comment, author and notes entries: ' + (($names | Where-Object { $_ -match 'comment|author|notes' }) -join ', '))
  Say ('thumbnail entry present: ' + [bool]($names -match '^docProps/thumbnail'))

  Say ''
  Say '=== 10. PowerPoint: which inconsistent packages open (Presentations.Open read-only, no window) ==='
  function Test-PptOpen($label, $path) {
    try { $q = $pp.Presentations.Open($path, -1, 0, 0); $n = $q.Slides.Item(1).Comments.Count; $q.Close(); Say ("{0,-74} OPENED  comments={1}" -f $label, $n) }
    catch { Say ("{0,-74} FAILED  {1}" -f $label, (($_.Exception.Message -replace '\s+', ' ').Trim())) }
  }
  $pRx = '^ppt/(comments/.*|commentAuthors\.xml|authors\.xml)$'
  $pOvr = '<Override\b[^>]*PartName="/ppt/(comments/[^"]*|commentAuthors\.xml|authors\.xml)"[^>]*/>'
  $pRel = '<Relationship\b[^>]*Target="(\.\./)?(comments/[^"]*|commentAuthors\.xml|authors\.xml)"[^>]*/>'
  function Remove-PptParts($z) { @($z.Entries | Where-Object { $_.FullName -match $pRx }) | ForEach-Object { $_.Delete() } }
  function Remove-PptOverrides($z) { Set-Text $z '[Content_Types].xml' ((Get-Text $z '[Content_Types].xml') -replace $pOvr, '') }
  function Remove-PptRels($z) { foreach ($r in @('ppt/_rels/presentation.xml.rels', 'ppt/slides/_rels/slide1.xml.rels')) { Set-Text $z $r ((Get-Text $z $r) -replace $pRel, '') } }
  Test-PptOpen 'P0  untouched PowerPoint-written file' $pptx
  Test-PptOpen 'P1  comment + author parts deleted; relationships and overrides left' (New-Variant $pptx 'p1.pptx' { param($z) Remove-PptParts $z })
  Test-PptOpen 'P1a parts + overrides removed; relationships left (dangling relationship)' (New-Variant $pptx 'p1a.pptx' { param($z) Remove-PptParts $z; Remove-PptOverrides $z })
  Test-PptOpen 'P1b parts + relationships removed; overrides left (stale override)' (New-Variant $pptx 'p1b.pptx' { param($z) Remove-PptParts $z; Remove-PptRels $z })
  Test-PptOpen 'P2  parts, relationships and overrides all removed' (New-Variant $pptx 'p2.pptx' { param($z) Remove-PptParts $z; Remove-PptRels $z; Remove-PptOverrides $z })
  $pp.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($pp); $pp = $null
} finally {
  if ($word) { try { $word.Quit(0) } catch {} }
  if ($xl) { try { $xl.Quit() } catch {} }
  if ($pp) { try { $pp.Quit() } catch {} }
  [GC]::Collect(); [GC]::WaitForPendingFinalizers()
  Start-Sleep -Milliseconds 800
  Remove-Item -LiteralPath $lab -Recurse -Force -ErrorAction SilentlyContinue
  Say ''
  Say 'lab folder removed'
}
