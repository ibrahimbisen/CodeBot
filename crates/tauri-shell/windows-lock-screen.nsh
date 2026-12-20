!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIf} ${FileExists} "$PROGRAMFILES64\CodeBot Lock Screen\codebot-lock-screen-service.exe"
    ExecShellWait "runas" "$PROGRAMFILES64\CodeBot Lock Screen\codebot-lock-screen-service.exe" "remove" SW_HIDE
    ${If} ${FileExists} "$PROGRAMFILES64\CodeBot Lock Screen\allowed.json"
      MessageBox MB_OK|MB_ICONEXCLAMATION "The lock screen part of CodeBot is still on this PC, because Windows did not get an administrator approval. To remove it later, open a terminal as administrator and run:$\r$\n$\r$\n$\"$PROGRAMFILES64\CodeBot Lock Screen\codebot-lock-screen-service.exe$\" remove" /SD IDOK
    ${EndIf}
  ${EndIf}
!macroend
