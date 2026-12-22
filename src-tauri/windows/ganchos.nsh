; Ganchos del instalador de GZ Drop: «Enviar con GZ Drop» en el menú contextual del Explorador
; y en «Enviar a». Todo en HKCU: no hace falta ser administrador.

!macro NSIS_HOOK_POSTINSTALL
  ; En el idioma del instalador (1034: español).
  StrCpy $R9 "Send with GZ Drop"
  StrCmp $LANGUAGE 1034 0 +2
  StrCpy $R9 "Enviar con GZ Drop"

  ; «Enviar a» pasa todos los archivos seleccionados de una vez.
  CreateShortCut "$SENDTO\GZ Drop.lnk" "$INSTDIR\gz-drop.exe" "" "$INSTDIR\gz-drop.exe" 0

  WriteRegStr HKCU "Software\Classes\*\shell\GZDrop" "" "$R9"
  WriteRegStr HKCU "Software\Classes\*\shell\GZDrop" "Icon" "$INSTDIR\gz-drop.exe,0"
  WriteRegStr HKCU "Software\Classes\*\shell\GZDrop" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\*\shell\GZDrop\command" "" '"$INSTDIR\gz-drop.exe" "%1"'

  WriteRegStr HKCU "Software\Classes\Directory\shell\GZDrop" "" "$R9"
  WriteRegStr HKCU "Software\Classes\Directory\shell\GZDrop" "Icon" "$INSTDIR\gz-drop.exe,0"
  WriteRegStr HKCU "Software\Classes\Directory\shell\GZDrop\command" "" '"$INSTDIR\gz-drop.exe" "%1"'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  Delete "$SENDTO\GZ Drop.lnk"
  DeleteRegKey HKCU "Software\Classes\*\shell\GZDrop"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\GZDrop"
!macroend
