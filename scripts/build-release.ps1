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
  user profile, the builder's user name, or the repository's location. Cargo's own trim-paths option
  would do the mapping, but it is not stable in the pinned toolchain.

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

# The installers compress the program, so it is checked on its own.
$bytes = [IO.File]::ReadAllBytes($program)
$latin1 = [Text.Encoding]::Latin1.GetString($bytes)
$utf16 = [Text.Encoding]::Unicode.GetString($bytes) + [Text.Encoding]::Unicode.GetString($bytes, 1, $bytes.Length - 1)
$found = [System.Collections.Generic.List[string]]::new()
$profilePath = '(?i)[a-z]:[\\/]+users[\\/]+[^\\/\x00]+'
$profilePaths = [regex]::Matches($latin1, $profilePath).Count + [regex]::Matches($utf16, $profilePath).Count
if ($profilePaths) { $found.Add("$profilePaths path(s) under a user profile") }
foreach ($needle in @($env:USERNAME, $repo, $cargoHome) | Where-Object { $_ }) {
  if ($latin1.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or $utf16.IndexOf($needle, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
    $found.Add('the builder''s user name or folders')
    break
  }
}
if ($found.Count) { throw "metaforge.exe still holds local folder names: $($found -join '; '). Not a release build." }
'metaforge.exe holds no local folder names.'

$sums = foreach ($installer in $installers | Sort-Object Name) {
  '{0}  {1}' -f (Get-FileHash -Algorithm SHA256 -LiteralPath $installer.FullName).Hash.ToLowerInvariant(), $installer.Name
}
$sumsFile = Join-Path $release 'bundle\SHA256SUMS.txt'
[IO.File]::WriteAllText($sumsFile, (($sums -join "`n") + "`n"))
''
"Installers and checksums (bundle\SHA256SUMS.txt):"
$sums
