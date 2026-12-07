<#
.SYNOPSIS
  Builds MetaForge's Windows installers for release: the NSIS setup and the MSI, built so that the
  program holds no local folder names, then checked for them, with SHA256SUMS.txt beside them.

.DESCRIPTION
  A release build of a Rust program keeps the source paths of its dependencies in its panic messages, and
  those paths start with the builder's Cargo folder (C:\Users\<name>\.cargo\registry\...), which names
  the person or machine that built it. This script maps the Cargo folder and the repository folder to
  neutral names (rustc's --remap-path-prefix, through CARGO_ENCODED_RUSTFLAGS so folder names with
  spaces work), builds with `npm run tauri build`, then fails if the program still holds a path under a
  user profile, the builder's user name, or the repository's or Cargo folder's location. Tauri embeds the
  interface (dist/) in the program compressed, where a scan of the program cannot see it, so the files of
  dist/ are checked the same way. Cargo's own trim-paths option would do the mapping, but it is not stable
  in the pinned toolchain.

  It then writes SHA256SUMS.txt beside the installers (sha256sum's format: the hash, two spaces, the
  file name), which the README's verification steps and the release workflow use.

  Needs what `npm run tauri build` needs: npm ci, scripts/fetch-exiftool.ps1 and scripts/fetch-qpdf.ps1.
  The mapped flags differ from a normal build's, so Cargo rebuilds every crate once.

.EXAMPLE
  pwsh -File scripts/build-release.ps1
#>
[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Split-Path -Parent $PSScriptRoot)).Path
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
$cargoHome = (Resolve-Path $cargoHome).Path
$separator = [char]0x1f
$previousFlags = $env:CARGO_ENCODED_RUSTFLAGS
if ($env:RUSTFLAGS) { throw 'RUSTFLAGS is set; it would override the mapped paths. Unset it first.' }
$env:CARGO_ENCODED_RUSTFLAGS = (@("--remap-path-prefix=$cargoHome=cargo", "--remap-path-prefix=$repo=metaforge") -join $separator)
try {
  npm --prefix $repo run tauri build
  if ($LASTEXITCODE -ne 0) { throw "npm run tauri build failed ($LASTEXITCODE)." }
} finally {
  $env:CARGO_ENCODED_RUSTFLAGS = $previousFlags
}

$release = Join-Path $repo 'src-tauri\target\release'
$program = Join-Path $release 'metaforge.exe'
$installers = @(
  Get-ChildItem -LiteralPath (Join-Path $release 'bundle\nsis') -Filter '*-setup.exe'
  Get-ChildItem -LiteralPath (Join-Path $release 'bundle\msi') -Filter '*.msi'
)
if ($installers.Count -ne 2) { throw "Expected one NSIS setup and one MSI, found $($installers.Count) installer(s)." }

# What a file of the release holds of the local folder names, read as Latin-1, UTF-8 and UTF-16 (at both
# byte alignments).
$profilePath = '(?i)[a-z]:[\\/]+users[\\/]+[^\\/\x00]+'
$needles = @($env:USERNAME, $repo, $cargoHome) | Where-Object { $_ }
function Find-LocalName([byte[]] $bytes) {
  $texts = @(
    [Text.Encoding]::Latin1.GetString($bytes)
    [Text.Encoding]::UTF8.GetString($bytes)
    [Text.Encoding]::Unicode.GetString($bytes)
    if ($bytes.Length -gt 1) { [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1) }
  )
  $profilePaths = ($texts | ForEach-Object { [regex]::Matches($_, $profilePath).Count } | Measure-Object -Maximum).Maximum
  if ($profilePaths) { "$profilePaths path(s) under a user profile" }
  foreach ($needle in $needles) {
    if ($texts | Where-Object { $_.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0 }) {
      'the builder''s user name or folders'
      break
    }
  }
}

# The installers compress the program, so it is checked on its own. Tauri embeds the interface in the
# program compressed too, so the files it was made from (dist/) are checked one by one.
$checked = @(Get-Item -LiteralPath $program) + @(Get-ChildItem -LiteralPath (Join-Path $repo 'dist') -Recurse -File)
$problems = foreach ($file in $checked) {
  $found = @(Find-LocalName ([IO.File]::ReadAllBytes($file.FullName)))
  if ($found.Count) { "$($file.Name): $($found -join '; ')" }
}
if ($problems) { throw "The release still holds local folder names ($($problems -join ' / ')). Not a release build." }
"metaforge.exe and the $($checked.Count - 1) files of its interface hold no local folder names."

$sums = foreach ($installer in $installers | Sort-Object Name) {
  '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $installer.FullName).Hash.ToLowerInvariant(), $installer.Name
}
$sumsFile = Join-Path $release 'bundle\SHA256SUMS.txt'
[IO.File]::WriteAllText($sumsFile, (($sums -join "`n") + "`n"))
''
"Installers and checksums (bundle\SHA256SUMS.txt):"
$sums
