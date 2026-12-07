<#
.SYNOPSIS
  End-to-end check of a built MetaForge: real files through the real interface, each carrying a
  script-injection payload, with every saved file checked by independent readers.

.DESCRIPTION
  Builds the synthetic fixtures (Office, PDF, pictures, video, audio; fictional names and values only) in
  a new folder under the system temp folder, then launches the app twice with WebView2's DevTools port
  enabled on loopback only (through the WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS environment variable, as
  scripts/check-webview.ps1 does) and drives it with scripts/check-e2e.mjs:

    main     adds the fixtures through the Windows Open dialog, reads every tab of every file, and checks
             that the payload is shown as text and never runs; strips, edits and saves through the review
             dialog and the Windows Save As dialog (copy, Save As, cancelled Save As, replace the original);
             sets a file's Modified date; switches the theme.
    restart  checks that the theme was kept, then switches it back.

  scripts/e2e-dialog.ps1 answers the Windows file dialogs. The app is closed after each phase, and the
  temp folder is removed at the end unless -KeepFiles is given (it then also holds the screenshots in
  out\). The shipped app never opens a debugging port; only this test sets the variable.

  Exit code 0 means every check passed.

.PARAMETER Exe
  The MetaForge executable. Default: the release build from `npm run tauri build -- --no-bundle`.

.PARAMETER Port
  The DevTools port of the main phase; the restart phase uses the next one. Both must be free.

.PARAMETER KeepFiles
  Keep the temp folder (fixtures, saved files, screenshots, results.jsonl) and print where it is.

.EXAMPLE
  pwsh -File scripts/check-e2e.ps1

.EXAMPLE
  pwsh -File scripts/check-e2e.ps1 -KeepFiles
#>
[CmdletBinding()]
param(
  [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/target/release/metaforge.exe'),
  [int]$Port = 9341,
  [switch]$KeepFiles
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { throw "Not found: $Exe. Build it first: npm run tauri build -- --no-bundle" }
if (Get-Process -Name metaforge -ErrorAction SilentlyContinue) { throw 'MetaForge is already running. Close it first.' }
if (-not (Get-Command node -ErrorAction SilentlyContinue)) { throw 'Node.js is needed: node was not found on the PATH.' }

function Test-PortInUse([int]$Number) {
  $client = [Net.Sockets.TcpClient]::new()
  try {
    return $client.ConnectAsync('127.0.0.1', $Number).Wait(500)
  } catch {
    return $false
  } finally {
    $client.Dispose()
  }
}
foreach ($number in $Port, ($Port + 1)) {
  if (Test-PortInUse $number) { throw "Port $number is in use. Choose other ports with -Port." }
}

$driver = Join-Path $PSScriptRoot 'check-e2e.mjs'
$work = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-e2e-' + [Guid]::NewGuid().ToString('N').Substring(0, 12))
$results = Join-Path $work 'results.jsonl'
New-Item -ItemType Directory -Path $work | Out-Null

function Start-MetaForge([int]$DebugPort) {
  $previous = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$DebugPort"
  try {
    return Start-Process -FilePath $Exe -WorkingDirectory $work -PassThru
  } finally {
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previous
  }
}

function Stop-MetaForge($App) {
  if ($null -eq $App) { return }
  try {
    if (-not $App.HasExited) {
      [void]$App.CloseMainWindow()
      if (-not $App.WaitForExit(8000)) {
        Stop-Process -Id $App.Id -Force -ErrorAction SilentlyContinue
        [void]$App.WaitForExit(5000)
      }
    }
  } catch {
    Stop-Process -Id $App.Id -Force -ErrorAction SilentlyContinue
  }
}

# A dialog helper left waiting (after a failure) is stopped, so nothing of the run stays behind.
function Stop-DialogHelpers {
  Get-CimInstance -ClassName Win32_Process -Filter "Name = 'pwsh.exe' OR Name = 'powershell.exe'" -ErrorAction SilentlyContinue |
    Where-Object { $_.CommandLine -and $_.CommandLine.Contains('e2e-dialog.ps1') } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
}

function Invoke-Phase([string]$Phase, [int]$DebugPort) {
  $app = Start-MetaForge $DebugPort
  try {
    & node $driver $Phase $DebugPort $work $app.Id | Out-Host
    return $LASTEXITCODE
  } finally {
    Stop-MetaForge $app
    Stop-DialogHelpers
  }
}

# The dialog helper runs in this same PowerShell.
$previousShell = $env:E2E_POWERSHELL
$env:E2E_POWERSHELL = (Get-Process -Id $PID).Path
$finished = $true
$exitCode = 1
try {
  & node $driver fixtures $work | Out-Host
  if ($LASTEXITCODE -ne 0) {
    $finished = $false
  } else {
    $phases = @(@{ Name = 'main'; Port = $Port }, @{ Name = 'restart'; Port = $Port + 1 })
    foreach ($phase in $phases) {
      Write-Host ''
      Write-Host "== $($phase.Name) phase"
      $code = Invoke-Phase $phase.Name $phase.Port
      if ($code -ne 0 -and $code -ne 1) { $finished = $false }
    }
  }
} finally {
  $env:E2E_POWERSHELL = $previousShell
  Stop-DialogHelpers
  $entries = @()
  if (Test-Path -LiteralPath $results) {
    $entries = @(Get-Content -LiteralPath $results -Encoding UTF8 | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
  }
  # A line is a check (name, passed) or a note: an observation that does not change the result.
  $checks = @($entries | Where-Object { $null -ne $_.name })
  $notes = @($entries | Where-Object { $null -ne $_.note })
  $failed = @($checks | Where-Object { -not $_.passed }).Count
  Write-Host ''
  if ($checks.Count -gt 0 -and $failed -eq 0 -and $finished) {
    Write-Host "All $($checks.Count) checks passed."
    $exitCode = 0
  } else {
    Write-Host "$failed of $($checks.Count) checks FAILED$(if (-not $finished) { '; a phase did not run to the end' })."
    foreach ($entry in $checks | Where-Object { -not $_.passed }) { Write-Host "  FAIL  [$($entry.phase)] $($entry.name)" }
  }
  if ($notes.Count -gt 0) {
    Write-Host "$($notes.Count) notes (observations that are not checks):"
    foreach ($entry in $notes) { Write-Host "  NOTE  [$($entry.phase)] $($entry.note)" }
  }
  if ($KeepFiles) {
    Write-Host "Files kept in $work"
  } else {
    try {
      Remove-Item -LiteralPath $work -Recurse -Force
    } catch {
      Write-Host "Could not remove the temp folder $work : $($_.Exception.Message)"
      $exitCode = 1
    }
  }
}
exit $exitCode
