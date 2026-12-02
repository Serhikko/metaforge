<#
.SYNOPSIS
  Security smoke test of a built MetaForge: CSP enforcement, IPC capability gating, navigation guard, startup errors.

.DESCRIPTION
  Launches the app with WebView2's DevTools port enabled on loopback only (through the
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS environment variable, which appends to the app's own browser flags),
  runs scripts/check-webview.mjs against it, then closes the app. The shipped app never opens a debugging port;
  only this test process sets the variable. Exit code 0 means every check passed.

.PARAMETER Exe
  The MetaForge executable. Default: the release build from `npm run tauri build -- --no-bundle`.

.PARAMETER Screenshot
  Optional path for a PNG screenshot of the window contents.

.EXAMPLE
  pwsh -File scripts/check-webview.ps1
#>
[CmdletBinding()]
param(
  [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/target/release/metaforge.exe'),
  [string]$Screenshot,
  [int]$Port = 9333
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { throw "Not found: $Exe. Build it first: npm run tauri build -- --no-bundle" }
if (Get-Process -Name metaforge -ErrorAction SilentlyContinue) { throw 'MetaForge is already running. Close it first.' }

$previous = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-address=127.0.0.1 --remote-debugging-port=$Port"
try {
  $app = Start-Process -FilePath $Exe -PassThru
} finally {
  $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previous
}
try {
  $nodeArgs = @((Join-Path $PSScriptRoot 'check-webview.mjs'), $Port)
  if ($Screenshot) { $nodeArgs += $Screenshot }
  node @nodeArgs
  $code = $LASTEXITCODE
} finally {
  if (-not $app.HasExited) {
    [void]$app.CloseMainWindow()
    if (-not $app.WaitForExit(8000)) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
  }
}
exit $code
