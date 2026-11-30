# buildwhy

CMake + Ninja 프로젝트용 작은 커맨드라인 도구입니다. 빌드 디렉터리를 지정하면 다음을 알려 줍니다.

- 다음 빌드에서 무엇이 왜 다시 빌드되는지
- 마지막 빌드에서 시간이 어디에 쓰였는지
- 어떤 헤더가 수정하거나 파싱하는 데 가장 비싼지

Ninja가 빌드 디렉터리에 남기는 파일(`.ninja_log`, `.ninja_deps`)과 `ninja -n -d explain` 결과만 읽습니다. CMakeLists.txt를 고치거나 컴파일러를 감쌀 필요가 없습니다. clang `-ftime-trace`를 쓰면 그 결과도 읽습니다.

```sh
buildwhy                  # 전체 리포트
buildwhy why              # 무엇이 왜 다시 빌드되는지 (실제로 빌드하지 않음)
buildwhy time             # 마지막 빌드 시간
buildwhy headers          # 헤더 비용 순위
buildwhy --format md      # Markdown 출력
```

자세한 내용은 [README.md](README.md)에 있습니다.
