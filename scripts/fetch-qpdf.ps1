<#
.SYNOPSIS
  Downloads the pinned qpdf Windows 64-bit (MSVC) build and the licence texts that go with it, verifies their
  SHA-256 and installs them into src-tauri/resources/qpdf/ (gitignored).

.DESCRIPTION
  qpdf is the PDF writer chosen after the M4 corpus spike (ADR-008, docs/M4_PDF_SPIKE.md). The PDF engine runs
  it, and the installers ship five files of its bin/ folder (qpdf.exe, qpdf30.dll and the three Microsoft
  runtime DLLs they need; see bundle.resources in src-tauri/tauri.conf.json) and the licences/ folder this
  script adds.

  The pinned SHA-256 below is the integrity control: the install fails unless the zip's bytes match it
  exactly. The script also downloads qpdf's own checksum file from the same release and fails unless it lists
  the same hash for the zip. The pin was copied from the GitHub release's asset digest on 2026-12-04.

  The official zip holds no licence texts. qpdf's build links OpenSSL, zlib and libjpeg-turbo into
  qpdf30.dll, and their licences (Apache 2.0, and the IJG and BSD licences of libjpeg-turbo) ask for their
  texts to go with the binaries, so the script also downloads, from each project's repository at the tag of
  the version in qpdf30.dll, qpdf's LICENSE.txt and NOTICE.md and the three libraries' licence files, each
  pinned by SHA-256 (pins taken from those files on 2026-12-06), into licences/. They stay out of the
  repository: some of them hold contributors' email addresses.

  Bumping qpdf (do all of these in one commit):
    1. Read the release notes at https://qpdf.readthedocs.io/en/stable/release-notes.html.
    2. Copy the sha256 digest of qpdf-<version>-msvc64.zip from the GitHub release
       (gh api repos/qpdf/qpdf/releases/tags/v<version>) into $Sha256, and check it against the release's
       qpdf-<version>.sha256 file.
    3. Update $Version. Read the versions of the libraries in the new qpdf30.dll from its strings (OpenSSL's
       is a bare "3.x.y" among its provider strings, near "OSSL_provider_init"; "inflate 1.x.y" gives zlib's;
       "libjpeg-turbo version" libjpeg-turbo's), point $Licences at those tags and update their pins, and
       update the versions in THIRD-PARTY-NOTICES and, if the imports of qpdf.exe or qpdf30.dll changed
       (objdump -p or dumpbin /dependents), the DLLs listed in tauri.conf.json.
    4. Run this script with -Force and re-run the PDF checks.

  Re-running is cheap: if the installed copy already matches every pin, nothing is downloaded.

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

# Licence texts for licences/: qpdf's own, and those of the libraries qpdf30.dll links in (OpenSSL 3.6.4,
# zlib 1.3.2, libjpeg-turbo 3.2.0).
$Raw = 'https://raw.githubusercontent.com'
$Licences = @(
  @{ Name = 'qpdf-LICENSE.txt'; Url = "$Raw/qpdf/qpdf/v$Version/LICENSE.txt"; Sha256 = 'cfc7749b96f63bd31c3c42b5c471bf756814053e847c10f3eb003417bc523d30' }
  @{ Name = 'qpdf-NOTICE.md'; Url = "$Raw/qpdf/qpdf/v$Version/NOTICE.md"; Sha256 = 'b207f65a9e5491195ded63b2941199b19a4d30148871f2742c88eae7bfc513a6' }
  @{ Name = 'openssl-LICENSE.txt'; Url = "$Raw/openssl/openssl/openssl-3.6.4/LICENSE.txt"; Sha256 = '7d5450cb2d142651b8afa315b5f238efc805dad827d91ba367d8516bc9d49e7a' }
  @{ Name = 'zlib-LICENSE'; Url = "$Raw/madler/zlib/v1.3.2/LICENSE"; Sha256 = 'e32ff4e00d9d94930537635291da39e7e612703334bf6fde8c7f1686fe8a45a2' }
  @{ Name = 'libjpeg-turbo-LICENSE.md'; Url = "$Raw/libjpeg-turbo/libjpeg-turbo/3.2.0/LICENSE.md"; Sha256 = 'ba6bceebcba0fdd35488477c2cca8c4632ce82c74dbfbc87d886ce6fc4433579' }
  @{ Name = 'libjpeg-turbo-README.ijg'; Url = "$Raw/libjpeg-turbo/libjpeg-turbo/3.2.0/README.ijg"; Sha256 = '75815e3bf6484201a3c3d17a1bbf10f2e8e3237f84df10a2357ea896db2a81d6' }
)

$repoRoot = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $repoRoot 'src-tauri/resources/qpdf'
$marker = Join-Path $dest 'METAFORGE-PINNED-VERSION.txt'
# One line per pin, so that changing any of them reinstalls everything.
$pinLine = (@("$Version $Sha256") + @($Licences | ForEach-Object { "$($_.Name) $($_.Sha256)" })) -join "`n"

$installed = (Test-Path -LiteralPath $marker) -and ("$(Get-Content -LiteralPath $marker -Raw)".Trim() -eq $pinLine) -and
  (Test-Path -LiteralPath (Join-Path $dest 'bin/qpdf.exe')) -and
  -not @($Licences | Where-Object { -not (Test-Path -LiteralPath (Join-Path $dest "licences/$($_.Name)")) })
if (-not $Force -and $installed) {
  "qpdf $Version and its licence texts are already installed in src-tauri/resources/qpdf (SHA-256 pins match)."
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

  $licenceDir = Join-Path $work 'licences'
  New-Item -ItemType Directory -Path $licenceDir | Out-Null
  foreach ($licence in $Licences) {
    $file = Join-Path $licenceDir $licence.Name
    Invoke-WebRequest -Uri $licence.Url -OutFile $file -UserAgent 'metaforge-fetch-qpdf' -MaximumRedirection 10 -TimeoutSec 60 -UseBasicParsing
    $actual = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actual -ne $licence.Sha256) {
      throw "SHA-256 mismatch for $($licence.Name) ($($licence.Url)): expected $($licence.Sha256), got $actual. Nothing was installed."
    }
  }
  "Verified SHA-256 of the $($Licences.Count) licence texts against their pins."

  $extracted = Join-Path $work 'x'
  Expand-Archive -LiteralPath $zip -DestinationPath $extracted
  $roots = @(Get-ChildItem -LiteralPath $extracted)
  if ($roots.Count -ne 1 -or -not $roots[0].PSIsContainer -or -not (Test-Path -LiteralPath (Join-Path $roots[0].FullName 'bin/qpdf.exe'))) {
    throw "Unexpected package layout: expected a single folder with bin/qpdf.exe inside $ZipName."
  }
  if (Test-Path -LiteralPath (Join-Path $roots[0].FullName 'licences')) {
    throw "Unexpected package layout: $ZipName already has a licences folder. Nothing was installed."
  }

  # Remove the marker first and write it last, so an install that stops partway is never taken for a
  # complete one on the next run.
  if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker -Force }
  if (Test-Path -LiteralPath $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
  Copy-Item -LiteralPath $roots[0].FullName -Destination $dest -Recurse
  Copy-Item -LiteralPath $licenceDir -Destination (Join-Path $dest 'licences') -Recurse
  Set-Content -LiteralPath $marker -Value $pinLine -NoNewline -Encoding utf8NoBOM

  $files = @(Get-ChildItem -LiteralPath $dest -Recurse -File)
  "Installed qpdf $Version and its licence texts into src-tauri/resources/qpdf ($($files.Count) files, {0:N1} MB)." -f (($files | Measure-Object Length -Sum).Sum / 1MB)
} finally {
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
