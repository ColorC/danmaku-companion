; 弹幕伴玩 NSIS 安装包（当前用户安装，不需要管理员权限）
; 由 installer/build_installers.py 传入：
;   /DVERSION=0.1.0  /DSTAGE=<暂存目录>  /DOUTFILE=<输出 exe 路径>
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "WinMessages.nsh"

!define APPNAME "弹幕伴玩"
!define APPID "danmaku-companion"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPID}"

Name "${APPNAME} ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${APPID}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APPNAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APPNAME} 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "MIT OR Apache-2.0"

!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_TEXT "已安装到 $INSTDIR。$\r$\n$\r$\n新开一个终端窗口即可使用 dmc（例如 dmc --help、dmc web-sync）。$\r$\n浏览器扩展在安装目录的 browser-ext 文件夹，按 README 在 Edge/Chrome 里加载。"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

Var PS

Function .onInit
  StrCpy $PS "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
FunctionEnd

Function un.onInit
  StrCpy $PS "$SYSDIR\WindowsPowerShell\v1.0\powershell.exe"
FunctionEnd

Section "install"
  SetOutPath "$INSTDIR"
  File /r "${STAGE}\*.*"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; PATH 很长时 NSIS 自带字符串会截断（上限 1024），所以交给 PowerShell 原样读写
  nsExec::ExecToLog '"$PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path-env.ps1" -Add -Dir "$INSTDIR\bin"'
  Pop $0
  ${If} $0 != 0
    DetailPrint "加入 PATH 失败（返回 $0），可手动把 $INSTDIR\bin 加进用户 PATH"
  ${EndIf}
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "danmaku-companion contributors"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\bin\dmc.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "uninstall"
  nsExec::ExecToLog '"$PS" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\installer\path-env.ps1" -Remove -Dir "$INSTDIR\bin"'
  Pop $0
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=5000
  DeleteRegKey HKCU "${UNINST_KEY}"
  ; 只删自己装的东西，逐个子目录删，防止安装目录被选成别的大目录时误删。
  ; 用户数据（%LOCALAPPDATA%\danmaku-companion 下的源和内容包）不动。
  !include "${STAGE_LIST}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /r "$INSTDIR\models"
  RMDir "$INSTDIR"
SectionEnd
