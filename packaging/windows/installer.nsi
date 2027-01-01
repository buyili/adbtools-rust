; ADB Tools 的 NSIS 安装包（唯一的安装版产物，MSI 方案已移除）
;
; 目录结构：程序按 **exe 同级** 找 tools\（见 src\app.rs 的 resolve_tool）：
;
;   %ProgramFiles%\adbtools-rust\bin\
;   ├── adbtools-rust.exe
;   └── tools\
;       ├── platform-tools\   adb.exe / AdbWinApi.dll / AdbWinUsbApi.dll
;       └── scrcpy\           scrcpy.exe / scrcpy-server / SDL2.dll / av*.dll / ...
;
; 由 scripts\pack.ps1 调用，编译期定义全部从命令行传入：
;   /DVERSION=1.0.1        版本号，写进 ARP 与安装包版本资源
;   /DVER4=1.0.1.0         VIProductVersion 要求的四段式
;   /DAPPEXE=<绝对路径>    已编译的 adbtools-rust.exe
;   /DTOOLSDIR=<绝对路径>  仓库的 tools\ 目录
;   /DOUTNAME=<绝对路径>   产物 setup.exe 的完整路径
;   /DICON=<绝对路径>      assets\app.ico
;
; 静默安装：setup.exe /S /D=C:\path（/D 必须是最后一个参数且不带引号）。
;   「加入系统 PATH」组件默认不勾选；静默安装要加 PATH 必须显式给 /ADDPATH：
;   setup.exe /S /ADDPATH /D=C:\path
;   不加就完全不碰系统 PATH，适合 CI 里的装-卸 smoke test。
; 升级时是否替换 tools\（adb / scrcpy）：组件页「保留现有的 adb / scrcpy」勾上就不动它，
;   选择记在 HKLM\Software\adbtools-rust 的 KeepTools，下次升级沿用；静默安装用
;   /KEEPTOOLS 强制保留、/REPLACETOOLS 强制替换（都不给就按上次的选择）。
; 自动更新（程序内 setup 安装版）：setup.exe /S /RESTART
;   /RESTART：安装成功后以普通用户权限重新启动新版 adbtools-rust.exe（交给 explorer.exe 代启，
;   避免从提权安装器直接拉起管理员窗口）。手动向导不带这个开关，仍由完成页勾选是否运行。
; 静默卸载：uninstall.exe /S。

Unicode true

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "Sections.nsh"
!include "x64.nsh"

; 运行时开关（由 .onInit 解析，见下）
Var AddPath
Var Restart

;--------------------------------------------------------------
; 编译期定义（本地直接 makensis 时给出可用的默认值）
;--------------------------------------------------------------
!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef VER4
  !define VER4 "0.0.0.0"
!endif
!ifndef APPEXE
  !define APPEXE "${__FILEDIR__}\..\..\target\release\adbtools-rust.exe"
!endif
!ifndef TOOLSDIR
  !define TOOLSDIR "${__FILEDIR__}\..\..\tools"
!endif
!ifndef OUTNAME
  !define OUTNAME "${__FILEDIR__}\..\..\dist\adbtools-rust-${VERSION}-x64-setup.exe"
!endif
!ifndef ICON
  !define ICON "${__FILEDIR__}\..\..\assets\app.ico"
!endif

!define APPNAME "ADB Tools"
!define APPID "adbtools-rust"
!define PUBLISHER "buyili"
!define HOMEPAGE "https://github.com/buyili/adbtools-rust"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPID}"
!define ENV_KEY "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"

Name "${APPNAME} ${VERSION}"
OutFile "${OUTNAME}"
InstallDir "$PROGRAMFILES64\adbtools-rust"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
SetCompressorDictSize 64
SetDatablockOptimize on
CRCCheck on
BrandingText "${APPNAME} ${VERSION}"
ShowInstDetails show
ShowUninstDetails show

Icon "${ICON}"
UninstallIcon "${ICON}"

VIProductVersion "${VER4}"
VIAddVersionKey "ProductName" "${APPNAME}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VER4}"
VIAddVersionKey "FileDescription" "${APPNAME} Setup"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "LegalCopyright" "Copyright (C) ${PUBLISHER}"
VIAddVersionKey "OriginalFilename" "adbtools-rust-${VERSION}-x64-setup.exe"

;--------------------------------------------------------------
; 界面
;--------------------------------------------------------------
!define MUI_ABORTWARNING
!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\bin\adbtools-rust.exe"
!define MUI_FINISHPAGE_RUN_TEXT "$(FINISH_RUN)"
!define MUI_FINISHPAGE_LINK "$(FINISH_LINK)"
!define MUI_FINISHPAGE_LINK_LOCATION "${HOMEPAGE}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

LangString SEC_MAIN          ${LANG_SIMPCHINESE} "ADB Tools 程序与随包工具"
LangString SEC_MAIN          ${LANG_ENGLISH}     "ADB Tools and bundled tools"
LangString SEC_MAIN_DESC     ${LANG_SIMPCHINESE} "安装 adbtools-rust.exe，以及随包的 adb 与 scrcpy（tools\ 必须与 exe 同级）。"
LangString SEC_MAIN_DESC     ${LANG_ENGLISH}     "Installs adbtools-rust.exe together with the bundled adb and scrcpy (tools\ must sit next to the exe)."
LangString SEC_KEEPTOOLS     ${LANG_SIMPCHINESE} "保留现有的 adb / scrcpy"
LangString SEC_KEEPTOOLS     ${LANG_ENGLISH}     "Keep existing adb / scrcpy"
LangString SEC_KEEPTOOLS_DESC ${LANG_SIMPCHINESE} "只在覆盖安装（升级）时有效：勾上就不替换安装目录下 tools\ 里的文件，保留你手动换过的 adb（platform-tools）或 scrcpy。默认按上次的选择；没勾就是换成安装包自带的版本。注意新版本可能需要新的 scrcpy-server，一直保留旧文件可能让部分功能失效。"
LangString SEC_KEEPTOOLS_DESC ${LANG_ENGLISH}    "Applies to upgrades only: when checked, files under tools\ are left as they are, so an adb (platform-tools) or scrcpy you replaced by hand survives the update. Follows your last choice; unchecked means the bundled versions are written. Note that a new release may need a newer scrcpy-server, so keeping old files can break some features."
LangString SEC_PATH          ${LANG_SIMPCHINESE} "加入系统 PATH"
LangString SEC_PATH          ${LANG_ENGLISH}     "Add to system PATH"
LangString SEC_PATH_DESC     ${LANG_SIMPCHINESE} "把 ADB Tools 的 bin 目录加入系统 PATH，可在任意命令行里直接运行 adbtools-rust。默认不勾选；卸载时会移除该条目（若加过）。"
LangString SEC_PATH_DESC     ${LANG_ENGLISH}     "Adds the bin directory of ADB Tools to the system PATH so adbtools-rust can be started from any shell. Off by default. Removed on uninstall if it was added."

LangString FINISH_RUN        ${LANG_SIMPCHINESE} "运行 ADB Tools"
LangString FINISH_RUN        ${LANG_ENGLISH}     "Run ADB Tools"
LangString FINISH_LINK       ${LANG_SIMPCHINESE} "项目主页"
LangString FINISH_LINK       ${LANG_ENGLISH}     "Project homepage"

LangString MSG_RUNNING       ${LANG_SIMPCHINESE} "ADB Tools 正在运行，安装程序需要先关闭它才能覆盖程序文件。$\r$\n$\r$\n继续将强制结束正在运行的 adbtools-rust.exe（未保存的操作会丢失）。"
LangString MSG_RUNNING       ${LANG_ENGLISH}     "ADB Tools is running. It must be closed before its files can be replaced.$\r$\n$\r$\nContinue to force-close adbtools-rust.exe (unsaved work will be lost)."
LangString MSG_NOT_X64       ${LANG_SIMPCHINESE} "这个安装包只支持 64 位 Windows。"
LangString MSG_NOT_X64       ${LANG_ENGLISH}     "This installer requires 64-bit Windows."
LangString MSG_PATH_LONG     ${LANG_SIMPCHINESE} "系统 PATH 已经很长，为避免截断写坏它，安装程序没有自动修改。请在需要时手动把安装目录下的 bin 加入 PATH。"
LangString MSG_PATH_LONG     ${LANG_ENGLISH}     "The system PATH is already very long. To avoid truncating it, the installer left it untouched. Add the bin directory under the install folder manually if needed."
LangString MSG_PATH_TAIL     ${LANG_SIMPCHINESE} "PATH 里的这个条目不在开头或结尾，安装程序没有自动移除，请手动删除安装目录下的 bin 条目。"
LangString MSG_PATH_TAIL     ${LANG_ENGLISH}     "The PATH entry is not at the beginning or end, so it was left in place. Remove the bin entry under the install folder manually."
LangString MSG_REBOOT        ${LANG_SIMPCHINESE} "部分文件仍被占用（通常是 adb server 还没退出），将在下次重启后删除。"
LangString MSG_REBOOT        ${LANG_ENGLISH}     "Some files are still in use (usually a running adb server) and will be removed after the next restart."

;--------------------------------------------------------------
; 工具函数
;--------------------------------------------------------------

; 程序在跑就关掉它（静默安装时不问）。Windows Installer 靠 Restart Manager 处理这件事，
; NSIS 没有等价机制，只能自己来。
Function StopRunningApp
  nsExec::ExecToStack 'cmd /c tasklist /FI "IMAGENAME eq adbtools-rust.exe" /NH | find /I "adbtools-rust.exe"'
  Pop $0 ; 退出码：0 = 找到
  ${If} $0 == 0
    ${IfNot} ${Silent}
      MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION "$(MSG_RUNNING)" IDOK +2
      Abort
    ${EndIf}
    DetailPrint "结束正在运行的 adbtools-rust.exe"
    nsExec::Exec 'taskkill /F /IM adbtools-rust.exe'
    Pop $0
    Sleep 600
  ${EndIf}
FunctionEnd

; 广播 WM_SETTINGCHANGE，让已经开着的资源管理器/终端重新读环境变量。
; 不广播的话 PATH 要等注销才生效。
Function BroadcastEnvChange
  System::Call 'user32::SendMessageTimeoutW(p 0xffff, i 0x1A, p 0, w "Environment", i 2, i 5000, p 0)'
FunctionEnd

; 把 $INSTDIR\bin 追加到系统 PATH（已在里面就跳过）。
; 只做追加，不做重排；长度超过 1000 字符时放弃修改，宁可不动也不写坏别人的 PATH。
Function AddPathEntry
  ReadRegStr $0 HKLM "${ENV_KEY}" "PATH"
  StrLen $5 $0
  ${If} $5 > 1000
    DetailPrint "系统 PATH 已有 $5 个字符，跳过自动添加"
    ${IfNot} ${Silent}
      MessageBox MB_OK|MB_ICONINFORMATION "$(MSG_PATH_LONG)$\r$\n$\r$\n$INSTDIR\bin"
    ${EndIf}
    Return
  ${EndIf}

  StrCpy $1 "$INSTDIR\bin"
  ; shlwapi::StrStrIW 做大小写不敏感的查找，返回 0 表示没找到
  System::Call 'shlwapi::StrStrIW(w "$0", w "$1") p .r2'
  ${If} $2 != 0
    DetailPrint "PATH 里已有 $1，跳过"
    Return
  ${EndIf}

  ${If} $0 == ""
    StrCpy $3 "$1"
  ${Else}
    StrCpy $3 "$0;$1"
  ${EndIf}
  WriteRegExpandStr HKLM "${ENV_KEY}" "PATH" "$3"
  WriteRegDWORD HKLM "Software\${APPID}" "PathAdded" 1
  DetailPrint "已把 $1 加入系统 PATH"
  Call BroadcastEnvChange
FunctionEnd

; 卸载时移除 PATH 条目。
; 安装时是追加在末尾，所以正常情况命中「结尾」分支；用户后来手工调过顺序就退化为提示。
Function un.RemovePathEntry
  ReadRegDWORD $9 HKLM "Software\${APPID}" "PathAdded"
  ${If} $9 != 1
    Return
  ${EndIf}

  ReadRegStr $0 HKLM "${ENV_KEY}" "PATH"
  StrCpy $1 "$INSTDIR\bin"
  StrLen $2 $1
  StrLen $3 $0
  ${If} $0 == ""
    Return
  ${EndIf}

  ${If} $0 == $1
    ; 整个 PATH 就只有这一条
    WriteRegExpandStr HKLM "${ENV_KEY}" "PATH" ""
    DetailPrint "已从 PATH 移除 $1"
    Call un.BroadcastEnvChange
    Return
  ${EndIf}

  ; 结尾：PATH 以 ";$INSTDIR\bin" 收尾
  ${If} $3 > $2
    IntOp $4 $3 - $2
    StrCpy $5 $0 $2 -$2
    ${If} $5 == $1
      IntOp $6 $4 - 1
      StrCpy $7 $0 $6
      StrCpy $8 $7 1 -1
      ${If} $8 == ";"
        IntOp $6 $6 - 1
        StrCpy $7 $0 $6
      ${EndIf}
      WriteRegExpandStr HKLM "${ENV_KEY}" "PATH" "$7"
      DetailPrint "已从 PATH 移除 $1"
      Call un.BroadcastEnvChange
      Return
    ${EndIf}
  ${EndIf}

  ; 开头："$INSTDIR\bin;" 起手
  ${If} $3 > $2
    StrCpy $5 $0 $2
    ${If} $5 == $1
      IntOp $6 $2 + 1
      StrCpy $7 $0 "" $6
      WriteRegExpandStr HKLM "${ENV_KEY}" "PATH" "$7"
      DetailPrint "已从 PATH 移除 $1"
      Call un.BroadcastEnvChange
      Return
    ${EndIf}
  ${EndIf}

  ; 在中间：不动，交给用户
  DetailPrint "PATH 条目不在首尾，未自动移除"
  ${IfNot} ${Silent}
    MessageBox MB_OK|MB_ICONINFORMATION "$(MSG_PATH_TAIL)$\r$\n$\r$\n$INSTDIR\bin"
  ${EndIf}
FunctionEnd

;--------------------------------------------------------------
; 初始化
;--------------------------------------------------------------
; .onInit 定义在 section 之后：默认取消勾选 / 解析 /ADDPATH 都要用 ${SEC_PATH}，
; 而 section ID 只有在 Section 声明之后才是常量。

Function un.onInit
  SetRegView 64
  SetShellVarContext all
FunctionEnd

Function un.BroadcastEnvChange
  System::Call 'user32::SendMessageTimeoutW(p 0xffff, i 0x1A, p 0, w "Environment", i 2, i 5000, p 0)'
FunctionEnd

;--------------------------------------------------------------
; 安装
;--------------------------------------------------------------
; 这个 section 必须声明在 SEC_MAIN 之前：SEC_MAIN 里要用 ${SectionIsSelected} ${SEC_KEEPTOOLS}
; 判断要不要跳过 tools\，而 section ID 只有在 Section 声明之后才是常量。
; 它自己只往详情里写一行字，真正的跳过逻辑在 SEC_MAIN 里。
Section "$(SEC_KEEPTOOLS)" SEC_KEEPTOOLS
  DetailPrint "保留现有的 tools\：不替换 adb / scrcpy"
SectionEnd

Section "$(SEC_MAIN)" SEC_MAIN
  SectionIn RO ; 必装，不给取消

  Call StopRunningApp

  SetOutPath "$INSTDIR\bin"
  File "${APPEXE}"

  ; tools\ 必须落在 bin\tools\ 下（程序按 exe 同级找 tools\，见 src\app.rs 的 resolve_tool）。
  ; 1.0.3 及以前的安装包 SetOutPath 写的是 bin\，把 platform-tools\ 和 scrcpy\ 直接铺在了
  ; bin\ 底下，装完程序找不到 scrcpy.exe，顶栏显示「scrcpy 未找到」。
  ;
  ; 勾了「保留现有的 adb / scrcpy」就不动 tools\，让手动换过的 adb / scrcpy 活过升级；
  ; 安装目录里没有 adb 时（首次安装、或上次卸载没删干净）仍然照装，别装完没 adb 用。
  ${If} ${SectionIsSelected} ${SEC_KEEPTOOLS}
  ${AndIf} ${FileExists} "$INSTDIR\bin\tools\platform-tools\adb.exe"
    DetailPrint "保留现有的 tools\（adb / scrcpy 未替换）"
  ${Else}
    ; scrcpy 的 dll 名字跟着版本变（5.0 从 SDL2 换到 SDL3、FFmpeg 9），只覆盖不清理会把旧版
    ; dll 留在 bin\tools\scrcpy\ 里当死文件（几十 MB）。先整目录删掉再整份铺。
    ; scrcpy 正在跑时部分文件删不掉，此时 File 覆盖同样会失败——跟以前的行为一致。
    ClearErrors
    RMDir /r "$INSTDIR\bin\tools\scrcpy"
    ClearErrors
    SetOutPath "$INSTDIR\bin\tools"
    File /r "${TOOLSDIR}\*.*"
  ${EndIf}

  ; 升级时顺手清掉旧版铺平在 bin\ 下的那两个目录，否则卸载（只删 bin\tools）会留下一堆残文件。
  ; 先装新的再删旧的：删不掉（adb 进程占用）也无所谓，别让升级因为这个失败。
  ClearErrors
  RMDir /r "$INSTDIR\bin\platform-tools"
  RMDir /r "$INSTDIR\bin\scrcpy"
  ClearErrors

  ; 卸载程序与图标
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  File "/oname=app.ico" "${ICON}"

  ; 开始菜单（全用户）
  CreateDirectory "$SMPROGRAMS\ADB Tools"
  CreateShortcut "$SMPROGRAMS\ADB Tools\ADB Tools.lnk" "$INSTDIR\bin\adbtools-rust.exe" "" "$INSTDIR\bin\adbtools-rust.exe" 0 SW_SHOWNORMAL "" "ADB / scrcpy GUI for Android developers"

  ; 卸载信息（ARP）
  WriteRegStr HKLM "Software\${APPID}" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "Software\${APPID}" "Version" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\bin\adbtools-rust.exe,0"
  WriteRegStr HKLM "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKLM "${UNINST_KEY}" "URLInfoAbout" "${HOMEPAGE}"
  WriteRegStr HKLM "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoRepair" 1

  ; 控制面板里显示的占用大小（KB）
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKLM "${UNINST_KEY}" "EstimatedSize" "$0"

  ; 记下这次「保留 / 替换 tools\」的选择，下次升级在 .onInit 里按它预勾。
  ${If} ${SectionIsSelected} ${SEC_KEEPTOOLS}
    WriteRegDWORD HKLM "Software\${APPID}" "KeepTools" 1
  ${Else}
    WriteRegDWORD HKLM "Software\${APPID}" "KeepTools" 0
  ${EndIf}
SectionEnd

Section "$(SEC_PATH)" SEC_PATH
  ${If} $AddPath == 1
    Call AddPathEntry
  ${Else}
    DetailPrint "未加入系统 PATH（组件未选中）"
  ${EndIf}
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_KEEPTOOLS} "$(SEC_KEEPTOOLS_DESC)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN} "$(SEC_MAIN_DESC)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_PATH} "$(SEC_PATH_DESC)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; 必须在 .onInit 里处理，且这个函数要写在 section 之后：${SEC_PATH} 在声明前不是常量。
; 不能用 .onGUIInit——MUI2 自己占用这个名字。
Function .onInit
  ; 安装包是 32 位进程，寄存器视图不切到 64 位的话会写进 Wow6432Node
  SetRegView 64
  SetShellVarContext all

  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(MSG_NOT_X64)"
    Abort
  ${EndIf}

  ; PATH 默认不勾选：先无条件取消，给了 /ADDPATH 再勾上。
  ; 静默安装没有界面，所以也只能靠 /ADDPATH 主动要 PATH。
  !insertmacro UnselectSection ${SEC_PATH}
  StrCpy $AddPath 0
  ${GetOptions} $CMDLINE "/ADDPATH" $0
  ${IfNot} ${Errors}
    StrCpy $AddPath 1
    !insertmacro SelectSection ${SEC_PATH}
  ${EndIf}

  ; /RESTART：程序内自动更新用，装完以普通权限重新拉起新版程序。
  StrCpy $Restart 0
  ${GetOptions} $CMDLINE "/RESTART" $0
  ${IfNot} ${Errors}
    StrCpy $Restart 1
  ${EndIf}

  ; 升级时沿用上次的安装目录（/D 参数会覆盖这里）
  ReadRegStr $0 HKLM "Software\${APPID}" "InstallDir"
  ${If} $0 != ""
    StrCpy $INSTDIR $0
  ${EndIf}

  ; 「保留现有的 adb / scrcpy」默认按上次的选择（HKLM\Software\adbtools-rust 的 KeepTools），
  ; 首次安装时没有这个值，就是「替换」，跟以前的安装包行为一致。
  !insertmacro UnselectSection ${SEC_KEEPTOOLS}
  ReadRegDWORD $1 HKLM "Software\${APPID}" "KeepTools"
  ${If} "$1" == "1"
    !insertmacro SelectSection ${SEC_KEEPTOOLS}
  ${EndIf}
  ; 命令行可以强制（静默安装没有界面，只有这一条路）
  ${GetOptions} $CMDLINE "/KEEPTOOLS" $2
  ${IfNot} ${Errors}
    !insertmacro SelectSection ${SEC_KEEPTOOLS}
  ${EndIf}
  ${GetOptions} $CMDLINE "/REPLACETOOLS" $2
  ${IfNot} ${Errors}
    !insertmacro UnselectSection ${SEC_KEEPTOOLS}
  ${EndIf}

  ; 安装目录里没有 adb 时这一项勾了也没用（装的时候会照装），干脆藏起来：
  ; 组件页里 section 文字为空就不显示。SEC_MAIN 里还有一次 FileExists 兜底。
  ${IfNot} ${FileExists} "$INSTDIR\bin\tools\platform-tools\adb.exe"
    SectionSetText ${SEC_KEEPTOOLS} ""
  ${EndIf}
FunctionEnd

; 安装成功（含静默安装）后调用。带 /RESTART 时重新打开新版程序：
; 安装器自己是提权进程，直接 ExecShell 拉起的是管理员窗口；交给已经在登录会话里的
; explorer.exe 打开则回到普通用户权限。
Function .onInstSuccess
  ${If} $Restart == 1
    ${If} ${FileExists} "$INSTDIR\bin\adbtools-rust.exe"
      DetailPrint "重新启动 ADB Tools"
      ExecShell "open" "$WINDIR\explorer.exe" '"$INSTDIR\bin\adbtools-rust.exe"'
    ${EndIf}
  ${EndIf}
FunctionEnd

;--------------------------------------------------------------
; 卸载
;--------------------------------------------------------------
Section "Uninstall"
  ; 先关程序，否则 exe 删不掉
  nsExec::Exec 'taskkill /F /IM adbtools-rust.exe'
  Pop $0
  Sleep 400

  Delete "$SMPROGRAMS\ADB Tools\ADB Tools.lnk"
  RMDir "$SMPROGRAMS\ADB Tools"

  Call un.RemovePathEntry

  Delete "$INSTDIR\bin\adbtools-rust.exe"
  Delete "$INSTDIR\app.ico"

  ; tools\ 里最容易被占住的是 adb.exe（adb server 常驻）。
  ; 先直接删，失败才去杀 adb / scrcpy，避免误伤用户其它 SDK 里的 adb。
  ClearErrors
  RMDir /r "$INSTDIR\bin\tools"
  ${If} ${Errors}
    DetailPrint "tools\ 删不掉，先结束 adb 与 scrcpy"
    nsExec::Exec 'taskkill /F /IM adb.exe'
    Pop $0
    nsExec::Exec 'taskkill /F /IM scrcpy.exe'
    Pop $0
    Sleep 800
    ClearErrors
    RMDir /r "$INSTDIR\bin\tools"
    ${If} ${Errors}
      ; 还占着就让系统在重启后清掉，别把安装目录留成半残状态
      ${IfNot} ${Silent}
        MessageBox MB_OK|MB_ICONINFORMATION "$(MSG_REBOOT)"
      ${EndIf}
    ${EndIf}
  ${EndIf}

  RMDir "$INSTDIR\bin"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  DeleteRegKey HKLM "${UNINST_KEY}"
  DeleteRegKey HKLM "Software\${APPID}"
  DeleteRegKey HKCU "Software\ADB Tools"
SectionEnd
