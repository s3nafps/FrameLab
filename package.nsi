Unicode true
RequestExecutionLevel user
Name "FrameLab"
SetCompressor /SOLID lzma
OutFile "dist/FrameLab-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\FrameLab"
Page instfiles
Section
  SetOutPath "$INSTDIR"
  File "dist/FrameLab.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\FrameLab.lnk" "$INSTDIR\FrameLab.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FrameLab" "DisplayName" "FrameLab"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FrameLab" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
  Delete "$SMPROGRAMS\FrameLab.lnk"
  Delete "$INSTDIR\FrameLab.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\FrameLab"
SectionEnd
