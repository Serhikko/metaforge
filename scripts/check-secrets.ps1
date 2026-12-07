<#
.SYNOPSIS
  Scans every tracked text file for secrets and personal data, and checks that commits use the GitHub
  noreply address. Run it before every commit and push; CI runs it on every push.

.DESCRIPTION
  Looks for:
    - credentials: Google API keys and OAuth client secrets, GitHub, AWS, Slack, Supabase and "sk-" API
      tokens, private key blocks, JSON Web Tokens, and URLs that carry a user name and password;
    - personal data: Windows or Unix user-profile paths (other than the synthetic names used in tests)
      and email addresses (other than reserved example domains, localhost and GitHub noreply).
  Matches are printed shortened (first and last 4 characters), never in full.

  Third-party licence texts (THIRD-PARTY-NOTICES, THIRD-PARTY-LICENSES.txt, licenses/) may name their
  authors' email addresses, so the email check skips them; every other check still applies there.

  The identity check reads the author and committer of HEAD, and git's configured user.email when one
  is set: each must be a GitHub noreply address.

.PARAMETER SkipIdentity
  Skip the commit identity check (for example in a fresh clone with no commits of your own yet).

.EXAMPLE
  pwsh -NoProfile -File scripts/check-secrets.ps1
#>
[CmdletBinding()]
param([switch]$SkipIdentity)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent $PSScriptRoot

$secretPatterns = [ordered]@{
  'Google API key'                = 'AIza[0-9A-Za-z_\-]{35}'
  'Google OAuth client secret'    = 'GOCSPX-[0-9A-Za-z_\-]{20,}'
  'GitHub token'                  = '\bgh[pousr]_[0-9A-Za-z]{36,}'
  'GitHub fine-grained token'     = '\bgithub_pat_[0-9A-Za-z_]{40,}'
  'AWS access key id'             = '\b(?:AKIA|ASIA)[0-9A-Z]{16}\b'
  'Slack token'                   = '\bxox[abprs]-[0-9A-Za-z\-]{10,}'
  'Supabase key'                  = '\b(?:sbp_[0-9a-f]{40}|sb_secret_[0-9A-Za-z_\-]{20,})'
  'API secret key (sk-)'          = '\bsk-(?:proj-|ant-)?[0-9A-Za-z_\-]{20,}'
  'private key block'             = '-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----'
  'JSON Web Token'                = '\beyJ[0-9A-Za-z_\-]{10,}\.eyJ[0-9A-Za-z_\-]{10,}\.[0-9A-Za-z_\-]{10,}'
  'URL with user name and password' = '\b[a-z][a-z0-9+.\-]{1,20}://[^\s/:@''"<>]+:[^\s/@''"<>]+@[^\s/''"<>]+'
}
# Synthetic profile names used in tests and placeholders in docs.
$syntheticUsers = '(?:student|someone|public|default|runneradmin|runner|<[^>]+>|\.{3})'
$personalPatterns = [ordered]@{
  'Windows user-profile path' = "(?i)\b[A-Z]:[\\/]+Users[\\/]+(?!$syntheticUsers(?!\w))[^\\/\s'`"<>]+"
  'Unix home path'            = "(?i)(?<![\w.])/(?:Users|home)/(?!$syntheticUsers/)[a-z0-9._\-]+/"
}
$emailPattern = '[A-Za-z0-9._%+\-]+@([A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,})'
$allowedEmailDomains = '(?i)^(?:example\.(?:com|org|net|invalid)|[a-z0-9.\-]*\.?(?:localhost|invalid|test|example)|users\.noreply\.github\.com|noreply\.github\.com|github\.com)$'
$licencePaths = '^(?:THIRD-PARTY-NOTICES|THIRD-PARTY-LICENSES\.txt|licenses/)'
# File names such as 128x128@2x.png look like addresses.
$fileExtensions = '(?i)\.(?:png|jpe?g|gif|svg|ico|icns|webp|bmp|tiff?)$'

function Get-Shortened([string]$value) {
  if ($value.Length -le 10) { return ('*' * $value.Length) }
  return $value.Substring(0, 4) + '...' + $value.Substring($value.Length - 4)
}

$violations = New-Object System.Collections.Generic.List[string]
$files = @(git -C $repoRoot ls-files -z) -join '' -split "`0" | Where-Object { $_ }
if ($LASTEXITCODE -ne 0 -or -not $files) {
  Write-Output 'Secret and personal-data check FAILED: git could not list the tracked files.'
  exit 1
}
$scanned = 0
foreach ($relative in $files) {
  $path = Join-Path $repoRoot $relative
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { continue }
  $bytes = [IO.File]::ReadAllBytes($path)
  # Binary files (images, fixture archives) are left to check-fixture-pii.ps1.
  $probe = [Math]::Min($bytes.Length, 8000)
  if ([Array]::IndexOf($bytes, [byte]0, 0, $probe) -ge 0) { continue }
  $scanned++
  $lines = [Text.Encoding]::UTF8.GetString($bytes) -split "`n"
  for ($i = 0; $i -lt $lines.Count; $i++) {
    $line = $lines[$i]
    foreach ($name in $secretPatterns.Keys) {
      foreach ($m in [regex]::Matches($line, $secretPatterns[$name])) {
        $violations.Add("${relative}:$($i + 1): $name ($(Get-Shortened $m.Value))")
      }
    }
    foreach ($name in $personalPatterns.Keys) {
      foreach ($m in [regex]::Matches($line, $personalPatterns[$name])) {
        $violations.Add("${relative}:$($i + 1): $name ($(Get-Shortened $m.Value))")
      }
    }
    if ($relative -notmatch $licencePaths) {
      foreach ($m in [regex]::Matches($line, $emailPattern)) {
        if ($m.Groups[1].Value -notmatch $allowedEmailDomains -and $m.Groups[1].Value -notmatch $fileExtensions) {
          $violations.Add("${relative}:$($i + 1): email address ($(Get-Shortened $m.Value))")
        }
      }
    }
  }
}

if (-not $SkipIdentity) {
  $noreply = '(?i)^(?:[0-9]+\+)?[A-Za-z0-9\-]+@users\.noreply\.github\.com$|^noreply@github\.com$'
  $identities = @{}
  $head = @(git -C $repoRoot log -1 --format='%ae%n%ce' 2>$null)
  if ($head.Count -ge 2) {
    $identities['HEAD author'] = $head[0]
    $identities['HEAD committer'] = $head[1]
  }
  $configured = git -C $repoRoot config user.email 2>$null
  if ($configured) { $identities['configured user.email'] = $configured }
  foreach ($key in $identities.Keys) {
    if ($identities[$key] -notmatch $noreply) {
      $violations.Add("${key} is not a GitHub noreply address ($(Get-Shortened $identities[$key]))")
    }
  }
}

if ($violations.Count -gt 0) {
  Write-Output "Secret and personal-data check FAILED ($($violations.Count) finding(s) in $scanned text file(s)):"
  $violations | ForEach-Object { Write-Output "  $_" }
  exit 1
}
if ($scanned -eq 0) {
  Write-Output 'Secret and personal-data check FAILED: no tracked text file was scanned.'
  exit 1
}
Write-Output "Secret and personal-data check passed ($scanned tracked text file(s) scanned, 0 findings)."
# Explicitly: `git config user.email` exits 1 when no address is set (as on CI runners), and a CI shell
# that ends with `exit $LASTEXITCODE` would otherwise report that as a failure.
exit 0
