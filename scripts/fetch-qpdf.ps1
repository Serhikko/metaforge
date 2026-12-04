<#
.SYNOPSIS
  Downloads the pinned qpdf Windows 64-bit (MSVC) build, verifies its SHA-256 and installs it into
  src-tauri/resources/qpdf/ (gitignored).

.DESCRIPTION
  qpdf is the PDF writer chosen after the M4 corpus spike (ADR-008, docs/M4_PDF_SPIKE.md). It is used by the
  spike harness now and is meant to be bundled with the app once the PDF engine exists.

  The pinned SHA-256 below is the integrity control: the install fails unless the zip's bytes match it
  exactly. The script also downloads qpdf's own checksum file from the same release and fails unless it lists
  the same hash for the zip. The pin was copied from the GitHub release's asset digest on 2026-12-04.

  Bumping qpdf (do all of these in one commit):
    1. Read the release notes at https://qpdf.readthedocs.io/en/stable/release-notes.html.
    2. Copy the sha256 digest of qpdf-<version>-msvc64.zip from the GitHub release
       (gh api repos/qpdf/qpdf/releases/tags/v<version>) into $Sha256, and check it against the release's
       qpdf-<version>.sha256 file.
    3. Update $Version, run this script with -Force, re-run the PDF checks, and update THIRD-PARTY-NOTICES if
       the bundled libraries changed.

  Re-running is cheap: if the installed copy already matches the pin, nothing is downloaded.

.PARAMETER Force
  Download and reinstall even if the pinned version is already installed.

.EXAMPLE
  pwsh -File scripts/fetch-qpdf.ps1
#>
[CmdletBinding()]
param([switch]$Force)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ProgressPreference = 'SilentlyContinue'

$Version = '12.4.2'
$Sha256 = 'db87077e683630c1217e0e8f9a20a9749d952ab676e881c3689187763a5de25d'
$ZipName = "qpdf-$Version-msvc64.zip"
$Base = "https://github.com/qpdf/qpdf/releases/download/v$Version"

$repoRoot = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $repoRoot 'src-tauri/resources/qpdf'
$marker = Join-Path $dest 'METAFORGE-PINNED-VERSION.txt'
$pinLine = "$Version $Sha256"

if (-not $Force -and (Test-Path -LiteralPath $marker) -and ("$(Get-Content -LiteralPath $marker -Raw)".Trim() -eq $pinLine) -and (Test-Path -LiteralPath (Join-Path $dest 'bin/qpdf.exe'))) {
  "qpdf $Version is already installed in src-tauri/resources/qpdf (SHA-256 pin matches)."
  exit 0
}

$work = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-qpdf-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
  $zip = Join-Path $work $ZipName
  $sums = Join-Path $work "qpdf-$Version.sha256"
  Invoke-WebRequest -Uri "$Base/$ZipName" -OutFile $zip -UserAgent 'metaforge-fetch-qpdf' -MaximumRedirection 10 -TimeoutSec 300 -UseBasicParsing
  Invoke-WebRequest -Uri "$Base/qpdf-$Version.sha256" -OutFile $sums -UserAgent 'metaforge-fetch-qpdf' -MaximumRedirection 10 -TimeoutSec 60 -UseBasicParsing

  $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $Sha256) {
    throw "SHA-256 mismatch for ${ZipName}: expected $Sha256, got $actual. Nothing was installed."
  }
  $listed = @(Get-Content -LiteralPath $sums | Where-Object { $_ -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($ZipName))\s*$" } | ForEach-Object { $Matches[1].ToLowerInvariant() })
  if ($listed.Count -ne 1 -or $listed[0] -ne $Sha256) {
    throw "qpdf's checksum file does not list $Sha256 for $ZipName. Nothing was installed."
  }
  "Verified SHA-256 of $ZipName ($((Get-Item -LiteralPath $zip).Length) bytes) against the pin and qpdf's checksum file."

  $extracted = Join-Path $work 'x'
  Expand-Archive -LiteralPath $zip -DestinationPath $extracted
  $roots = @(Get-ChildItem -LiteralPath $extracted)
  if ($roots.Count -ne 1 -or -not $roots[0].PSIsContainer -or -not (Test-Path -LiteralPath (Join-Path $roots[0].FullName 'bin/qpdf.exe'))) {
    throw "Unexpected package layout: expected a single folder with bin/qpdf.exe inside $ZipName."
  }

  # Remove the marker first and write it last, so an install that stops partway is never taken for a
  # complete one on the next run.
  if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker -Force }
  if (Test-Path -LiteralPath $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
  Copy-Item -LiteralPath $roots[0].FullName -Destination $dest -Recurse
  Set-Content -LiteralPath $marker -Value $pinLine -NoNewline -Encoding utf8NoBOM

  $files = @(Get-ChildItem -LiteralPath $dest -Recurse -File)
  "Installed qpdf $Version into src-tauri/resources/qpdf ($($files.Count) files, {0:N1} MB)." -f (($files | Measure-Object Length -Sum).Sum / 1MB)
} finally {
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
