; Extra steps for the MakingRest installer, run by the Tauri NSIS template.
;
; The CLI is installed to $INSTDIR\bin, and that folder is added to the user's PATH so
; `makingrest` works in any new terminal. The uninstaller takes it out again. The PATH edit
; is done by installer\path.ps1, which keeps the other entries and their %VARIABLES% as
; they are.

!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "Adding $INSTDIR\bin to your PATH"
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Add -Dir "$INSTDIR\bin"'
  Pop $0
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "Removing $INSTDIR\bin from your PATH"
  nsExec::ExecToLog 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Remove -Dir "$INSTDIR\bin"'
  Pop $0
!macroend
