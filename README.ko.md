# buildwhy

Ninja나 Make로 빌드하는 CMake 프로젝트용 작은 커맨드라인 도구입니다. 빌드 디렉터리를 지정하면 다음을 알려 줍니다.

- 다음 빌드에서 무엇이 왜 다시 빌드되는지
- 마지막 빌드에서 시간이 어디에 쓰였는지
- 어떤 헤더가 수정하거나 파싱하는 데 가장 비싼지

Ninja 빌드는 Ninja가 빌드 디렉터리에 남기는 파일(`.ninja_log`, `.ninja_deps`)과 `ninja -n -d explain` 결과를 읽습니다. Make 빌드는 CMake가 만든 makefile과 컴파일러의 `.d` 파일을 읽어서 make처럼 파일 시간을 비교합니다. 어느 쪽인지는 `CMakeCache.txt`를 보고 알아서 고릅니다. clang `-ftime-trace`를 쓰면 그 결과도 읽습니다.

## 설치

[릴리스 페이지](https://github.com/jhtrace/buildwhy/releases)에 Linux, macOS, Windows용 실행 파일이 있습니다. Linux용은 정적 링크(musl)라서 배포판에 상관없이 따로 설치할 것 없이 실행됩니다. x86_64 Linux에서는:

```sh
curl -LO https://github.com/jhtrace/buildwhy/releases/latest/download/buildwhy-x86_64-unknown-linux-musl.tar.gz
tar xzf buildwhy-x86_64-unknown-linux-musl.tar.gz
mkdir -p ~/.local/bin && install -m 755 buildwhy-x86_64-unknown-linux-musl/buildwhy ~/.local/bin/
```

ARM Linux는 `aarch64-unknown-linux-musl`, macOS는 `aarch64-apple-darwin` 또는 `x86_64-apple-darwin`, Windows는 `x86_64-pc-windows-msvc` zip을 받으면 됩니다. 직접 빌드하려면 Rust 1.88 이상에서 `cargo install --git https://github.com/jhtrace/buildwhy`.

## 사용법

빌드 디렉터리에서 실행하거나 `-C <dir>`로 지정합니다. `cmake --preset`으로 빌드한다면 소스 디렉터리에서 `--preset <이름>`을 주면 됩니다. configure preset과 build preset 이름 모두 되고, `inherits`, `include`, `${sourceDir}`, `${presetName}` 같은 매크로도 CMake와 같이 처리해서 `binaryDir`를 찾습니다.

```sh
buildwhy --preset dev html
```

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

preset을 쓴다면 configure preset의 `cacheVariables`에 런처를 넣습니다. 빌드할 때 `buildwhy`가 `PATH`에 있어야 하고, 아니면 전체 경로를 적습니다.

```json
"cacheVariables": {
  "CMAKE_C_COMPILER_LAUNCHER": "buildwhy;record",
  "CMAKE_CXX_COMPILER_LAUNCHER": "buildwhy;record",
  "CMAKE_C_LINKER_LAUNCHER": "buildwhy;record",
  "CMAKE_CXX_LINKER_LAUNCHER": "buildwhy;record"
}
```

`buildwhy html`은 외부 파일 없이 한 파일로 된 HTML 페이지를 만듭니다. 헤더, 오브젝트 파일, 타깃의 의존성 그래프(기본 3D, 드래그로 회전, 노드를 클릭하면 그 노드로 다가가며 연결된 것만 표시), 마지막 빌드의 타임라인, 헤더 비용 차트가 들어 있고, 다음 빌드에서 다시 빌드될 노드는 빨간 테두리로 표시됩니다.

전체 리포트 끝에는 "What to fix first" 목록이 붙습니다. 측정한 숫자(포함하는 파일 수, 파싱 시간, 빌드 시간 비율 등)를 근거로, 많이 포함되는 헤더 정리, 프리컴파일드 헤더, 유니티 빌드, 큰 소스 파일 나누기, 빠른 링커, make `-j` 같은 수정 방법을 비용이 큰 순서로 보여 줍니다.

자세한 내용은 [README.md](README.md)에 있습니다.
