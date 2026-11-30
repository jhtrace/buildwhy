# buildwhy

A small command line tool for CMake + Ninja projects. Point it at a build
directory and it tells you:

- why the next build is going to rebuild things,
- where the last build spent its time,
- which headers are the most expensive to change or to parse.

It only reads what Ninja already keeps in the build directory (`.ninja_log`,
`.ninja_deps`) and asks Ninja for a dry run with `-d explain`. You don't need
to change your CMakeLists.txt or wrap your compiler. If you build with clang
and `-ftime-trace`, it reads those traces too.

```console
$ touch include/fmt/ranges.h
$ buildwhy why -C build
Why will it rebuild?
--------------------
17 steps will run: 9 directly caused, 8 as a consequence. Last time they took about 47.6 s of CPU time.

  1. Header include/fmt/ranges.h changed. 9 object files include it, so they recompile
     (targets: ranges-test 2, compile-test 1, enforce-checks-test 1, ...). (~45.3 s)
```

`ninja -d explain` on its own prints one line per step. buildwhy groups those
lines by what actually changed, so a touched header shows up once instead of
forty times.

## Building

You need a Rust toolchain (1.88 or newer) and `ninja` on your `PATH`.

```sh
git clone <repo url>
cd buildwhy
cargo install --path .
```

## Usage

Run it from a build directory configured with `cmake -G Ninja`, or pass the
directory with `-C`. Without a subcommand you get all three reports.

```sh
buildwhy                  # everything
buildwhy why              # what will rebuild and why (builds nothing)
buildwhy why -v           # same, with every affected file listed
buildwhy time             # the last build: slowest steps, time per target
buildwhy headers          # headers ranked by recompile cost and parse time
```

Options that work everywhere:

| Option | |
| --- | --- |
| `-C <dir>` | Build directory. Defaults to `.`, then `./build`. |
| `--format text\|md\|json` | Plain text (default), Markdown, or JSON. |
| `--top <n>` | Rows per table, 10 by default. |
| `--ninja <path>` | Ninja binary to use. |

`why --explain-log <file>` reads saved output of a real
`ninja -d explain` build instead of doing a dry run (`-` reads stdin). This is
handy for CI logs. `headers --system` includes system and third-party headers
in the recompile cost ranking.

### What `why` can tell apart

- a header, source file, generated file or CMake file that changed
- compile or link commands that changed (flags, defines, build type, compiler)
- outputs that don't exist yet
- steps with no entry in `.ninja_log` (first build, deleted log, interrupted build)
- missing header dependency info
- `build.ninja` being out of date, so CMake runs first
- a source file that is gone and that nothing generates

Archives and links that only rerun because their inputs changed are counted
separately, so the list stays short.

### Parse times with clang

```sh
cmake -G Ninja -B build -DCMAKE_CXX_COMPILER=clang++ -DCMAKE_CXX_FLAGS=-ftime-trace
cmake --build build
buildwhy headers -C build
```

### In CI

```sh
buildwhy -C build --format md >> "$GITHUB_STEP_SUMMARY"
```

## How it works

- **why**: runs `ninja -n -d explain`. For each step Ninja prints the first
  reason it found. A step whose input is rebuilt in the same run is a
  consequence, everything else is grouped by the file or kind of change. Times
  come from the last run of each step in `.ninja_log`.
- **time**: `.ninja_log` has start and end times for every step. buildwhy takes
  the most recent build that compiled or linked something.
- **headers**: `ninja -t deps` lists the headers every object file depends on.
  The recompile cost of a header is the sum of the last compile times of all
  object files that include it.

buildwhy never runs your build commands. The only things it runs are
`ninja -n` (a dry run) and `ninja -t deps`.

## Limitations

- Ninja only reports the first reason per step, so a step listed under one
  cause can be affected by another one too.
- When `build.ninja` is out of date, a dry run can't see past the CMake step.
  Build once and run `buildwhy why` again.
- Telling builds apart in `.ninja_log` is a guess based on timestamps, and it
  can get confused right after Ninja compacts the log.
- Time estimates are CPU time from the previous run, not a wall clock
  prediction.
- Parse times need clang. GCC and MSVC aren't supported for that yet.

## Code layout

| File | |
| --- | --- |
| `src/main.rs` | command line options and printing |
| `src/ninja.rs` | running ninja |
| `src/ninja_log.rs`, `explain.rs`, `deps.rs`, `trace.rs` | parsers for ninja's files and clang traces |
| `src/rebuild.rs`, `timing.rs`, `headers.rs` | the three reports |
| `src/render.rs` | text and Markdown output |
| `src/paths.rs` | path helpers |

`cargo test` runs the unit tests, plus end-to-end tests that build a small
CMake project when cmake and ninja are installed.

## License

MIT
