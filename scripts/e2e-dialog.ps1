<#
.SYNOPSIS
  Fills in, or cancels, a native file dialog that MetaForge opened; part of the end-to-end check.

.DESCRIPTION
  scripts/check-e2e.mjs starts this helper just before it clicks the button that makes MetaForge open a
  Windows file dialog (the Open dialog of "Add files", or the Save As dialog of a save). The helper waits
  for a dialog with the given title that belongs to the given MetaForge process, then does what a person
  would: types a folder or a file name into the dialog's "File name" box and presses Open or Save, or
  presses Cancel. It uses plain window messages (no UI Automation), so it runs in Windows PowerShell 5.1
  and in PowerShell 7.

  It prints one line, "OK: ..." or "ERROR: ...", and exits with 0 or 1. On an error it cancels the
  dialog, so MetaForge is never left waiting.

.PARAMETER Action
  open:   go to the folder in the spec file, then select the file names it lists ({"folder", "names"}).
  save:   save under the full path in the spec file ({"path"}).
  cancel: press Cancel.

.PARAMETER ProcessId
  The MetaForge process that owns the dialog.

.PARAMETER Title
  The dialog's exact title, such as "Add files to MetaForge" or "Save the changed PDF as".

.PARAMETER SpecFile
  A UTF-8 JSON file with the folder and names, or the path (file names may hold any character).

.EXAMPLE
  pwsh -NoProfile -File scripts/e2e-dialog.ps1 -Action cancel -ProcessId 1234 -Title "Save the changed PDF as"
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory)][ValidateSet('open', 'save', 'cancel')][string]$Action,
  [Parameter(Mandatory)][int]$ProcessId,
  [Parameter(Mandatory)][string]$Title,
  [string]$SpecFile,
  [int]$TimeoutSeconds = 60
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

if (-not ('MetaForgeE2eDialog' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public static class MetaForgeE2eDialog {
  private delegate bool EnumProc(IntPtr window, IntPtr parameter);
  [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr parameter);
  [DllImport("user32.dll")] private static extern bool EnumChildWindows(IntPtr parent, EnumProc callback, IntPtr parameter);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetClassName(IntPtr window, StringBuilder name, int size);
  [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint processId);
  [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr window);
  [DllImport("user32.dll")] private static extern int GetDlgCtrlID(IntPtr window);
  [DllImport("user32.dll")] private static extern IntPtr GetParent(IntPtr window);
  [DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr window, uint command);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wParam, StringBuilder lParam, uint flags, uint timeout, out IntPtr result);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr wParam, string lParam, uint flags, uint timeout, out IntPtr result);
  [DllImport("user32.dll")] private static extern bool PostMessage(IntPtr window, uint message, IntPtr wParam, IntPtr lParam);

  private const uint WM_SETTEXT = 0x000C;
  private const uint WM_GETTEXT = 0x000D;
  private const uint WM_COMMAND = 0x0111;
  private const uint SMTO_ABORTIFHUNG = 0x0002;
  private const uint GW_OWNER = 4;
  // The "File name" box: 1148 in the Open dialog, 1001 in the Save dialog.
  private const int OPEN_NAME_BOX = 1148;
  private const int SAVE_NAME_BOX = 1001;

  public static string ClassOf(IntPtr window) {
    var name = new StringBuilder(256);
    GetClassName(window, name, name.Capacity);
    return name.ToString();
  }

  public static string TextOf(IntPtr window) {
    var text = new StringBuilder(8192);
    IntPtr result;
    SendMessageTimeout(window, WM_GETTEXT, (IntPtr)text.Capacity, text, SMTO_ABORTIFHUNG, 3000, out result);
    return text.ToString();
  }

  private static List<IntPtr> TopWindows(uint processId) {
    var found = new List<IntPtr>();
    EnumWindows((window, parameter) => {
      uint owner;
      GetWindowThreadProcessId(window, out owner);
      if (owner == processId && IsWindowVisible(window)) found.Add(window);
      return true;
    }, IntPtr.Zero);
    return found;
  }

  /// A visible dialog of the process with exactly this title.
  public static IntPtr FindDialog(uint processId, string title) {
    foreach (var window in TopWindows(processId)) {
      if (ClassOf(window) == "#32770" && TextOf(window) == title) return window;
    }
    return IntPtr.Zero;
  }

  /// Dialogs and message boxes the dialog itself opened (an error or a confirmation).
  public static List<IntPtr> OwnedPopups(uint processId, IntPtr owner) {
    var found = new List<IntPtr>();
    foreach (var window in TopWindows(processId)) {
      if (window != owner && GetWindow(window, GW_OWNER) == owner) found.Add(window);
    }
    return found;
  }

  public static List<IntPtr> Descendants(IntPtr parent) {
    var found = new List<IntPtr>();
    EnumChildWindows(parent, (window, parameter) => { found.Add(window); return true; }, IntPtr.Zero);
    return found;
  }

  public static IntPtr FileNameBox(IntPtr dialog) {
    foreach (var window in Descendants(dialog)) {
      if (ClassOf(window) != "Edit") continue;
      int id = GetDlgCtrlID(window);
      if (id == OPEN_NAME_BOX || id == SAVE_NAME_BOX) return window;
    }
    return IntPtr.Zero;
  }

  /// The folder the dialog shows, as its address bar reads ("Address: C:\...").
  public static string AddressText(IntPtr dialog) {
    foreach (var window in Descendants(dialog)) {
      if (ClassOf(window) == "ToolbarWindow32" && ClassOf(GetParent(window)) == "Breadcrumb Parent") return TextOf(window);
    }
    return "";
  }

  /// All the text a message box shows.
  public static string PopupText(IntPtr popup) {
    var parts = new List<string>();
    var own = TextOf(popup);
    if (own.Length > 0) parts.Add(own);
    foreach (var window in Descendants(popup)) {
      var cls = ClassOf(window);
      if (cls == "Static" || cls == "DirectUIHWND") {
        var text = TextOf(window);
        if (text.Trim().Length > 0) parts.Add(text.Trim());
      }
    }
    return string.Join(" | ", parts);
  }

  public static bool SetText(IntPtr window, string text) {
    IntPtr result;
    return SendMessageTimeout(window, WM_SETTEXT, IntPtr.Zero, text, SMTO_ABORTIFHUNG, 5000, out result) != IntPtr.Zero;
  }

  /// Presses a dialog button by its command id: 1 is Open or Save, 2 is Cancel, 7 is No.
  public static void Press(IntPtr dialog, int command) {
    PostMessage(dialog, WM_COMMAND, (IntPtr)command, IntPtr.Zero);
  }
}
'@
}

$owner = [uint32]$ProcessId
$deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
$dialog = [IntPtr]::Zero

function Finish([bool]$Ok, [string]$Message) {
  if (-not $Ok -and $dialog -ne [IntPtr]::Zero -and [MetaForgeE2eDialog]::IsWindow($dialog)) {
    [MetaForgeE2eDialog]::Press($dialog, 2)
  }
  if ($Ok) { "OK: $Message" } else { "ERROR: $Message" }
  exit ([int](-not $Ok))
}

# Closes any message box the dialog opened and returns what it said, or $null when there is none.
function Close-Popups {
  $popups = [MetaForgeE2eDialog]::OwnedPopups($owner, $dialog)
  if ($popups.Count -eq 0) { return $null }
  $texts = foreach ($popup in $popups) { [MetaForgeE2eDialog]::PopupText($popup) }
  foreach ($popup in $popups) {
    foreach ($command in 7, 2, 1) {
      if ([MetaForgeE2eDialog]::IsWindow($popup)) { [MetaForgeE2eDialog]::Press($popup, $command); Start-Sleep -Milliseconds 200 }
    }
  }
  return ($texts -join ' / ')
}

function Wait-Closed([string]$After) {
  $limit = [DateTime]::UtcNow.AddSeconds(20)
  while ([MetaForgeE2eDialog]::IsWindow($dialog)) {
    $popup = Close-Popups
    if ($null -ne $popup) { Finish $false "after $After the dialog showed a message: $popup" }
    if ([DateTime]::UtcNow -gt $limit) { Finish $false "the dialog did not close after $After" }
    Start-Sleep -Milliseconds 100
  }
}

function Get-NameBox {
  $limit = [DateTime]::UtcNow.AddSeconds(10)
  do {
    $box = [MetaForgeE2eDialog]::FileNameBox($dialog)
    if ($box -ne [IntPtr]::Zero) { return $box }
    Start-Sleep -Milliseconds 100
  } while ([DateTime]::UtcNow -lt $limit)
  Finish $false 'the dialog has no File name box'
}

try {
  while ($dialog -eq [IntPtr]::Zero) {
    if ([DateTime]::UtcNow -gt $deadline) { Finish $false "no dialog titled '$Title' appeared within $TimeoutSeconds s" }
    Start-Sleep -Milliseconds 100
    $dialog = [MetaForgeE2eDialog]::FindDialog($owner, $Title)
  }
  # Let the dialog finish building its controls before typing into it.
  Start-Sleep -Milliseconds 500

  $spec = $null
  if ($SpecFile) { $spec = Get-Content -Raw -Encoding UTF8 -LiteralPath $SpecFile | ConvertFrom-Json }

  switch ($Action) {
    'cancel' {
      [MetaForgeE2eDialog]::Press($dialog, 2)
      Wait-Closed 'Cancel'
      Finish $true 'cancelled'
    }
    'save' {
      $box = Get-NameBox
      if (-not [MetaForgeE2eDialog]::SetText($box, [string]$spec.path)) { Finish $false 'could not type the file name' }
      [MetaForgeE2eDialog]::Press($dialog, 1)
      Wait-Closed 'Save'
      Finish $true 'saved'
    }
    'open' {
      $folder = ([string]$spec.folder).TrimEnd('\')
      $box = Get-NameBox
      if (-not [MetaForgeE2eDialog]::SetText($box, $folder)) { Finish $false 'could not type the folder' }
      [MetaForgeE2eDialog]::Press($dialog, 1)
      # Wait until the dialog shows the folder (its address bar ends with it), as a person would.
      $limit = [DateTime]::UtcNow.AddSeconds(15)
      while (-not ([MetaForgeE2eDialog]::AddressText($dialog)).TrimEnd('\').EndsWith($folder, [StringComparison]::OrdinalIgnoreCase)) {
        if (-not [MetaForgeE2eDialog]::IsWindow($dialog)) { Finish $false 'the dialog closed when the folder was entered' }
        $popup = Close-Popups
        if ($null -ne $popup) { Finish $false "entering the folder showed a message: $popup" }
        if ([DateTime]::UtcNow -gt $limit) { Finish $false "the dialog did not go to the folder; it shows '$([MetaForgeE2eDialog]::AddressText($dialog))'" }
        Start-Sleep -Milliseconds 100
      }
      Start-Sleep -Milliseconds 300
      $names = (@($spec.names) | ForEach-Object { '"' + [string]$_ + '"' }) -join ' '
      $box = Get-NameBox
      if (-not [MetaForgeE2eDialog]::SetText($box, $names)) { Finish $false 'could not type the file names' }
      [MetaForgeE2eDialog]::Press($dialog, 1)
      Wait-Closed 'Open'
      Finish $true "opened $(@($spec.names).Count) files"
    }
  }
} catch {
  Finish $false "helper failed: $($_.Exception.Message)"
}
