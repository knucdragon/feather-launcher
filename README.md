# 깃털 런처

기술지주 팀원이 깃털x PC 프로그램을 골라 설치·업데이트하는 런처 (Tauri 2).

- 목록: https://knucdragon.github.io/featherx/catalog.json
- 설치 파일: 구글 드라이브 깃털x 프로그램 폴더 (받은 뒤 SHA-256 검증)
- 빌드: main에 push하면 GitHub Actions(windows-latest)가 NSIS 설치 파일을 만들어 release 브랜치에 올림. 실패하면 ci-logs 브랜치에 기록

## 0.4.0 — 더 빠르게
- 창을 열면 저장해 둔 목록·아이콘으로 바로 그림, 새 목록은 뒤에서 확인 (`%LOCALAPPDATA%\kr.featherx.launcher\cache`)
- 뒤에서 1시간마다 확인한 결과를 화면이 그대로 씀(같은 목록을 두 번 받지 않음), 인터넷 연결은 하나를 계속 씀
- 켜져 있는지 확인: tasklist 대신 윈도 프로세스 목록을 직접 봄
- 화면을 다 그린 뒤 창을 보여 줌(빈 창이 먼저 뜨지 않게), 웹뷰 부품 자동 업데이트·백그라운드 통신 끔
- 본문 글꼴: 나눔고딕(힌팅 포함, 자주 쓰는 글자만 남긴 woff2) — 제목은 페이퍼로지 그대로

## 글자 선명도 비교 도구 (`tools/text-check`)
- 웹뷰 없이(egui) 다시 만들 때 글자가 어떻게 보일지 미리 보는 도구 — 런처 목록 한 줄을 글꼴·힌팅 방식별로 나란히 그림
- main 에 올리면 GitHub Actions 가 `FeatherTextCheck.exe` 를 만들어 `tools` 브랜치에 올림
