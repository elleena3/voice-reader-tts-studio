; VoxForge 설치 프로그램 (NSIS). 사용자 단위 설치 → 관리자 권한 불필요, 자동 업데이트(/S)도 UAC 없이 동작.
; makensis -DVERSION=1.1.0 -DSTAGE=<스테이지 폴더> -DOUTFILE=<출력.exe> voxforge.nsi
Unicode true
!ifndef VERSION
  !error "VERSION 필요"
!endif
!define APP "VoxForge"
!define UNINST "Software\Microsoft\Windows\CurrentVersion\Uninstall\VoxForge"

Name "${APP} ${VERSION}"
OutFile "${OUTFILE}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\VoxForge"
InstallDirRegKey HKCU "Software\VoxForge" "InstallDir"
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "WinMessages.nsh"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\voxforge-gui.exe"
!define MUI_FINISHPAGE_RUN_TEXT "VoxForge 지금 실행"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Korean"

Section "Install"
  SetOutPath "$INSTDIR"
  File "${STAGE}\voxforge.exe"
  File "${STAGE}\voxforge-gui.exe"
  File "${STAGE}\onnxruntime.dll"
  File "${STAGE}\onnxruntime_providers_shared.dll"
  File "${STAGE}\README.md"
  File "${STAGE}\voxforge-shell.cmd"
  SetOutPath "$INSTDIR\config"
  File "${STAGE}\config\models.toml"
  SetOutPath "$INSTDIR\docs"
  File /r "${STAGE}\docs\*.*"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "Software\VoxForge" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST}" "Publisher" "VoxForge"
  WriteRegStr HKCU "${UNINST}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST}" "NoRepair" 1

  ; 시작 메뉴: PATH가 잡힌 명령 프롬프트
  CreateDirectory "$SMPROGRAMS\VoxForge"
  CreateShortcut "$SMPROGRAMS\VoxForge\VoxForge.lnk" "$INSTDIR\voxforge-gui.exe" "" "$INSTDIR\voxforge-gui.exe" 0
  CreateShortcut "$DESKTOP\VoxForge.lnk" "$INSTDIR\voxforge-gui.exe" "" "$INSTDIR\voxforge-gui.exe" 0
  CreateShortcut "$SMPROGRAMS\VoxForge\VoxForge 명령 프롬프트.lnk" "$INSTDIR\voxforge-shell.cmd" "" "$SYSDIR\cmd.exe" 0
  CreateShortcut "$SMPROGRAMS\VoxForge\VoxForge 제거.lnk" "$INSTDIR\uninstall.exe"
SectionEnd

; 자동 업데이트(/S)로 설치된 경우 끝나면 앱을 다시 열어 준다.
Function .onInstSuccess
  IfSilent 0 +2
  Exec '"$INSTDIR\voxforge-gui.exe"'
FunctionEnd

Section "Uninstall"
  Delete "$INSTDIR\voxforge.exe"
  Delete "$INSTDIR\voxforge-gui.exe"
  Delete "$DESKTOP\VoxForge.lnk"
  Delete "$INSTDIR\onnxruntime.dll"
  Delete "$INSTDIR\onnxruntime_providers_shared.dll"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\voxforge-shell.cmd"
  Delete "$INSTDIR\config\models.toml"
  RMDir "$INSTDIR\config"
  RMDir /r "$INSTDIR\docs"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\VoxForge\*.lnk"
  RMDir "$SMPROGRAMS\VoxForge"
  DeleteRegKey HKCU "${UNINST}"
  DeleteRegKey HKCU "Software\VoxForge"
SectionEnd
