<#
.SYNOPSIS
  Shows how Windows file-replace primitives and timestamp APIs behave on the volume that holds the system temp folder.

.DESCRIPTION
  Evidence for docs/PLAN_REVIEW.md: findings F1, N4, N5, N6, N7, N8 and Appendix A.1 - A.2.

  Works only on throwaway files in a new folder under the system temp directory and deletes that folder at the end.
  Prints no paths or user names. Needs PowerShell 7+. No admin rights. Takes a few seconds.
#>
$ErrorActionPreference = 'Stop'
$lab = Join-Path ([IO.Path]::GetTempPath()) ('metaforge-ntfs-lab-' + [Guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $lab | Out-Null

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class FsLab {
  [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
  static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr sa, uint disp, uint flags, IntPtr tmpl);
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool SetFileInformationByHandle(SafeFileHandle h, int cls, IntPtr info, uint size);
  [StructLayout(LayoutKind.Sequential)]
  struct FILE_BASIC_INFO { public long CreationTime; public long LastAccessTime; public long LastWriteTime; public long ChangeTime; public uint FileAttributes; }
  [DllImport("kernel32.dll", SetLastError = true)]
  static extern bool GetFileInformationByHandleEx(SafeFileHandle h, int cls, out FILE_BASIC_INFO info, uint size);

  // Rename through FileRenameInfoEx (class 22), the call behind POSIX-semantics renames. Returns a Win32 error code.
  // flags: 0x1 replace if exists, 0x2 POSIX semantics, 0x40 ignore the read-only attribute.
  public static int RenameEx(string src, string dst, uint flags) {
    using (var h = CreateFileW(src, 0x00010000 | 0x00100000 | 0x80, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
      if (h.IsInvalid) return Marshal.GetLastWin32Error();
      byte[] name = System.Text.Encoding.Unicode.GetBytes(dst);
      int size = 20 + name.Length + 2;
      IntPtr buf = Marshal.AllocHGlobal(size);
      try {
        for (int i = 0; i < size; i++) Marshal.WriteByte(buf, i, 0);
        Marshal.WriteInt32(buf, 0, (int)flags);
        Marshal.WriteInt32(buf, 16, name.Length);
        Marshal.Copy(name, 0, IntPtr.Add(buf, 20), name.Length);
        if (!SetFileInformationByHandle(h, 22, buf, (uint)size)) return Marshal.GetLastWin32Error();
        return 0;
      } finally { Marshal.FreeHGlobal(buf); }
    }
  }
  // Tries to open an existing file with the given access mask. Returns a Win32 error code (0 = opened).
  public static int TryOpen(string path, uint access) {
    using (var h = CreateFileW(path, access, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
      return h.IsInvalid ? Marshal.GetLastWin32Error() : 0;
    }
  }
  // All four NTFS times, including the change time that Explorer does not show.
  public static string Basic(string path) {
    using (var h = CreateFileW(path, 0x80, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) {
      if (h.IsInvalid) return "open failed " + Marshal.GetLastWin32Error();
      FILE_BASIC_INFO b;
      if (!GetFileInformationByHandleEx(h, 0, out b, (uint)Marshal.SizeOf(typeof(FILE_BASIC_INFO)))) return "query failed " + Marshal.GetLastWin32Error();
      Func<long, string> f = t => DateTime.FromFileTimeUtc(t).ToString("yyyy-MM-dd HH:mm:ss.fffffff");
      return "created=" + f(b.CreationTime) + " | written=" + f(b.LastWriteTime) + " | accessed=" + f(b.LastAccessTime) + " | changed=" + f(b.ChangeTime);
    }
  }
}
'@

$oldC = [datetime]::new(2001, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
$oldW = [datetime]::new(2002, 2, 2, 0, 0, 0, [DateTimeKind]::Utc)
$guests = [System.Security.Principal.SecurityIdentifier]::new('S-1-5-32-546')

function State($label, $path) {
  $i = Get-Item -LiteralPath $path -Force
  $streams = (Get-Item -LiteralPath $path -Stream * -Force | ForEach-Object Stream) -join ','
  $acl = [System.IO.FileSystemAclExtensions]::GetAccessControl([IO.FileInfo]::new($path))
  $ace = [bool]($acl.GetAccessRules($true, $false, [System.Security.Principal.SecurityIdentifier]) | Where-Object { $_.IdentityReference.Value -eq 'S-1-5-32-546' })
  '{0}' -f $label
  '    content={0}  created={1:yyyy-MM-dd HH:mm:ss}Z  written={2:yyyy-MM-dd HH:mm:ss}Z  attrs={3}' -f [IO.File]::ReadAllText($path), $i.CreationTimeUtc, $i.LastWriteTimeUtc, $i.Attributes
  '    streams=[{0}]  explicitGuestsAce={1}' -f $streams, $ace
}

# An "original" with things a save must not lose silently, plus the temp file that is meant to replace it.
function New-Scenario($name) {
  $target = Join-Path $lab "$name.docx"
  $tmp = "$target.tmp"
  [IO.File]::WriteAllText($target, 'ORIGINAL')
  Set-Content -LiteralPath $target -Stream 'Zone.Identifier' -Value "[ZoneTransfer]`r`nZoneId=3`r`nHostUrl=https://example.invalid/file.docx"
  $fi = [IO.FileInfo]::new($target)
  $acl = [System.IO.FileSystemAclExtensions]::GetAccessControl($fi)
  $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($guests, 'Read', 'Allow'))
  [System.IO.FileSystemAclExtensions]::SetAccessControl($fi, $acl)
  (Get-Item -LiteralPath $target).Attributes = 'Hidden'
  [IO.File]::SetCreationTimeUtc($target, $oldC)
  [IO.File]::SetLastWriteTimeUtc($target, $oldW)
  [IO.File]::WriteAllText($tmp, 'REPLACEMENT')
  [pscustomobject]@{ Target = $target; Tmp = $tmp }
}

try {
  $fs = try { (Get-Volume -FilePath $lab).FileSystemType } catch { 'unknown' }
  'Windows build {0} | PowerShell {1} | file system of the temp volume: {2}' -f [Environment]::OSVersion.Version.Build, $PSVersionTable.PSVersion, $fs
  'Run at {0:yyyy-MM-dd HH:mm:ss}Z. Every original below starts with created=2001-01-01, written=2002-02-02,' -f [datetime]::UtcNow
  'a Zone.Identifier stream (Mark-of-the-Web), an explicit ACL entry for Guests, and the Hidden attribute.'

  ''
  '=== 1. Baseline (before any replace) ==='
  $s = New-Scenario 'baseline'; State 'original' $s.Target; State 'temp file' $s.Tmp

  ''
  '=== 2. Delete the original, then create a NEW file with the same name (tunnelling) ==='
  $s = New-Scenario 'tunnel'
  Remove-Item -LiteralPath $s.Target -Force
  [IO.File]::WriteAllText($s.Target, 'BRANDNEW')
  State 'after delete + create' $s.Target

  ''
  '=== 3. MoveFileEx(REPLACE_EXISTING): [IO.File]::Move(tmp, target, overwrite) ==='
  $s = New-Scenario 'movefileex'
  [IO.File]::Move($s.Tmp, $s.Target, $true)
  State 'after MoveFileEx replace' $s.Target

  ''
  '=== 4. ReplaceFileW: [IO.File]::Replace(tmp, target, null) ==='
  $s = New-Scenario 'replacefile'
  [IO.File]::Replace($s.Tmp, $s.Target, [NullString]::Value)
  State 'after ReplaceFileW' $s.Target

  ''
  '=== 5. POSIX-semantics rename (FileRenameInfoEx, replace-if-exists) ==='
  $s = New-Scenario 'posixrename'
  $rc = [FsLab]::RenameEx($s.Tmp, $s.Target, 3)
  "win32 error: $rc"
  State 'after POSIX-semantics rename' $s.Target

  ''
  '=== 6. Two-step swap: rename the original away, then rename the temp file into place ==='
  $s = New-Scenario 'twostep'
  [IO.File]::Move($s.Target, "$($s.Target).old")
  [IO.File]::Move($s.Tmp, $s.Target)
  State 'after two-step swap' $s.Target

  ''
  '=== 7. Read-only original ==='
  $s = New-Scenario 'readonly'
  (Get-Item -LiteralPath $s.Target -Force).Attributes = 'ReadOnly'
  'open for write (GENERIC_WRITE)            -> win32 error ' + [FsLab]::TryOpen($s.Target, 0x40000000)
  'open for attributes (FILE_WRITE_ATTRIBUTES) -> win32 error ' + [FsLab]::TryOpen($s.Target, 0x100)
  try { [IO.File]::SetLastWriteTimeUtc($s.Target, [datetime]::new(2003, 3, 3, 0, 0, 0, [DateTimeKind]::Utc)); 'set a time through an attributes-only handle: succeeded -> ' + (Get-Item -LiteralPath $s.Target -Force).LastWriteTimeUtc.ToString('yyyy-MM-dd') } catch { 'set a time on the read-only file: FAILED -> ' + $_.Exception.InnerException.GetType().Name }
  try { [IO.File]::Move($s.Tmp, $s.Target, $true); 'MoveFileEx replace: SUCCEEDED' } catch { 'MoveFileEx replace: FAILED -> ' + $_.Exception.InnerException.Message }
  if (Test-Path -LiteralPath $s.Tmp) {
    'POSIX rename, no ignore-read-only flag     -> win32 error ' + [FsLab]::RenameEx($s.Tmp, $s.Target, 3)
  }
  if (Test-Path -LiteralPath $s.Tmp) {
    'POSIX rename with ignore-read-only (0x40)  -> win32 error ' + [FsLab]::RenameEx($s.Tmp, $s.Target, 0x43)
  }
  $s = New-Scenario 'readonly2'
  (Get-Item -LiteralPath $s.Target -Force).Attributes = 'ReadOnly'
  try { [IO.File]::Replace($s.Tmp, $s.Target, [NullString]::Value); 'ReplaceFileW: SUCCEEDED' } catch { 'ReplaceFileW: FAILED -> ' + $_.Exception.InnerException.Message }

  ''
  '=== 8. The four NTFS times after an ordinary timestamp edit ==='
  $p = Join-Path $lab 'times.txt'
  [IO.File]::WriteAllText($p, 'x')
  [IO.File]::SetCreationTimeUtc($p, $oldC); [IO.File]::SetLastWriteTimeUtc($p, $oldW); [IO.File]::SetLastAccessTimeUtc($p, $oldW)
  [FsLab]::Basic($p)

  ''
  '=== 9. 100 ns precision round trip ==='
  $ticks = [datetime]::new(2010, 5, 6, 7, 8, 9, [DateTimeKind]::Utc).AddTicks(1234567)
  [IO.File]::SetLastWriteTimeUtc($p, $ticks)
  'set   {0:yyyy-MM-dd HH:mm:ss.fffffff}' -f $ticks
  'read  {0:yyyy-MM-dd HH:mm:ss.fffffff}' -f (Get-Item -LiteralPath $p).LastWriteTimeUtc

  ''
  '=== 10. Plain copy (CopyFile) of the original ==='
  $s = New-Scenario 'copy'
  $copy = Join-Path $lab 'copy_of_original.docx'
  [IO.File]::Copy($s.Target, $copy)
  State 'the copy' $copy

  ''
  '=== 11. Hard link: replace one name, then read the other ==='
  $s = New-Scenario 'hardlink1'
  $link = Join-Path $lab 'hardlink1_other_name.docx'
  New-Item -ItemType HardLink -Path $link -Target $s.Target | Out-Null
  [IO.File]::Move($s.Tmp, $s.Target, $true)
  'MoveFileEx   : replaced name now holds ' + [IO.File]::ReadAllText($s.Target) + ' ; other name still holds ' + [IO.File]::ReadAllText($link)
  $s = New-Scenario 'hardlink2'
  $link = Join-Path $lab 'hardlink2_other_name.docx'
  New-Item -ItemType HardLink -Path $link -Target $s.Target | Out-Null
  [IO.File]::Replace($s.Tmp, $s.Target, [NullString]::Value)
  'ReplaceFileW : replaced name now holds ' + [IO.File]::ReadAllText($s.Target) + ' ; other name still holds ' + [IO.File]::ReadAllText($link)

  ''
  '=== 12. Last-access time ==='
  try { 'policy: ' + ((fsutil behavior query disablelastaccess) -join ' ') } catch { 'policy query failed: ' + $_.Exception.Message }
  $p = Join-Path $lab 'access.bin'
  [IO.File]::WriteAllBytes($p, [byte[]]::new(200000))
  [IO.File]::SetLastAccessTimeUtc($p, $oldW)
  'before reading the file : accessed=' + [IO.File]::GetLastAccessTimeUtc($p).ToString('yyyy-MM-dd HH:mm:ss')
  $null = [IO.File]::ReadAllBytes($p)
  'after reading the file  : accessed=' + [IO.File]::GetLastAccessTimeUtc($p).ToString('yyyy-MM-dd HH:mm:ss')
} finally {
  Get-ChildItem -LiteralPath $lab -Force -Recurse -ErrorAction SilentlyContinue | ForEach-Object { try { $_.Attributes = 'Normal' } catch {} }
  Remove-Item -LiteralPath $lab -Recurse -Force -ErrorAction SilentlyContinue
  ''
  'lab folder removed'
}
