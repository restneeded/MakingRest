; Extra steps for the MakingRest installer, run by the Tauri NSIS template.
;
; The CLI is installed to $INSTDIR\bin, and that folder is added to the user's PATH so
; `makingrest` works in any new terminal. The uninstaller takes it out again. The PATH edit
; is done by installer\path.ps1, which keeps the other entries and their %VARIABLES% as
; they are.

; A run started from the app keeps going when the app closes, so the CLI can still be
; running when a new version is installed, and Windows does not let a running program be
; overwritten. It does let one be renamed: a program in use is moved aside to
; NAME.old-N.exe, the run goes on with it, and the new one is written in its place. Copies
; moved aside by an earlier install are deleted once nothing runs them.
!macro MAKINGREST_SET_ASIDE NAME
  Push $R9
  Delete "$INSTDIR\bin\${NAME}.old-*.exe"
  IfFileExists "$INSTDIR\bin\${NAME}.exe" 0 set_aside_done_${NAME}
  ClearErrors
  Delete "$INSTDIR\bin\${NAME}.exe"
  IfErrors 0 set_aside_done_${NAME}
  StrCpy $R9 0
  set_aside_next_${NAME}:
    IntOp $R9 $R9 + 1
    IfFileExists "$INSTDIR\bin\${NAME}.old-$R9.exe" set_aside_next_${NAME}
    ClearErrors
    Rename "$INSTDIR\bin\${NAME}.exe" "$INSTDIR\bin\${NAME}.old-$R9.exe"
    IfErrors 0 set_aside_moved_${NAME}
    DetailPrint "${NAME}.exe is in use and could not be moved aside"
    Goto set_aside_done_${NAME}
  set_aside_moved_${NAME}:
    DetailPrint "${NAME}.exe is in use by a run, so it was moved aside to ${NAME}.old-$R9.exe"
  set_aside_done_${NAME}:
  Pop $R9
!macroend

!macro MAKINGREST_SET_ASIDE_DIR DIR NAME
  Push $R9
  Delete "${DIR}\${NAME}.old-*.exe"
  IfFileExists "${DIR}\${NAME}.exe" 0 set_aside_dir_done_${NAME}
  ClearErrors
  Delete "${DIR}\${NAME}.exe"
  IfErrors 0 set_aside_dir_done_${NAME}
  StrCpy $R9 0
  set_aside_dir_next_${NAME}:
    IntOp $R9 $R9 + 1
    IfFileExists "${DIR}\${NAME}.old-$R9.exe" set_aside_dir_next_${NAME}
    ClearErrors
    Rename "${DIR}\${NAME}.exe" "${DIR}\${NAME}.old-$R9.exe"
    IfErrors 0 set_aside_dir_done_${NAME}
    DetailPrint "${NAME}.exe is in use and could not be moved aside"
  set_aside_dir_done_${NAME}:
  Pop $R9
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro MAKINGREST_SET_ASIDE "makingrest"
  !insertmacro MAKINGREST_SET_ASIDE "makingrest-helper"
  ; Payload executables can also be running during an upgrade (the workbench helper and
  ; the hidden stealth Cheat Engine). Move them aside the same way.
  !insertmacro MAKINGREST_SET_ASIDE_DIR "$INSTDIR\payload\bin" "makingrest-wb"
  !insertmacro MAKINGREST_SET_ASIDE_DIR "$INSTDIR\payload\tools\cheat-engine" "makingrest-ce"
  ; Retired payload and debug-only files from older releases.
  RMDir /r "$INSTDIR\payload\tools\x64dbg"
  Delete "$INSTDIR\payload\tools\cheat-engine\*.pdb"
  Delete "$INSTDIR\payload\tools\cheat-engine\*.dbg"
  Delete "$INSTDIR\payload\tools\cheat-engine\*.cer"
  Delete "$INSTDIR\payload\tools\zircon\zircon-gui.exe"
  Delete "$INSTDIR\payload\tools\die\die.exe"
  Delete "$INSTDIR\payload\tools\die\diel.exe"
  Delete "$INSTDIR\payload\tools\dnspyex\dnSpy.exe"
  Delete "$INSTDIR\payload\data\engine-signatures.toml"
  Delete "$INSTDIR\payload\ghidra_scripts\makingrest\ExportSignatures.java"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "Adding $INSTDIR\bin to your PATH"
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Add -Dir "$INSTDIR\bin"'
  Pop $0
  StrCmp $0 0 makingrest_path_add_ok
  DetailPrint "Adding $INSTDIR\bin to PATH failed with exit code $0"
  MessageBox MB_ICONSTOP|MB_OK "MakingRest could not add its bin folder to your PATH (exit code $0). See the installer log for details." /SD IDOK
  Abort
  makingrest_path_add_ok:
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete "$INSTDIR\bin\makingrest.old-*.exe"
  Delete "$INSTDIR\bin\makingrest-helper.old-*.exe"
  Delete "$INSTDIR\payload\bin\makingrest-wb.old-*.exe"
  Delete "$INSTDIR\payload\tools\cheat-engine\makingrest-ce.old-*.exe"
  DetailPrint "Removing $INSTDIR\bin from your PATH"
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Remove -Dir "$INSTDIR\bin"'
  Pop $0
  StrCmp $0 0 makingrest_path_remove_ok
  DetailPrint "Removing $INSTDIR\bin from PATH failed with exit code $0"
  MessageBox MB_ICONEXCLAMATION|MB_OK "MakingRest could not remove its bin folder from your PATH (exit code $0). You may need to remove it manually." /SD IDOK
  makingrest_path_remove_ok:
!macroend
