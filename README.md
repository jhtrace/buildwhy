<p align="center">
  <img src="docs/images/banner.png" alt="buildwhy: why is the first build of your CMake project slow, and what should you change first?" width="100%">
</p>

<p align="center">
  <a href="https://github.com/jhtrace/buildwhy/releases/latest"><img src="https://img.shields.io/github/v/release/jhtrace/buildwhy?color=f5a742" alt="Latest release"></a>
  <a href="https://github.com/jhtrace/buildwhy/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/jhtrace/buildwhy/ci.yml?branch=main&label=CI" alt="CI status"></a>
  <img src="https://img.shields.io/badge/Linux%20%7C%20macOS%20%7C%20Windows-binaries-4fd8ef" alt="Binaries for Linux, macOS and Windows">
  <img src="https://img.shields.io/badge/CMake-Ninja%20%7C%20Make-ad9bff" alt="CMake with Ninja or Make">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

buildwhy shows why the first build of a CMake project takes as long as it
does, and which change would make it end soonest. It works on the project
as it is: no changes to CMakeLists.txt, presets or build settings.

<p align="center">
  <img src="docs/images/graph.webp" alt="The 3D dependency graph of fmt's build, flying to include/fmt/format.h and listing the targets that include it" width="100%">
</p>

## Key capabilities

- **Clean build, measured**: `buildwhy measure` builds the project from
  scratch in a separate directory and reports wall time, CPU time, how busy
  the cores were and the critical path.
- **The include lines to fix**: ranks `#include` lines by how much code they
  pull in and how much sooner the build would end without them, and who
  added each one.
- **Code compiled for nothing**: finds templates and inline functions that
  many files compile, only for the linker to keep one copy.
- **Savings in seconds**: estimates come from replaying your real build log
  with the change applied, using the same number of jobs and the order make
  or Ninja would use.
- **One HTML page**: a 3D dependency graph, a build timeline and all reports
  in a single offline file you can keep as a CI artifact.

On fmt's test suite, a 27 s build on 4 cores, it found that 41% of the
object code was thrown away by the linker. [See the full example](docs/example-fmt.md).

## Quick start

```sh
curl -LO https://github.com/jhtrace/buildwhy/releases/latest/download/buildwhy-x86_64-unknown-linux-musl.tar.gz
tar xzf buildwhy-x86_64-unknown-linux-musl.tar.gz
mkdir -p ~/.local/bin && install -m 755 buildwhy-x86_64-unknown-linux-musl/buildwhy ~/.local/bin/

cd your-project
buildwhy measure --preset dev --includes --duplicates --html
```

Use your own preset name, or leave out `--preset` for CMake's defaults.
Other platforms and checksums: [Installing](docs/install.md).

Runs on Linux and macOS (tested in CI) and Windows (binary, untested), with
CMake + Ninja or Make and GCC or clang.

## Documentation

- [Installing and supported platforms](docs/install.md)
- [Usage](docs/usage.md): all commands, full builds, the HTML page, presets, CI
- [Which includes cost the most](docs/includes.md)
- [Code the linker throws away](docs/duplicates.md)
- [Make builds](docs/make.md)
- [Example: fmt](docs/example-fmt.md), with real output and pictures
- [How it works and limitations](docs/how-it-works.md)

## Other tools

By the same author: [pdbtop](https://github.com/jhtrace/pdbtop) shows where a running Windows program spends CPU and memory, by function and source line, and [crashwhy](https://github.com/jhtrace/crashwhy) opens a crash dump in the browser and shows why it crashed.

## License

MIT
