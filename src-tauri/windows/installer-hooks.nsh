; MetaForge's additions to the NSIS installer Tauri generates (bundle.windows.nsis.installerHooks in
; tauri.conf.json). Tauri includes this file near the top of its installer script and inserts the macros
; into its sections.
;
; ADR-023: uninstalling MetaForge deletes its data folder, %LOCALAPPDATA%\org.metaforge.desktop, without
; asking. The folder holds WebView2's profile, the private folder MetaForge works in and its crash journal:
; nothing of the person's own, but after a crash it can still hold private copies of the files MetaForge
; worked on, or their paths in the journal.

; The uninstaller's confirmation page says so (the text is in English.nsh). Tauri's "Delete the
; application data" box stays on that page; English.nsh names what it still does.
!define MUI_UNCONFIRMPAGE_TEXT_TOP "$(metaforgeUninstallConfirm)"

!macro NSIS_HOOK_PREUNINSTALL
  ; ADR-022: before the folder goes, MetaForge deletes the staged copies a crash left beside documents,
  ; which the crash journal in that folder names. The program is still installed at this point; it sweeps
  ; the journal as a start does and exits without a window.
  ${If} $UpdateMode <> 1
  ${AndIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --sweep-journal'
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Every uninstall deletes the folder, also the one MetaForge's installer runs before installing another
  ; version over this one; only an update (/UPDATE, which MetaForge does not use) keeps it.
  ${If} $UpdateMode <> 1
  ${AndIf} "$LOCALAPPDATA" != ""
    SetShellVarContext current
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
    ; WebView2's processes can hold a file for a moment after MetaForge closes.
    ${If} ${FileExists} "$LOCALAPPDATA\${BUNDLEID}\*.*"
      Sleep 2000
      RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
    ${EndIf}
  ${EndIf}
!macroend
