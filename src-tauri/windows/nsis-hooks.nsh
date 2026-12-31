; Ìṣàkóso NSIS installer hooks (UTF-8)
; Preserves per-user installation under %LOCALAPPDATA% with Unicode Start Menu naming.
; Standard uninstall preserves %APPDATA%\Isakoso and %LOCALAPPDATA%\Isakoso unless explicitly purged.

!macro NSIS_HOOK_PREINSTALL
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Flush Windows Shell icon cache so upgrades immediately show updated exe/shortcut icons
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  nsExec::Exec '"$SYSDIR\ie4uinit.exe" -show'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
!macroend
