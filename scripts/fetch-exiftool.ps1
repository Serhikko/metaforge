<#
.SYNOPSIS
  Downloads the pinned Windows 64-bit ExifTool package, verifies its SHA-256 and installs it into
  src-tauri/resources/exiftool/ (gitignored), where the Tauri build bundles it (ADR-007).

.DESCRIPTION
  The pinned SHA-256 below is the integrity control: the download fails unless the bytes match it exactly,
  whichever server delivered them. exiftool.org links its Windows packages to SourceForge, and SourceForge
  keeps older versions, so a pinned version stays downloadable after newer releases ship.

  Bumping ExifTool (do all of these in one commit):
    1. Read the release notes at https://exiftool.org/history.html. Pin the newest release that contains every
       published security fix (never older than 13.60).
    2. Copy the "SHA2-256(exiftool-<version>_64.zip)" line from https://exiftool.org/checksums.txt into $Sha256.
    3. Update $Version, run this script with -Force, then run the full check suite and the media fixture tests.
    4. Update THIRD-PARTY-NOTICES if the bundled Perl runtime changed.

  Re-running is cheap: if the installed copy already matches the pin, nothing is downloaded.

.PARAMETER Force
  Download and reinstall even if the pinned version is already installed.

.EXAMPLE
  pwsh -File scripts/fetch-exiftool.ps1
#>
[CmdletBinding()]
param([switch]$Force)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$ProgressPreference = 'SilentlyContinue'

$Version = '13.64'
$Sha256 = '72c29c44d1e860eebcaefa71692d979af9858fe9a6d7d791a5e7f1dac77804af'
$ZipName = "exiftool-${Version}_64.zip"
$Urls = @("https://sourceforge.net/projects/exiftool/files/$ZipName/download")

$repoRoot = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $repoRoot 'src-tauri/resources/exiftool'
$marker = Join-Path $dest 'METAFORGE-PINNED-VERSION.txt'
$pinLine = "$Version $Sha256"

if (-not $Force -and (Test-Path -LiteralPath $marker) -and ("$(Get-Content -LiteralPath $marker -Raw)".Trim() -eq $pinLine) -and (Test-Path -LiteralPath (Join-Path $dest 'exiftool.exe'))) {
  "ExifTool $Version is already installed in src-tauri/resources/exiftool (SHA-256 pin matches)."
  exit 0
}

$work = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-exiftool-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work | Out-Null
try {
  $zip = Join-Path $work $ZipName
  $downloaded = $false
  foreach ($url in $Urls) {
    try {
      # A non-browser user agent makes SourceForge redirect straight to a mirror instead of serving an HTML page.
      Invoke-WebRequest -Uri $url -OutFile $zip -UserAgent 'metaforge-fetch-exiftool' -MaximumRedirection 10 -TimeoutSec 300 -UseBasicParsing
      $downloaded = $true
      break
    } catch {
      Write-Warning "Download from $url failed: $($_.Exception.Message)"
    }
  }
  if (-not $downloaded) { throw "Could not download $ZipName from any source." }

  $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($actual -ne $Sha256) {
    throw "SHA-256 mismatch for ${ZipName}: expected $Sha256, got $actual. Nothing was installed."
  }
  "Verified SHA-256 of $ZipName ($((Get-Item -LiteralPath $zip).Length) bytes)."

  $extracted = Join-Path $work 'x'
  Expand-Archive -LiteralPath $zip -DestinationPath $extracted
  $root = Join-Path $extracted "exiftool-${Version}_64"
  $launcher = Join-Path $root 'exiftool(-k).exe'
  $support = Join-Path $root 'exiftool_files'
  if (-not (Test-Path -LiteralPath $launcher) -or -not (Test-Path -LiteralPath $support -PathType Container)) {
    throw "Unexpected package layout: expected 'exiftool(-k).exe' and 'exiftool_files' inside exiftool-${Version}_64."
  }

  # Remove the marker first and write it last, so an install that stops partway is never taken for a
  # complete one on the next run.
  if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker -Force }
  if (Test-Path -LiteralPath $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
  New-Item -ItemType Directory -Path $dest | Out-Null
  # The "(-k)" suffix makes the launcher wait for a key press; the documented install step renames it.
  Copy-Item -LiteralPath $launcher -Destination (Join-Path $dest 'exiftool.exe')
  Copy-Item -LiteralPath $support -Destination (Join-Path $dest 'exiftool_files') -Recurse
  Set-Content -LiteralPath $marker -Value $pinLine -NoNewline -Encoding utf8NoBOM

  $files = @(Get-ChildItem -LiteralPath $dest -Recurse -File)
  "Installed ExifTool $Version into src-tauri/resources/exiftool ($($files.Count) files, {0:N1} MB)." -f (($files | Measure-Object Length -Sum).Sum / 1MB)
} finally {
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
