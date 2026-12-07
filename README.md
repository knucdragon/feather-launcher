# 깃털 런처

기술지주 팀원이 깃털x PC 프로그램을 골라 설치·업데이트하는 런처 (Tauri 2).

- 목록: https://knucdragon.github.io/featherx/catalog.json
- 설치 파일: 구글 드라이브 깃털x 프로그램 폴더 (받은 뒤 SHA-256 검증)
- 빌드: main에 push하면 GitHub Actions(windows-latest)가 NSIS 설치 파일을 만들어 release 브랜치에 올림. 실패하면 ci-logs 브랜치에 기록
