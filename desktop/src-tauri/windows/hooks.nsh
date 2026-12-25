; PP远程 Rust NSIS 安装钩子（tauri.conf.json → bundle.windows.nsis.installerHooks）
; 本文件带 UTF-8 BOM：里面有中文字符串（旧产品名），NSIS 靠 BOM 才按 UTF-8 读，否则按系统代码页读成乱码
; Tauri 自带模板在静默（/S）安装时也会建桌面快捷方式（完成页被跳过，模板直接创建）。
; 批量部署 / 自动化测试里静默安装不该往桌面上放图标：/S 安装默认不新建桌面快捷方式，
; 需要时加 /DESKTOP；本来就有的快捷方式（覆盖安装）保留。被动模式（/P，有进度条）和普通安装不变。
; 也可以用 Tauri 模板自带的 /NS（完全不建快捷方式，含开始菜单）。

Var PPDeskHadDesktopLnk

; 0.2.0 叫「PP远程 Rust预览版」、0.2.1–0.2.9 叫「PP远程 Rust」（安装目录 %LOCALAPPDATA%\<名字>、
; 卸载项和快捷方式都用这个名字）。0.2.10 起改名「PPDesk PP远程」（identifier / 可执行文件名 / 用户数据目录
; 不变，设备 ID 和配置照旧）。安装新版前先静默卸载旧名字的安装（不加 /DELETEAPPDATA，数据保留），
; 免得开始菜单 / 卸载列表里出现两个。
!define PPDESK_LEGACY_NAME "PP远程 Rust"
!define PPDESK_LEGACY_NAME_020 "PP远程 Rust预览版"

!macro PPDeskRemoveOneLegacyName NAME
  Push $R1
  Push $R2
  ReadRegStr $R1 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}" "InstallLocation"
  ${If} $R1 != ""
    ; InstallLocation 带引号
    StrCpy $R2 $R1 1
    ${If} $R2 == '"'
      StrCpy $R1 $R1 "" 1
      StrCpy $R1 $R1 -1
    ${EndIf}
    ${If} ${FileExists} "$R1\uninstall.exe"
    ${AndIf} $R1 != $INSTDIR
      DetailPrint "卸载旧名字的安装「${NAME}」（保留数据）：$R1"
      ; _?= 让卸载程序就地运行并等它结束（不复制到临时目录）；之后自己删掉卸载程序和空目录
      ExecWait '"$R1\uninstall.exe" /S _?=$R1'
      Delete "$R1\uninstall.exe"
      RMDir "$R1"
    ${EndIf}
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"
    DeleteRegKey HKCU "${MANUKEY}\${NAME}"
  ${EndIf}
  Pop $R2
  Pop $R1
!macroend

!macro PPDeskRemoveLegacy
  !insertmacro PPDeskRemoveOneLegacyName "${PPDESK_LEGACY_NAME}"
  !insertmacro PPDeskRemoveOneLegacyName "${PPDESK_LEGACY_NAME_020}"
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro PPDeskRemoveLegacy
  StrCpy $PPDeskHadDesktopLnk 0
  IfFileExists "$DESKTOP\${PRODUCTNAME}.lnk" 0 +2
    StrCpy $PPDeskHadDesktopLnk 1
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ${If} ${Silent}
  ${AndIf} $PassiveMode <> 1
  ${AndIf} $PPDeskHadDesktopLnk = 0
    ClearErrors
    ${GetOptions} $CMDLINE "/DESKTOP" $R9
    ${If} ${Errors}
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}
!macroend

; 卸载时一并卸掉「锁屏后也能远程控制」的系统服务（要管理员授权）。升级时不动它；
; 静默卸载弹不了授权框，跳过（服务只在锁屏时工作，重装后可在设置里关闭）
!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
  ${AndIfNot} ${Silent}
    ClearErrors
    ReadRegStr $R9 HKLM "SYSTEM\CurrentControlSet\Services\PPDeskLock" "ImagePath"
    ${IfNot} ${Errors}
      ExecShellWait "runas" "$INSTDIR\${MAINBINARYNAME}.exe" "--lock-uninstall" SW_HIDE
    ${EndIf}
  ${EndIf}
!macroend
