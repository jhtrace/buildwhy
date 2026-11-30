# buildwhy

Ninja나 Make로 빌드하는 CMake 프로젝트용 작은 커맨드라인 도구입니다. 빌드 디렉터리를 지정하면 다음을 알려 줍니다.

- 다음 빌드에서 무엇이 왜 다시 빌드되는지
- 마지막 빌드에서 시간이 어디에 쓰였는지
- 어떤 헤더가 수정하거나 파싱하는 데 가장 비싼지

Ninja 빌드는 Ninja가 빌드 디렉터리에 남기는 파일(`.ninja_log`, `.ninja_deps`)과 `ninja -n -d explain` 결과를 읽습니다. Make 빌드는 CMake가 만든 makefile과 컴파일러의 `.d` 파일을 읽어서 make처럼 파일 시간을 비교합니다. 어느 쪽인지는 `CMakeCache.txt`를 보고 알아서 고릅니다. clang `-ftime-trace`를 쓰면 그 결과도 읽습니다.

Make는 단계별 빌드 시간을 남기지 않으므로, `time`을 쓰려면 buildwhy를 런처로 지정해서 시간을 기록하게 합니다.

```sh
cmake -G "Unix Makefiles" -B build \
  -DCMAKE_CXX_COMPILER_LAUNCHER="buildwhy;record" \
  -DCMAKE_CXX_LINKER_LAUNCHER="buildwhy;record"
```

```sh
buildwhy                  # 전체 리포트
buildwhy why              # 무엇이 왜 다시 빌드되는지 (실제로 빌드하지 않음)
buildwhy time             # 마지막 빌드 시간
buildwhy headers          # 헤더 비용 순위
buildwhy --format md      # Markdown 출력
buildwhy html             # 그림이 들어간 HTML 리포트 (buildwhy-report.html)
```

`buildwhy html`은 외부 파일 없이 한 파일로 된 HTML 페이지를 만듭니다. 헤더, 오브젝트 파일, 타깃의 의존성 그래프(기본 3D, 드래그로 회전, 노드를 클릭하면 그 노드로 다가가며 연결된 것만 표시), 마지막 빌드의 타임라인, 헤더 비용 차트가 들어 있고, 다음 빌드에서 다시 빌드될 노드는 빨간 테두리로 표시됩니다.

전체 리포트 끝에는 "What to fix first" 목록이 붙습니다. 측정한 숫자(포함하는 파일 수, 파싱 시간, 빌드 시간 비율 등)를 근거로, 많이 포함되는 헤더 정리, 프리컴파일드 헤더, 유니티 빌드, 큰 소스 파일 나누기, 빠른 링커, make `-j` 같은 수정 방법을 비용이 큰 순서로 보여 줍니다.

자세한 내용은 [README.md](README.md)에 있습니다.
