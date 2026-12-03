<#
.SYNOPSIS
  Runs the Milestone M3 real desktop Microsoft 365 open-check gate on MetaForge-cleaned and edited OOXML outputs.

.DESCRIPTION
  Builds and runs `src-tauri/examples/ooxml_office_gate.rs` to write verified MetaForge outputs into a fresh
  temp directory, then opens every `.docx`, `.xlsx`, and `.pptx` file in desktop Word (`OpenAndRepair := False`),
  Excel, and PowerPoint via COM automation. Fails if any file fails to open, triggers an error, loses content,
  or retains removed comments.
#>
$ErrorActionPreference = 'Stop'

if (Get-Process WINWORD, EXCEL, POWERPNT -ErrorAction SilentlyContinue) {
  Write-Error 'ABORT: an Office application is running. Close Word, Excel and PowerPoint and run again.'
  exit 2
}

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$outDir = Join-Path ([IO.Path]::GetTempPath()) ('mf-office-gate-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$word = $null; $xl = $null; $pp = $null
$m = [Type]::Missing
$failures = 0

function Check-Assert([bool]$cond, [string]$msg) {
  if (-not $cond) {
    Write-Output "FAIL: $msg"
    $script:failures++
  }
}

try {
  if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
  }
  Push-Location (Join-Path $repoRoot 'src-tauri')
  try {
    & cargo run --locked --example ooxml_office_gate -- $outDir
    if ($LASTEXITCODE -ne 0) { throw "ooxml_office_gate exited with $LASTEXITCODE" }
  } finally {
    Pop-Location
  }

  # ---------- 1. Desktop Word (OpenAndRepair := False) ----------
  $word = New-Object -ComObject Word.Application
  $word.Visible = $false; $word.DisplayAlerts = 0
  $officeBuild = $word.Build
  Write-Output ("Office Build: {0}" -f $officeBuild)

  function Test-WordFile([string]$fileName, [int]$expectedComments, [string]$mustContain, [bool]$expectTrackedAuthor) {
    $path = Join-Path $outDir $fileName
    try {
      $doc = $word.Documents.Open($path, $false, $true, $false, $m, $m, $m, $m, $m, $m, $m, $false, $false)
      $text = ($doc.Content.Text -replace '\s+', ' ').Trim()
      $comments = $doc.Comments.Count
      $revs = $doc.Revisions.Count
      $revAuthors = @()
      if ($expectTrackedAuthor) {
        for ($i = 1; $i -le $revs; $i++) { $revAuthors += $doc.Revisions.Item($i).Author }
      }
      $doc.Close(0)
      Write-Output ("WORD  {0,-30} OPENED comments={1} revisions={2} text='{3}'" -f $fileName, $comments, $revs, $text.Substring(0, [Math]::Min(42, $text.Length)))
      Check-Assert ($comments -eq $expectedComments) "$fileName comments expected $expectedComments got $comments"
      Check-Assert ($text.Contains($mustContain)) "$fileName missing expected body text '$mustContain'"
      if ($expectTrackedAuthor) {
        Check-Assert ($revs -ge 2) "$fileName expected >=2 tracked revisions, got $revs"
        foreach ($a in $revAuthors) {
          Check-Assert ($a -eq 'Author') "$fileName expected anonymised revision author 'Author', got '$a'"
        }
      }
    } catch {
      Write-Output ("WORD  {0,-30} FAILED {1}" -f $fileName, (($_.Exception.Message -replace '\s+', ' ').Trim()))
      $script:failures++
    }
  }

  Test-WordFile 'word_noop.docx' 1 'Northwind Research Lab' $false
  Test-WordFile 'word_corporate_clean.docx' 0 'Northwind Research Lab' $false
  Test-WordFile 'word_fresh_doc.docx' 1 'Northwind Research Lab' $false
  Test-WordFile 'word_date_only.docx' 1 'Northwind Research Lab' $false
  Test-WordFile 'word_tracked_anonymised.docx' 0 'Original clause' $true

  $word.Quit(0); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word); $word = $null

  # ---------- 2. Desktop Excel ----------
  $xl = New-Object -ComObject Excel.Application
  $xl.Visible = $false; $xl.DisplayAlerts = $false

  function Test-ExcelFile([string]$fileName, [int]$expectedNotes) {
    $path = Join-Path $outDir $fileName
    try {
      $wb = $xl.Workbooks.Open($path, 0, $true)
      $sheetCount = $wb.Worksheets.Count
      $ws = $wb.Worksheets.Item(1)
      $a1 = [string]$ws.Cells.Item(1, 1).Value2
      $b2 = [string]$ws.Cells.Item(2, 2).Value2
      $notes = $ws.Comments.Count
      $wb.Close($false)
      Write-Output ("EXCEL {0,-30} OPENED sheets={1} notes={2} A1='{3}' B2='{4}'" -f $fileName, $sheetCount, $notes, $a1, $b2)
      Check-Assert ($sheetCount -eq 2) "$fileName expected 2 sheets, got $sheetCount"
      Check-Assert ($notes -eq $expectedNotes) "$fileName expected $expectedNotes notes, got $notes"
      Check-Assert ($a1 -eq 'Metric' -and $b2 -eq '42') "$fileName unexpected cell values A1=$a1 B2=$b2"
    } catch {
      Write-Output ("EXCEL {0,-30} FAILED {1}" -f $fileName, (($_.Exception.Message -replace '\s+', ' ').Trim()))
      $script:failures++
    }
  }

  Test-ExcelFile 'excel_corporate_clean.xlsx' 0
  Test-ExcelFile 'excel_fresh_doc.xlsx' 1

  $xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl); $xl = $null

  # ---------- 3. Desktop PowerPoint ----------
  $pp = New-Object -ComObject PowerPoint.Application

  function Test-PptFile([string]$fileName, [int]$expectedComments) {
    $path = Join-Path $outDir $fileName
    try {
      $pres = $pp.Presentations.Open($path, -1, 0, 0)
      $slides = $pres.Slides.Count
      $s1 = $pres.Slides.Item(1)
      $title = $s1.Shapes.Title.TextFrame.TextRange.Text
      $comments = $s1.Comments.Count
      $noteText = $s1.NotesPage.Shapes.Placeholders.Item(2).TextFrame.TextRange.Text
      $pres.Close()
      Write-Output ("PPT   {0,-30} OPENED slides={1} comments={2} title='{3}'" -f $fileName, $slides, $comments, $title)
      Check-Assert ($slides -eq 1) "$fileName expected 1 slide, got $slides"
      Check-Assert ($comments -eq $expectedComments) "$fileName expected $expectedComments comments, got $comments"
      Check-Assert ($title -eq 'Northwind Quarterly Overview') "$fileName unexpected slide title '$title'"
      Check-Assert ($noteText.Contains('Synthetic speaker note')) "$fileName speaker note lost"
    } catch {
      Write-Output ("PPT   {0,-30} FAILED {1}" -f $fileName, (($_.Exception.Message -replace '\s+', ' ').Trim()))
      $script:failures++
    }
  }

  Test-PptFile 'ppt_corporate_clean.pptx' 0
  Test-PptFile 'ppt_fresh_doc.pptx' 1

  $pp.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($pp); $pp = $null

  if ($failures -gt 0) {
    Write-Error "Real Office open-check gate FAILED with $failures failure(s)."
    exit 1
  }
  Write-Output ("REAL_OFFICE_GATE_PASSED=9/9 OFFICE_BUILD={0}" -f $officeBuild)
} finally {
  if ($word) { try { $word.Quit(0) } catch {} }
  if ($xl) { try { $xl.Quit() } catch {} }
  if ($pp) { try { $pp.Quit() } catch {} }
  [GC]::Collect(); [GC]::WaitForPendingFinalizers()
  Start-Sleep -Milliseconds 500
  Remove-Item -LiteralPath $outDir -Recurse -Force -ErrorAction SilentlyContinue
}
