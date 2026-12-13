; This is the current-user installer for the Rust executable. Its install
; root, uninstall key, URI and /relaunch switch match the Wails installer so
; that existing installations can consume the first native Rust release.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"

!ifndef PRODUCT_VERSION
!define PRODUCT_VERSION "1.0.0"
!endif
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\splitdnssplitdns"
!define PROTOCOL_KEY "Software\Classes\splitdns"
!define EDGE_CLIENT "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

Name "splitdns"
OutFile "${OUT_EXE}"
InstallDir "$LOCALAPPDATA\CZL\splitdns"
VIProductVersion "${PRODUCT_VERSION}.0"
VIAddVersionKey "CompanyName" "CZL"
VIAddVersionKey "LegalCopyright" "CZL"
VIAddVersionKey "FileDescription" "splitdns Installer"
VIAddVersionKey "FileVersion" "${PRODUCT_VERSION}"
VIAddVersionKey "ProductName" "splitdns"
!define MUI_ICON "..\..\src-tauri\icons\icon.ico"
!define MUI_UNICON "..\..\src-tauri\icons\icon.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
    SetShellVarContext current
    SetRegView 64
    ${IfNot} ${RunningX64}
        Abort "This installer requires a 64-bit version of Windows."
    ${EndIf}
    ReadRegStr $0 HKLM "${UNINST_KEY}" "UninstallString"
    ${If} $0 != ""
        MessageBox MB_YESNO|MB_ICONQUESTION "An older splitdns is installed under Program Files. Run its uninstaller now? Your data is kept either way." /SD IDNO IDNO skipLegacy
        ExecWait $0
    skipLegacy:
    ${EndIf}
FunctionEnd

Function EnsureWebView
    SetRegView 32
    ReadRegStr $0 HKLM "${EDGE_CLIENT}" "pv"
    ${If} $0 == ""
        ReadRegStr $0 HKCU "${EDGE_CLIENT}" "pv"
    ${EndIf}
    SetRegView 64
    ${If} $0 != ""
        Return
    ${EndIf}
    InitPluginsDir
    SetOutPath "$PLUGINSDIR"
    File /oname=MicrosoftEdgeWebview2Setup.exe "${WEBVIEW_SETUP}"
    ClearErrors
    ExecWait '"$PLUGINSDIR\MicrosoftEdgeWebview2Setup.exe" /silent /install' $0
    ${If} ${Errors}
    ${OrIf} $0 != 0
        Abort "Microsoft Edge WebView2 could not be installed."
    ${EndIf}
FunctionEnd

Section "Install"
    Call EnsureWebView
    SetOutPath "$INSTDIR"
    ClearErrors
    File /oname=splitdns.exe.new "${APP_EXE}"
    ${If} ${Errors}
        Abort "The new executable could not be written."
    ${EndIf}
    ; Stage the replacement before touching the old executable. Never remove data\.
    ; Windows lets a running exe be renamed, so a successful Rename does not prove that the
    ; app has quit. Opening the image for writing fails until the process is gone. Without
    ; this wait /relaunch can hit the old instance lock and the new version exits at once.
    StrCpy $1 0
    waitOld:
        IfFileExists "$INSTDIR\splitdns.exe" 0 commit
        ClearErrors
        FileOpen $2 "$INSTDIR\splitdns.exe" a
        IfErrors retryOld
        FileClose $2
        Delete "$INSTDIR\splitdns.exe.install-old"
        Rename "$INSTDIR\splitdns.exe" "$INSTDIR\splitdns.exe.install-old"
        IfErrors 0 commit
    retryOld:
        IntOp $1 $1 + 1
        IntCmp $1 40 busy 0 busy
        Sleep 500
        Goto waitOld
    busy:
        Delete "$INSTDIR\splitdns.exe.new"
        Abort "splitdns is still running. Close the application and try again."
    commit:
        ClearErrors
        Rename "$INSTDIR\splitdns.exe.new" "$INSTDIR\splitdns.exe"
        IfErrors rollback ready
    rollback:
        Rename "$INSTDIR\splitdns.exe.install-old" "$INSTDIR\splitdns.exe"
        Abort "Could not activate the new executable."
    ready:
        Delete "$INSTDIR\splitdns.exe.install-old"
    CreateShortcut "$SMPROGRAMS\splitdns.lnk" "$INSTDIR\splitdns.exe"
    CreateShortcut "$DESKTOP\splitdns.lnk" "$INSTDIR\splitdns.exe"
    WriteRegStr HKCU "${PROTOCOL_KEY}" "" "URL:splitdns Protocol"
    WriteRegStr HKCU "${PROTOCOL_KEY}" "URL Protocol" ""
    WriteRegStr HKCU "${PROTOCOL_KEY}\shell\open\command" "" '"$INSTDIR\splitdns.exe" "%1"'
    WriteUninstaller "$INSTDIR\uninstall.exe"
    WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "CZL"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "splitdns"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
    WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\splitdns.exe"
    WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    IntFmt $0 "0x%08X" $0
    WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Function .onInstSuccess
    ${GetParameters} $R0
    ClearErrors
    ${GetOptions} $R0 "/relaunch" $R1
    IfErrors +2
    Exec '"$INSTDIR\splitdns.exe"'
FunctionEnd

Section "Uninstall"
    SetShellVarContext current
    SetRegView 64
    Delete "$INSTDIR\splitdns.exe"
    Delete "$INSTDIR\splitdns.exe.install-old"
    RMDir /r "$INSTDIR\cache"
    RMDir /r "$INSTDIR\logs"
    RMDir /r "$INSTDIR\updates"
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "Also delete splitdns data (domains, credentials, login)? Choose No to keep it." /SD IDNO IDNO keepData
        RMDir /r "$INSTDIR\data"
    keepData:
    Delete "$SMPROGRAMS\splitdns.lnk"
    Delete "$DESKTOP\splitdns.lnk"
    ReadRegStr $0 HKCU "${PROTOCOL_KEY}\shell\open\command" ""
    ${If} $0 == '"$INSTDIR\splitdns.exe" "%1"'
        DeleteRegKey HKCU "${PROTOCOL_KEY}"
    ${EndIf}
    Delete "$INSTDIR\uninstall.exe"
    DeleteRegKey HKCU "${UNINST_KEY}"
    RMDir "$INSTDIR"
    RMDir "$LOCALAPPDATA\CZL"
SectionEnd
