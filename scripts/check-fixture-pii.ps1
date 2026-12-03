<#
.SYNOPSIS
  Verifies that binary and archive test fixtures under src-tauri/tests/fixtures/ contain no personal data (O13).
#>
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

$repoRoot = Split-Path -Parent $PSScriptRoot
$fixturesRoot = Join-Path $repoRoot 'src-tauri\tests\fixtures'

if (-not (Test-Path -LiteralPath $fixturesRoot)) {
  Write-Output 'No fixtures directory found; skipping.'
  exit 0
}

$violations = New-Object System.Collections.Generic.List[string]

function Scan-Text([string]$location, [string]$text) {
  if ($text -match '(?i)(?:[A-Z]:\\Users\\|[A-Z]:/Users/|/Users/[A-Za-z0-9._-]+/|/home/[A-Za-z0-9._-]+/)') {
    $violations.Add("${location}: local user-profile path pattern")
  }
  if ($text -match '\\\\[A-Za-z0-9._-]+\\[A-Za-z0-9._$-]+') {
    $violations.Add("${location}: UNC share path pattern")
  }
  if ($text -match '(?i)(?:w15:)?providerId="(?:AD|LiveId|OrgId|MSA|AAD)"') {
    $violations.Add("${location}: real Microsoft account providerId")
  }
  if ($text -match 'S-1-5-21-(?!0+-0+-0+)[0-9-]+') {
    $violations.Add("${location}: Windows SID pattern")
  }
  foreach ($m in [regex]::Matches($text, '(?i)\b[A-Z0-9._%+-]+@([A-Z0-9.-]+\.[A-Z]{2,})\b')) {
    $domain = $m.Groups[1].Value.ToLowerInvariant()
    if ($domain -notin @('example.invalid', 'example.com', 'example.org', 'example.net')) {
      $violations.Add("${location}: non-synthetic email domain (${domain})")
    }
  }
  $genericUsers = @('runneradmin', 'runner', 'administrator', 'admin', 'user', 'containeradministrator')
  if ($env:USERNAME -and $env:USERNAME.Length -ge 4 -and ($env:USERNAME.ToLowerInvariant() -notin $genericUsers)) {
    if ($text -match [regex]::Escape($env:USERNAME)) {
      $violations.Add("${location}: current OS username detected")
    }
  }
}

$archiveExts = @('.docx', '.xlsx', '.pptx', '.docm', '.xlsm', '.pptm', '.dotx', '.xltx', '.potx', '.zip')
$checkedArchives = 0
$checkedEntries = 0

Get-ChildItem -LiteralPath $fixturesRoot -Recurse -File | ForEach-Object {
  $file = $_
  $rel = $file.FullName.Substring($repoRoot.Length + 1).Replace('\', '/')
  $ext = $file.Extension.ToLowerInvariant()
  if ($ext -in $archiveExts) {
    $checkedArchives++
    $zip = [IO.Compression.ZipFile]::OpenRead($file.FullName)
    try {
      foreach ($entry in $zip.Entries) {
        if ($entry.FullName -match '(?i)printerSettings[^/]*\.bin$') {
          $violations.Add("${rel}::$($entry.FullName): embedded printerSettings binary")
        }
        if ($entry.FullName -match '(?i)\.(xml|rels|vml|txt)$') {
          $checkedEntries++
          $reader = [IO.StreamReader]::new($entry.Open(), [Text.Encoding]::UTF8)
          try {
            $content = $reader.ReadToEnd()
          } finally {
            $reader.Dispose()
          }
          Scan-Text "${rel}::$($entry.FullName)" $content
        }
      }
    } finally {
      $zip.Dispose()
    }
  } elseif ($ext -in @('.xml', '.rels', '.vml', '.txt', '.json')) {
    $checkedEntries++
    $content = [IO.File]::ReadAllText($file.FullName, [Text.Encoding]::UTF8)
    Scan-Text $rel $content
  }
}

if ($violations.Count -gt 0) {
  Write-Error ("Fixture PII check failed with $($violations.Count) violation(s):`n - " + ($violations -join "`n - "))
  exit 1
}

Write-Output "Fixture PII check passed ($checkedArchives archive(s), $checkedEntries text/XML entries scanned, 0 violations)."
