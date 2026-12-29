; Extra steps for the MakingRest installer, run by the Tauri NSIS template.
;
; The CLI is installed to $INSTDIR\bin, and that folder is added to the user's PATH so
; `makingrest` works in any new terminal. The uninstaller takes it out again. The PATH edit
; is done by installer\path.ps1, which keeps the other entries and their %VARIABLES% as
; they are.
;
; The app updates itself with `/S /UPDATE /R /LOG="<file>"`: nothing is shown, and the file gets
; what a window would have shown. Its lines are read by crates/makingrest-app/src/updater.rs:
;   installing <version>   the first one: the installer runs, and the app can close. An error
;                          comes first instead when nothing was touched and the app stays open
;   warning: <text>        something is not right, but the new version is installed
;   error: <text>          the last one, when the install stopped
;   done                   the last one, when it did not
; It stays open for as long as the install goes on, so one that is not open and has no last
; line is of an install that was cut off.
Var UpdateLog     ; the open file, empty when the app did not start this
Var UpdateApp     ; the app's program
Var UpdateProblem ; what is wrong when the install stops from here on

!macro MAKINGREST_SAY TEXT
  DetailPrint "${TEXT}"
  StrCmp $UpdateLog "" +2
  FileWriteUTF16LE $UpdateLog "${TEXT}$\r$\n"
!macroend

!macro MAKINGREST_OPEN_LOG
  StrCpy $UpdateLog ""
  Push $R8
  Push $R9
  ${GetOptions} $CMDLINE "/LOG=" $R9
  ${IfNot} ${Errors}
    StrCpy $UpdateApp "$INSTDIR\${MAINBINARYNAME}.exe"
    ClearErrors
    FileOpen $UpdateLog "$R9" w
    ${If} ${Errors}
      ; The app is still open. It sees that this ended, and says so.
      StrCpy $UpdateLog ""
      Abort
    ${EndIf}
    ; Room for the new files twice: they are also unpacked to TEMP, and a run can keep the
    ; older payload. Running out halfway would leave no working app.
    IntOp $R8 ${ESTIMATEDSIZE} / 512
    ${GetRoot} "$INSTDIR" $R9
    ClearErrors
    ${DriveSpace} "$R9\" "/D=F /S=M" $R9
    ${IfNot} ${Errors}
    ${AndIf} $R9 < $R8
      FileWriteUTF16LE /BOM $UpdateLog "error: The update needs $R8 MB of free disk space, and there are $R9 MB. Free some space and install it again.$\r$\n"
      FileClose $UpdateLog
      StrCpy $UpdateLog ""
      Abort
    ${EndIf}
    FileWriteUTF16LE /BOM $UpdateLog "installing ${VERSION}$\r$\n"
  ${EndIf}
  ClearErrors
  Pop $R9
  Pop $R8
!macroend

; Waits up to 10 seconds until the app's program can be written, which it cannot while it runs.
; The error flag is set when it still cannot.
!macro MAKINGREST_WAIT_FOR_APP
  Push $R8
  Push $R9
  StrCpy $R9 0
  ${Do}
    ClearErrors
    ${IfNot} ${FileExists} "$UpdateApp"
      ${ExitDo}
    ${EndIf}
    FileOpen $R8 "$UpdateApp" a
    ${IfNot} ${Errors}
      FileClose $R8
      ${ExitDo}
    ${EndIf}
    Sleep 250
    IntOp $R9 $R9 + 1
  ${LoopUntil} $R9 >= 40
  Pop $R9
  Pop $R8
!macroend

; A silent install that stops says nothing and opens nothing. An update leaves the reason in the
; log and opens the app again, which shows it.
Function .onInstFailed
  ${If} $UpdateLog != ""
    !insertmacro MAKINGREST_SAY "error: $UpdateProblem"
    FileClose $UpdateLog
    StrCpy $UpdateLog ""
    ${If} ${FileExists} "$UpdateApp"
      nsis_tauri_utils::RunAsUser "$UpdateApp" ""
    ${EndIf}
  ${EndIf}
FunctionEnd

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
    !insertmacro MAKINGREST_SAY "${NAME}.exe is in use and could not be moved aside"
    ; Nobody can be asked to try again, so an update stops while the payload is still there.
    StrCmp $UpdateLog "" set_aside_done_${NAME}
    StrCpy $UpdateProblem "$INSTDIR\bin\${NAME}.exe is in use and could not be replaced. Stop the runs that are going on and install the update again."
    Abort
  set_aside_moved_${NAME}:
    !insertmacro MAKINGREST_SAY "${NAME}.exe is in use by a run, so it was moved aside to ${NAME}.old-$R9.exe"
  set_aside_done_${NAME}:
  Pop $R9
!macroend

; Deletes the payloads moved aside by an earlier install, but for what still runs in them.
; UN is "un" in the uninstaller, as labels of the two must differ.
!macro MAKINGREST_DELETE_OLD_PAYLOADS UN
  Push $R8
  Push $R9
  FindFirst $R8 $R9 "$INSTDIR\payload.old-*"
  ${UN}old_payloads_next:
    StrCmp $R9 "" ${UN}old_payloads_done
    RMDir /r "$INSTDIR\$R9"
    FindNext $R8 $R9
    Goto ${UN}old_payloads_next
  ${UN}old_payloads_done:
  FindClose $R8
  Pop $R9
  Pop $R8
!macroend

; Moves every file under the folder on the stack to $INSTDIR\payload.old-$R9, with a number from
; $R5 before its name as two folders can have the same one. A file that cannot be moved stays, and
; writing the new one then stops the install.
Function MakingRestMoveOut
  Exch $R7
  Push $R6
  Push $R8
  FindFirst $R8 $R6 "$R7\*.*"
  ${DoWhile} $R6 != ""
    ${If} $R6 != "."
    ${AndIf} $R6 != ".."
      ${If} ${FileExists} "$R7\$R6\*.*"
        Push "$R7\$R6"
        Call MakingRestMoveOut
      ${Else}
        IntOp $R5 $R5 + 1
        Rename "$R7\$R6" "$INSTDIR\payload.old-$R9\$R5-$R6"
      ${EndIf}
    ${EndIf}
    FindNext $R8 $R6
  ${Loop}
  FindClose $R8
  Pop $R8
  Pop $R6
  Pop $R7
FunctionEnd

; Takes the whole older payload away before the new one is written. An update does not run the
; older uninstaller, and a file that only the older payload has would make its tool differ from
; the manifest, which MakingRest then refuses to run. All of the payload comes from the
; installer: settings, runs and memory are beside it.
;
; A folder can be moved while programs in it run, so a run goes on with the older ones. It can
; not while another program has one of its files open. Then all that can be is deleted, and the
; programs that run, with the libraries they loaded, are moved out one by one. A virus scanner has
; a file open for a moment only, and an update cannot ask to try again, so it first waits up to 5
; seconds.
!macro MAKINGREST_CLEAR_PAYLOAD
  Push $R8
  Push $R9
  !insertmacro MAKINGREST_DELETE_OLD_PAYLOADS ""
  IfFileExists "$INSTDIR\payload\manifest.json" 0 clear_payload_done
  !insertmacro MAKINGREST_SAY "Removing the older payload"
  StrCpy $R9 0
  clear_payload_next:
    IntOp $R9 $R9 + 1
    IfFileExists "$INSTDIR\payload.old-$R9\*.*" clear_payload_next
  StrCpy $R8 0
  clear_payload_try:
    ClearErrors
    Rename "$INSTDIR\payload" "$INSTDIR\payload.old-$R9"
    IfErrors 0 clear_payload_moved
    StrCmp $UpdateLog "" clear_payload_open
    IntOp $R8 $R8 + 1
    Sleep 250
    IntCmp $R8 20 0 clear_payload_try
  clear_payload_open:
    !insertmacro MAKINGREST_SAY "A program has a file of the older payload open, so its files are removed one by one"
    RMDir /r "$INSTDIR\payload"
    CreateDirectory "$INSTDIR\payload.old-$R9"
    Push $R5
    StrCpy $R5 0
    Push "$INSTDIR\payload"
    Call MakingRestMoveOut
    Pop $R5
    ; The folders that are empty now.
    RMDir /r "$INSTDIR\payload"
  clear_payload_moved:
  RMDir /r "$INSTDIR\payload.old-$R9"
  clear_payload_done:
  ClearErrors
  Pop $R9
  Pop $R8
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro MAKINGREST_OPEN_LOG
  StrCpy $UpdateProblem "MakingRest could not be closed. Close every MakingRest window, also one that runs as administrator, and install the update again."
  ${If} $UpdateLog != ""
    ; The app closes by itself once it sees the log. It is only closed from here if it does not.
    !insertmacro MAKINGREST_SAY "Waiting for MakingRest to close"
    !insertmacro MAKINGREST_WAIT_FOR_APP
  ${EndIf}
  ; The template checks this too, but only after this hook. An install that stops there must
  ; not have removed anything yet.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  ${If} $UpdateLog != ""
    !insertmacro MAKINGREST_WAIT_FOR_APP
    ${If} ${Errors}
      StrCpy $UpdateProblem "$UpdateApp could not be replaced. Close the program that has it open and install the update again."
      Abort
    ${EndIf}
  ${EndIf}
  ; A file that is in use can be tried again, but not skipped: the parts belong together.
  AllowSkipFiles off
  !insertmacro MAKINGREST_SET_ASIDE "makingrest"
  !insertmacro MAKINGREST_SET_ASIDE "makingrest-helper"
  !insertmacro MAKINGREST_CLEAR_PAYLOAD
  StrCpy $UpdateProblem "Not all of the new files could be written, so MakingRest is not complete. Make sure that the disk has 3 GB free and that no other program has a file in $INSTDIR open, and install the update again."
  !insertmacro MAKINGREST_SAY "Writing the new files"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Tauri leaves shortcuts alone in update mode. That also leaves them pointing at an older
  ; installation when this update runs from another folder. Recreate only shortcuts that exist,
  ; so Windows Search and the desktop open the copy that was just updated.
  ${If} $UpdateLog != ""
    IfFileExists "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk" 0 makingrest_start_menu_shortcut_updated
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    makingrest_start_menu_shortcut_updated:
    IfFileExists "$DESKTOP\${PRODUCTNAME}.lnk" 0 makingrest_desktop_shortcut_updated
    CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    makingrest_desktop_shortcut_updated:
  ${EndIf}
  !insertmacro MAKINGREST_SAY "Adding $INSTDIR\bin to your PATH"
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Add -Dir "$INSTDIR\bin"'
  Pop $0
  Pop $1
  ${If} $0 != "0"
    !insertmacro MAKINGREST_SAY "path.ps1: $1"
    !insertmacro MAKINGREST_SAY "warning: $INSTDIR\bin could not be added to your PATH (exit code $0), so makingrest may not be found in a terminal."
    ; All of the new version is there, so an update goes on and the app tells about it.
    ${If} $UpdateLog == ""
      MessageBox MB_ICONSTOP|MB_OK "MakingRest could not add its bin folder to your PATH (exit code $0). See the installer log for details." /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
  ${If} $UpdateLog != ""
    !insertmacro MAKINGREST_SAY "done"
    FileClose $UpdateLog
    StrCpy $UpdateLog ""
  ${Else}
    ; Installed by hand: an earlier update that failed does not matter any more.
    Delete "$LOCALAPPDATA\${PRODUCTNAME}\cache\updates\install.log"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete "$INSTDIR\bin\makingrest.old-*.exe"
  Delete "$INSTDIR\bin\makingrest-helper.old-*.exe"
  !insertmacro MAKINGREST_DELETE_OLD_PAYLOADS "un"
  DetailPrint "Removing $INSTDIR\bin from your PATH"
  nsExec::ExecToLog '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path.ps1" -Action Remove -Dir "$INSTDIR\bin"'
  Pop $0
  StrCmp $0 0 makingrest_path_remove_ok
  DetailPrint "Removing $INSTDIR\bin from PATH failed with exit code $0"
  MessageBox MB_ICONEXCLAMATION|MB_OK "MakingRest could not remove its bin folder from your PATH (exit code $0). You may need to remove it manually." /SD IDOK
  makingrest_path_remove_ok:
!macroend
