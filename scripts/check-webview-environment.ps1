<#
.SYNOPSIS
  WebView2 environment check (ADR-024): starts a built MetaForge and fails unless WebView2 keeps its crash
  reports on the computer and runs with the window's browser flags, data folder and language.

.DESCRIPTION
  MetaForge creates its WebView2 environment itself (src-tauri/src/webview_env.rs), with
  IsCustomCrashReportingEnabled, and sets what wry would otherwise have set. While the app runs, this script
  checks:

  1. The WebView2 browser process (msedgewebview2.exe started by the app, without a --type switch) has
     --edge-webview-disable-crash-reporting=1, which WebView2 adds for IsCustomCrashReportingEnabled, every
     switch of the main window's additionalBrowserArgs in tauri.conf.json, one --lang switch naming the
     language of Windows' interface as the app names it (webview_env.rs: LCIDToLocaleName of
     GetUserDefaultUILanguage, neutral names allowed), and the data folder Tauri gives the window:
     <local application data>\<identifier>\EBWebView.
  2. The crash handler's settings (EBWebView\Crashpad\settings.dat), which the browser process writes each
     time it starts, have uploads switched off. It is a Crashpad settings file: four bytes "sdPC" (the magic
     number 'CPds' stored little-endian), a 32-bit version, then a 32-bit options field whose lowest bit
     means "uploads enabled" (Crashpad's client/settings.cc). The script reads it once it has been written by
     this run and has stopped changing.

  Limits, stated plainly so the result is not over-read:
  - The switch and the file layout are how this WebView2 version records the choice, not a documented
    interface. If an update changes them, the script fails instead of passing.
  - It checks what WebView2 decided when it started. It does not crash the app or watch for an upload;
    scripts/check-network.ps1 watches the app's connections.

.PARAMETER Exe
  The MetaForge executable to run. Default: the release build from `npm run tauri build -- --no-bundle`.

.PARAMETER TimeoutSeconds
  How long to wait for WebView2 to start and write its crash settings.

.EXAMPLE
  pwsh -File scripts/check-webview-environment.ps1
#>
[CmdletBinding()]
param(
  [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/target/release/metaforge.exe'),
  [int]$TimeoutSeconds = 30
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { throw "Not found: $Exe. Build it first: npm run tauri build -- --no-bundle" }
if (Get-Process -Name metaforge -ErrorAction SilentlyContinue) { throw 'MetaForge is already running. Close it first.' }

$config = Get-Content -Raw -LiteralPath (Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/tauri.conf.json') | ConvertFrom-Json
$mainWindow = $config.app.windows | Where-Object label -eq 'main' | Select-Object -First 1
if (-not $mainWindow) { throw 'tauri.conf.json has no window labelled "main".' }
# The data folder Tauri gives the window: the local application data folder, then the app's identifier.
$localAppData = [Environment]::GetFolderPath([Environment+SpecialFolder]::LocalApplicationData)
$profileDir = Join-Path $localAppData "$($config.identifier)\EBWebView"
$settings = Join-Path $profileDir 'Crashpad\settings.dat'
# The language of Windows' interface, named as webview_env.rs names it for WebView2 (ui_language).
Add-Type -Namespace MetaForgeCheck -Name Locale -MemberDefinition @'
[DllImport("kernel32.dll")] public static extern ushort GetUserDefaultUILanguage();
[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern int LCIDToLocaleName(uint locale, System.Text.StringBuilder name, int size, uint flags);
'@
$localeName = [Text.StringBuilder]::new(85) # LOCALE_NAME_MAX_LENGTH
$nameLength = [MetaForgeCheck.Locale]::LCIDToLocaleName([MetaForgeCheck.Locale]::GetUserDefaultUILanguage(), $localeName, $localeName.Capacity, 0x08000000) # LOCALE_ALLOW_NEUTRAL_NAMES
$uiLanguage = if ($nameLength -gt 0) { $localeName.ToString() } else { '' }

function Read-Settings {
  # Shared read: the browser process may still hold the file open.
  $stream = [IO.File]::Open($settings, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete)
  try {
    $bytes = [byte[]]::new([Math]::Min($stream.Length, 64))
    [void]$stream.Read($bytes, 0, $bytes.Length)
    return , $bytes
  } finally {
    $stream.Dispose()
  }
}

# A command line's arguments, with their quotes removed: --user-data-dir="C:\a b" becomes --user-data-dir=C:\a b.
function Split-CommandLine([string]$commandLine) {
  return @([regex]::Matches($commandLine, '(?:[^\s"]+|"[^"]*")+') | ForEach-Object { $_.Value.Replace('"', '') })
}

# Times on disk can be a little behind the clock; anything written from two seconds before the start counts.
$started = (Get-Date).AddSeconds(-2)
$app = Start-Process -FilePath $Exe -PassThru
$bytes = $null
$written = $null
$browser = $null
try {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  while ((Get-Date) -lt $deadline -and -not $app.HasExited) {
    $file = Get-Item -LiteralPath $settings -ErrorAction SilentlyContinue
    if ($file -and $file.LastWriteTime -ge $started) {
      # Written by this run: read it once it has not changed for three seconds.
      $current = Read-Settings
      $stableSince = Get-Date
      while ((Get-Date) -lt $stableSince.AddSeconds(3) -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 250
        $again = Read-Settings
        if ([Convert]::ToHexString($again) -ne [Convert]::ToHexString($current)) { $current = $again; $stableSince = Get-Date }
      }
      $bytes = $current
      $written = (Get-Item -LiteralPath $settings).LastWriteTime
      break
    }
    Start-Sleep -Milliseconds 250
  }
  $browser = Get-CimInstance Win32_Process -Filter "Name = 'msedgewebview2.exe' AND ParentProcessId = $($app.Id)" |
    Where-Object { "$($_.CommandLine)" -notmatch '--type=' } | Select-Object -First 1
} finally {
  if (-not $app.HasExited) {
    [void]$app.CloseMainWindow()
    if (-not $app.WaitForExit(10000)) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
  }
}

$failures = [System.Collections.Generic.List[string]]::new()
function Pass([string]$message) { "ok    $message" }
function Fail([string]$message) { $failures.Add($message); "FAIL  $message" }

if (-not $browser) {
  Fail 'No WebView2 browser process was found under the app.'
} else {
  $arguments = Split-CommandLine "$($browser.CommandLine)"
  if ($arguments -contains '--edge-webview-disable-crash-reporting=1') {
    Pass 'The browser process has --edge-webview-disable-crash-reporting=1.'
  } else {
    Fail 'The browser process lacks --edge-webview-disable-crash-reporting=1, so WebView2 may send crash reports.'
  }
  $missing = @(($mainWindow.additionalBrowserArgs -split '\s+') | Where-Object { $_ -and $arguments -notcontains $_ })
  if ($missing.Count -eq 0) {
    Pass 'The browser process has every switch of the window''s additionalBrowserArgs.'
  } else {
    Fail "The browser process lacks the window's switches: $($missing -join ' ')"
  }
  $dataDirs = @($arguments | Where-Object { $_.StartsWith('--user-data-dir=') } | ForEach-Object { $_.Substring('--user-data-dir='.Length) })
  if ($dataDirs.Count -eq 1 -and [IO.Path]::GetFullPath($dataDirs[0]).TrimEnd('\') -ieq [IO.Path]::GetFullPath($profileDir).TrimEnd('\')) {
    Pass 'The browser process uses the data folder Tauri gives the window (<local app data>\<identifier>\EBWebView).'
  } else {
    Fail 'The browser process does not use the data folder Tauri gives the window.'
  }
  $languages = @($arguments | Where-Object { $_.StartsWith('--lang=') })
  if (-not $uiLanguage) {
    Fail 'Windows gives no name for its interface language, so the --lang switch cannot be checked.'
  } elseif ($languages.Count -eq 1 -and $languages[0] -ieq "--lang=$uiLanguage") {
    Pass "The browser process has the language of Windows' interface ($($languages[0]))."
  } else {
    $found = if ($languages.Count) { $languages -join ' ' } else { 'no --lang switch' }
    Fail "The browser process has $found, not --lang=$uiLanguage, the language of Windows' interface."
  }
}

if ($null -eq $bytes) {
  Fail "WebView2 did not write its crash settings in $TimeoutSeconds s (<local app data>\$($config.identifier)\EBWebView\Crashpad\settings.dat)."
} elseif ($bytes.Length -lt 12 -or [Text.Encoding]::ASCII.GetString($bytes, 0, 4) -ne 'sdPC') {
  Fail 'The crash settings file is not recognised (it does not start with Crashpad''s magic number).'
} else {
  $version = [BitConverter]::ToUInt32($bytes, 4)
  $options = [BitConverter]::ToUInt32($bytes, 8)
  $read = 'crash settings written at {0:HH:mm:ss}, Crashpad settings version {1}, options 0x{2:x8}' -f $written, $version, $options
  if ($options -band 1) {
    Fail "Crash report uploads are on ($read)."
  } else {
    Pass "Crash report uploads are off ($read)."
  }
}

''
if ($failures.Count) {
  "FAIL: $($failures.Count) check(s) failed."
  exit 1
}
'PASS: WebView2 keeps its crash reports on the computer and runs with the window''s flags, data folder and language.'
