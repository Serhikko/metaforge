<#
.SYNOPSIS
  Network gate: launches a built MetaForge and fails if anything leaves the app's process tree other than the
  one accepted WebView2 diagnostic connection (ADR-015). Needs no admin rights.

.DESCRIPTION
  Two independent sources are combined:

  1. A Chromium NetLog of the app's WebView2, switched on through WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS (which
     appends to the app's own browser flags; the shipped app never writes one). It records every request made
     through the browser engine's network stack, with host names. Any remote host fails the check.
  2. Windows' TCP and UDP tables, sampled for the app and every child process (WebView2 browser, renderer,
     GPU and network-service processes, the ExifTool sidecar). Each non-loopback endpoint is classified:
       - accepted (ADR-015): an HTTPS connection (port 443) owned by the WebView2 browser process itself. That
         is the runtime's required diagnostic data, sent outside the browser engine's network stack, which
         Microsoft documents as not switchable by apps;
       - anything else fails: other processes or ports, listening sockets, UDP sockets.

  Limits, stated plainly so the result is not over-read:
  - It samples; a connection that opens and closes between two samples can be missed.
  - DNS lookups are made by the Windows DNS Client service on the app's behalf and are not attributed.
  - Traffic made outside the app's process tree (for example by Edge Update) is not covered.
  A test with the app's programs blocked by Windows Firewall (needs admin) was run in M7, by program path, so
  the last two limits applied to it too: see ADR-015 in docs/DECISIONS.md.

.PARAMETER Exe
  The MetaForge executable to run. Default: the release build from `npm run tauri build -- --no-bundle`.

.PARAMETER Seconds
  How long to watch. Interact with the app during this time (add files, switch theme) to cover those paths.

.PARAMETER ExtraBrowserArgs
  Extra WebView2 switches, appended like the NetLog switch. For diagnosing this script only.

.EXAMPLE
  pwsh -File scripts/check-network.ps1 -Seconds 120
#>
[CmdletBinding()]
param(
  [string]$Exe = (Join-Path (Split-Path -Parent $PSScriptRoot) 'src-tauri/target/release/metaforge.exe'),
  [int]$Seconds = 90,
  [string]$ExtraBrowserArgs = ''
)

$ErrorActionPreference = 'Stop'
if (-not (Test-Path -LiteralPath $Exe)) { throw "Not found: $Exe. Build it first: npm run tauri build -- --no-bundle" }
if (Get-Process -Name metaforge -ErrorAction SilentlyContinue) { throw 'MetaForge is already running. Close it first so the process tree is unambiguous.' }

function Test-Loopback([string]$address) {
  return $address -in @('127.0.0.1', '::1') -or $address.StartsWith('127.') -or $address.StartsWith('::ffff:127.')
}

# Process id -> role, for the app and all of its descendants.
function Get-Tree([int]$rootId) {
  $all = @(Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId, Name, CreationDate, CommandLine)
  $tree = @{}
  $queue = [System.Collections.Generic.Queue[int]]::new()
  $queue.Enqueue($rootId)
  while ($queue.Count -gt 0) {
    $id = $queue.Dequeue()
    $process = $all | Where-Object ProcessId -eq $id | Select-Object -First 1
    if (-not $process -or $tree.ContainsKey($id)) { continue }
    $commandLine = "$($process.CommandLine)"
    $tree[$id] = if ($id -eq $rootId) { 'MetaForge' }
      elseif ($process.Name -eq 'msedgewebview2.exe' -and $commandLine -notmatch '--type=') { 'WebView2 browser process' }
      elseif ($commandLine -match '--utility-sub-type=network\.mojom\.NetworkService') { 'WebView2 network service' }
      elseif ($commandLine -match '--type=([a-z-]+)') { "WebView2 $($Matches[1])" }
      else { $process.Name }
    foreach ($child in ($all | Where-Object { $_.ParentProcessId -eq $id -and $_.CreationDate -ge $process.CreationDate })) { $queue.Enqueue([int]$child.ProcessId) }
  }
  return $tree
}

$netlog = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-netlog-' + [Guid]::NewGuid().ToString('N') + '.json')
$previousArgs = $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = ("--log-net-log=`"$netlog`" --net-log-capture-mode=Default $ExtraBrowserArgs").Trim()
try {
  $app = Start-Process -FilePath $Exe -PassThru
} finally {
  if ($null -eq $previousArgs) { Remove-Item Env:\WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS -ErrorAction SilentlyContinue } else { $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $previousArgs }
}

$roles = @{}
$tcp = @{}
$udp = @{}
$samples = 0
$deadline = (Get-Date).AddSeconds($Seconds)
$nextTree = Get-Date
$tree = @{}
"Watching MetaForge (pid $($app.Id)) for $Seconds s..."
try {
  while ((Get-Date) -lt $deadline -and -not $app.HasExited) {
    if ((Get-Date) -ge $nextTree) {
      $tree = Get-Tree $app.Id
      foreach ($entry in $tree.GetEnumerator()) { $roles[$entry.Key] = $entry.Value }
      $nextTree = (Get-Date).AddSeconds(1)
    }
    $ids = [uint32[]]@($tree.Keys)
    if ($ids.Count -gt 0) {
      foreach ($c in @(Get-NetTCPConnection -OwningProcess $ids -ErrorAction SilentlyContinue)) {
        $role = $roles[[int]$c.OwningProcess]
        if ($c.State -eq 'Listen') {
          if (-not (Test-Loopback $c.LocalAddress)) { $tcp["listen|$role|$($c.LocalAddress)|$($c.LocalPort)"] = [pscustomobject]@{ Kind = 'listen'; Role = $role; Address = $c.LocalAddress; Port = $c.LocalPort } }
        } elseif (-not (Test-Loopback $c.RemoteAddress) -and $c.RemoteAddress -notin @('0.0.0.0', '::')) {
          $tcp["out|$role|$($c.RemoteAddress)|$($c.RemotePort)"] = [pscustomobject]@{ Kind = 'out'; Role = $role; Address = $c.RemoteAddress; Port = $c.RemotePort }
        }
      }
      foreach ($u in @(Get-NetUDPEndpoint -OwningProcess $ids -ErrorAction SilentlyContinue)) {
        if (-not (Test-Loopback $u.LocalAddress)) { $udp["$($roles[[int]$u.OwningProcess])|$($u.LocalAddress)|$($u.LocalPort)"] = $true }
      }
    }
    $samples++
    Start-Sleep -Milliseconds 100
  }
} finally {
  if (-not $app.HasExited) {
    # A graceful close lets WebView2 finish writing the NetLog.
    [void]$app.CloseMainWindow()
    if (-not $app.WaitForExit(10000)) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue }
  }
}
Start-Sleep -Seconds 2

$netlogText = if (Test-Path -LiteralPath $netlog) { [IO.File]::ReadAllText($netlog) } else { '' }
Remove-Item -LiteralPath $netlog -ErrorAction SilentlyContinue
$hosts = @([regex]::Matches($netlogText, '"(?:host|url|origin|server)"\s*:\s*"(?:https?://)?([a-z0-9.-]+\.[a-z]{2,})') |
  ForEach-Object { $_.Groups[1].Value.ToLower() } |
  Where-Object { $_ -notmatch '^(tauri|ipc)\.localhost$|^localhost$' } |
  Select-Object -Unique)

$accepted = @()
$unexpected = @()
if ($netlogText.Length -lt 1024) { $unexpected += 'The WebView2 NetLog was not written, so engine requests could not be checked.' }
foreach ($h in $hosts) { $unexpected += "The browser engine requested $h (NetLog)." }
foreach ($e in $tcp.Values) {
  if ($e.Kind -eq 'listen') { $unexpected += "$($e.Role) listens on $($e.Address):$($e.Port)." }
  elseif ($e.Role -eq 'WebView2 browser process' -and $e.Port -eq 443) { $accepted += "$($e.Role) -> $($e.Address):443" }
  else { $unexpected += "$($e.Role) connected to $($e.Address):$($e.Port)." }
}
foreach ($key in $udp.Keys) { $parts = $key -split '\|'; $unexpected += "$($parts[0]) opened a UDP socket on $($parts[1]):$($parts[2])." }

''
"Samples: $samples over $Seconds s. Processes seen: " + (($roles.Values | Group-Object | ForEach-Object { if ($_.Count -gt 1) { "$($_.Name) x$($_.Count)" } else { $_.Name } }) -join ', ')
"NetLog: {0:N0} KB, remote hosts requested by the browser engine: {1}" -f ($netlogText.Length / 1KB), $(if ($hosts.Count) { $hosts -join ', ' } else { 'none' })
''
if ($accepted.Count) {
  'Accepted (ADR-015, WebView2 required diagnostic data):'
  $accepted | Sort-Object -Unique | ForEach-Object { "  $_" }
} else {
  'Accepted (ADR-015): none seen in this run.'
}
if ($unexpected.Count) {
  ''
  'UNEXPECTED:'
  $unexpected | Sort-Object -Unique | ForEach-Object { "  $_" }
  ''
  'FAIL'
  exit 1
}
''
'PASS: nothing left the app except the accepted WebView2 diagnostic connection.'
