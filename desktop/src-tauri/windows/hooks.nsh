; PP远程 Rust预览版 NSIS 安装钩子（tauri.conf.json → bundle.windows.nsis.installerHooks）
; Tauri 自带模板在静默（/S）安装时也会建桌面快捷方式（完成页被跳过，模板直接创建）。
; 批量部署 / 自动化测试里静默安装不该往桌面上放图标：/S 安装默认不新建桌面快捷方式，
; 需要时加 /DESKTOP；本来就有的快捷方式（覆盖安装）保留。被动模式（/P，有进度条）和普通安装不变。
; 也可以用 Tauri 模板自带的 /NS（完全不建快捷方式，含开始菜单）。

Var PPDeskHadDesktopLnk

!macro NSIS_HOOK_PREINSTALL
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
