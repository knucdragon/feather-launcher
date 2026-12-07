; 깃털 런처 설치 프로그램 추가 동작
; 완전히 제거할 때(업데이트 중이 아닐 때) 자동 실행 등록과 알림 앱 ID를 지움
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "FeatherLauncher"
    DeleteRegKey HKCU "Software\Classes\AppUserModelId\kr.featherx.launcher"
  ${EndIf}
!macroend
