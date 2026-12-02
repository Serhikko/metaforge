<#
.SYNOPSIS
  Runs office-lab.ps1 in a child process with a time limit.

.DESCRIPTION
  Office automation can block on a dialog that nobody can see. This wrapper waits up to -TimeoutSeconds and, if the
  lab has not finished, stops it together with the Office instances that automation started (the ones whose command
  line carries -Embedding or /automation). Office applications opened by hand are left alone.

.PARAMETER TimeoutSeconds
  How long to wait before giving up. The default leaves room for the later-minute save.

.PARAMETER SkipLaterMinuteSave
  Passed through to office-lab.ps1.

.PARAMETER OutFile
  Also write the lab's output to this file.

.EXAMPLE
  pwsh -File scripts/labs/run-office-lab.ps1 -OutFile office-lab-run.txt
#>
param(
  [int]$TimeoutSeconds = 300,
  [switch]$SkipLaterMinuteSave,
  [string]$OutFile
)

$ErrorActionPreference = 'Stop'
$lab = Join-Path $PSScriptRoot 'office-lab.ps1'
$out = [IO.Path]::GetTempFileName()
$err = [IO.Path]::GetTempFileName()
$childArgs = @('-NoProfile', '-NonInteractive', '-File', "`"$lab`"")
if ($SkipLaterMinuteSave) { $childArgs += '-SkipLaterMinuteSave' }

try {
  $child = Start-Process pwsh -ArgumentList $childArgs -PassThru -WindowStyle Hidden -RedirectStandardOutput $out -RedirectStandardError $err
  if (-not $child.WaitForExit($TimeoutSeconds * 1000)) {
    Write-Warning "The Office lab did not finish within $TimeoutSeconds s. Stopping it and the Office instances it started."
    Stop-Process -Id $child.Id -Force -ErrorAction SilentlyContinue
    Get-CimInstance Win32_Process -Filter "Name='WINWORD.EXE' OR Name='EXCEL.EXE' OR Name='POWERPNT.EXE'" |
      Where-Object { $_.CommandLine -match '(?i)-Embedding|/automation' } |
      ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
  }
  $text = Get-Content -LiteralPath $out -Raw
  if ($OutFile) { [IO.File]::WriteAllText([IO.Path]::GetFullPath($OutFile, (Get-Location).Path), $text, [Text.UTF8Encoding]::new($false)) }
  $text
  $problems = Get-Content -LiteralPath $err -Raw
  if ($problems) { Write-Warning $problems }
} finally {
  Remove-Item -LiteralPath $out, $err -Force -ErrorAction SilentlyContinue
}
