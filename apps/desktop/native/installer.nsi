; Makes the setup for this user only, without administrator rights. Run by scripts/check.ps1, which passes VERSION.
Unicode true
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetCompressorDictSize 64
!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh
!include x64.nsh

!define ROOT "..\..\.."
!define APP "netforge-desktop.exe"
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\NetForge"

Name "NetForge"
OutFile "${ROOT}\target\release\NetForge_${VERSION}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\NetForge"
InstallDirRegKey HKCU "Software\NetForge\NetForge" ""
VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "NetForge"
VIAddVersionKey FileDescription "NetForge setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey LegalCopyright "NetForge"

!define MUI_ICON "assets\icon.ico"
!define MUI_UNICON "assets\icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Create a shortcut on the desktop"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; Windows lets nobody write to a program that runs.
!macro WAIT_UNTIL_CLOSED
  StrCpy $1 0
  ${If} ${FileExists} "$INSTDIR\${APP}"
    ${Do}
      ClearErrors
      FileOpen $0 "$INSTDIR\${APP}" a
      ${IfNot} ${Errors}
        FileClose $0
        ${ExitDo}
      ${EndIf}
      ; An update starts while NetForge still closes.
      ${If} ${Silent}
      ${AndIf} $1 < 60
        IntOp $1 $1 + 1
        Sleep 500
        ${Continue}
      ${EndIf}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "NetForge is open. Close it, then choose Retry. Downloads go on later where they stopped." /SD IDCANCEL IDRETRY +3
      SetErrorLevel 5
      Abort
    ${Loop}
  ${EndIf}
!macroend

; A browser may still run the old one. Windows lets it be renamed, and the next setup deletes it.
!macro REPLACE name
  Delete "$INSTDIR\${name}.old"
  Rename "$INSTDIR\${name}" "$INSTDIR\${name}.old"
  File "${ROOT}\target\release\${name}"
  Delete "$INSTDIR\${name}.old"
!macroend

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "NetForge needs a 64-bit Windows." /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Function DesktopShortcut
  CreateShortcut "$DESKTOP\NetForge.lnk" "$INSTDIR\${APP}"
FunctionEnd

Section
  !insertmacro WAIT_UNTIL_CLOSED
  SetOutPath $INSTDIR
  ClearErrors
  File "${ROOT}\target\release\${APP}"
  !insertmacro REPLACE netforge-host.exe
  !insertmacro REPLACE netforge-router.exe
  SetOutPath $INSTDIR\tools
  File "${ROOT}\tools\7z.dll"
  File "${ROOT}\tools\7z.exe"
  File "${ROOT}\tools\7zip-license.txt"
  File "${ROOT}\tools\aria2-license.txt"
  File "${ROOT}\tools\aria2c.exe"
  File "${ROOT}\tools\ffmpeg-license.txt"
  File "${ROOT}\tools\ffmpeg.exe"
  File "${ROOT}\tools\ffprobe.exe"
  File "${ROOT}\tools\yt-dlp.exe"
  SetOutPath $INSTDIR\extension
  File "${ROOT}\extension\background.js"
  File "${ROOT}\extension\link.js"
  File "${ROOT}\extension\magnet.js"
  File "${ROOT}\extension\manifest.json"
  File "${ROOT}\extension\options.html"
  File "${ROOT}\extension\options.js"
  File "${ROOT}\extension\popup.html"
  File "${ROOT}\extension\popup.js"
  File "${ROOT}\extension\rules.js"
  File "${ROOT}\extension\style.css"
  SetOutPath $INSTDIR\extension\icons
  File "${ROOT}\extension\icons\128.png"
  File "${ROOT}\extension\icons\16.png"
  File "${ROOT}\extension\icons\48.png"
  SetOutPath $INSTDIR
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\NetForge.lnk" "$INSTDIR\${APP}"

  ; The cache of the web view that earlier versions used.
  RMDir /r "$LOCALAPPDATA\app.netforge.desktop\EBWebView"

  WriteRegStr HKCU "Software\NetForge\NetForge" "" $INSTDIR
  WriteRegStr HKCU "${UNKEY}" "DisplayName" "NetForge"
  WriteRegStr HKCU "${UNKEY}" "DisplayIcon" '"$INSTDIR\${APP}"'
  WriteRegStr HKCU "${UNKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNKEY}" "Publisher" "NetForge"
  WriteRegStr HKCU "${UNKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKCU "${UNKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNKEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNKEY}" "EstimatedSize" $0

  ; "Update now" in NetForge opens it again.
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/REOPEN" $1
  ${IfNot} ${Errors}
    Exec '"$INSTDIR\${APP}"'
  ${EndIf}
SectionEnd

Section Uninstall
  !insertmacro WAIT_UNTIL_CLOSED
  ; Browsers forget NetForge.
  nsExec::Exec '"$INSTDIR\netforge-host.exe" uninstall'
  Pop $0
  SetRegView 64
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\netforge-router" "ImagePath"
  ${If} $0 != ""
    MessageBox MB_YESNO|MB_ICONQUESTION "Remove App Routing too?$\r$\n$\r$\nIts service gives programs the connection you chose. Windows asks for administrator rights, and then your normal network settings are back." /SD IDNO IDNO keep_service
    ExecShellWait "runas" "$INSTDIR\netforge-router.exe" "uninstall" SW_HIDE
    keep_service:
  ${EndIf}
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Delete NetForge's download list and settings too? The downloaded files stay." /SD IDNO IDNO keep_data
  RMDir /r "$LOCALAPPDATA\app.netforge.desktop"
  keep_data:
  ; Only what the setup put there, in case the folder holds something else.
  Delete "$INSTDIR\${APP}"
  Delete "$INSTDIR\netforge-host.exe"
  Delete "$INSTDIR\netforge-host.exe.old"
  Delete "$INSTDIR\netforge-router.exe"
  Delete "$INSTDIR\netforge-router.exe.old"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$INSTDIR\tools\7z.dll"
  Delete "$INSTDIR\tools\7z.exe"
  Delete "$INSTDIR\tools\7zip-license.txt"
  Delete "$INSTDIR\tools\aria2-license.txt"
  Delete "$INSTDIR\tools\aria2c.exe"
  Delete "$INSTDIR\tools\ffmpeg-license.txt"
  Delete "$INSTDIR\tools\ffmpeg.exe"
  Delete "$INSTDIR\tools\ffprobe.exe"
  Delete "$INSTDIR\tools\yt-dlp.exe"
  Delete "$INSTDIR\extension\background.js"
  Delete "$INSTDIR\extension\link.js"
  Delete "$INSTDIR\extension\magnet.js"
  Delete "$INSTDIR\extension\manifest.json"
  Delete "$INSTDIR\extension\options.html"
  Delete "$INSTDIR\extension\options.js"
  Delete "$INSTDIR\extension\popup.html"
  Delete "$INSTDIR\extension\popup.js"
  Delete "$INSTDIR\extension\rules.js"
  Delete "$INSTDIR\extension\style.css"
  Delete "$INSTDIR\extension\icons\128.png"
  Delete "$INSTDIR\extension\icons\16.png"
  Delete "$INSTDIR\extension\icons\48.png"
  RMDir "$INSTDIR\extension\icons"
  RMDir "$INSTDIR\extension"
  RMDir "$INSTDIR\tools"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\NetForge.lnk"
  Delete "$DESKTOP\NetForge.lnk"
  DeleteRegKey HKCU "${UNKEY}"
  DeleteRegKey HKCU "Software\NetForge\NetForge"
  DeleteRegKey /ifempty HKCU "Software\NetForge"
SectionEnd
