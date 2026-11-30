# buildwhy

A small command line tool for CMake projects built with Ninja or Make. Point
it at a build directory and it tells you:

- why the next build is going to rebuild things,
- where the last build spent its time,
- which headers are the most expensive to change or to parse.

With Ninja it only reads what Ninja already keeps in the build directory
(`.ninja_log`, `.ninja_deps`) and asks Ninja for a dry run with `-d explain`.
With Make it reads the makefiles CMake generated and the compilers'
dependency files. You don't need to change your CMakeLists.txt. If you build
with clang and `-ftime-trace`, it reads those traces too.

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

You need a Rust toolchain (1.88 or newer). For Ninja builds, `ninja` has to
be on your `PATH`.

```sh
git clone <repo url>
cd buildwhy
cargo install --path .
```

## Usage

Run it from a CMake build directory, or pass the directory with `-C`. It
reads the generator from `CMakeCache.txt`, so Ninja and Unix Makefiles builds
work the same way. Without a subcommand you get all three reports.

```sh
buildwhy                  # everything
buildwhy why              # what will rebuild and why (builds nothing)
buildwhy why -v           # same, with every affected file listed
buildwhy time             # the last build: slowest steps, time per target
buildwhy headers          # headers ranked by recompile cost and parse time
buildwhy html             # everything as one HTML page with pictures
```

Options that work everywhere:

| Option | |
| --- | --- |
| `-C <dir>` | Build directory. Defaults to `.`, then `./build`. |
| `--format text\|md\|json` | Plain text (default), Markdown, or JSON. |
| `--top <n>` | Rows per table, 10 by default. |
| `--ninja <path>` | Ninja binary to use. |

`why <target>...` only looks at what building those targets would do.
`why --explain-log <file>` reads saved output of a real
`ninja -d explain` build instead of doing a dry run (`-` reads stdin). This is
handy for CI logs. `headers --system` includes system and third-party headers
in the recompile cost ranking.

### HTML report

`buildwhy html` writes `buildwhy-report.html` (change it with `-o`). It is
one file with no outside scripts or fonts, so it opens offline and can be kept
as a CI artifact. It has:

- a 3D graph of headers, object files and targets (2D is one click away).
  Node size is compile time (for a header, the time to recompile everything
  that includes it), and a red ring marks what the next build will redo. Drag
  to turn it, scroll to zoom, and click a node (or search for it) to fly to it
  with everything it touches lit up. Esc or "Reset view" goes back.
- a timeline of the last build, one row per parallel job
- bar charts of the headers that cost the most to touch and to parse
- what to fix first (see below)
- the `why` causes and the notes from all three reports

On big projects the graph keeps the 400 slowest object files and the 60
costliest headers. `--graph-objects` and `--graph-headers` change that.

### What to fix first

The full report (and the HTML page) ends with a short list of fixes, worst
first. Each one says what was measured and what to try, for example:

- a header most files include: forward declarations, splitting it, pimpl
- headers that take long to parse in many files: `target_precompile_headers`
  on the target that parses them most (with `REUSE_FROM` when the files are
  spread over targets), or a unity build
- one compile step that holds up the whole build: split the file, look at its
  `-ftime-trace`
- slow linking: mold or lld, shared libraries for development builds
- low parallelism, including the common case of running make without `-j`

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

### Make builds

`why` and `headers` work on any CMake Makefiles build after it has been
built once. buildwhy doesn't run make for this: `make -n` can't see changed
headers in CMake's makefiles, because CMake only loads header dependencies
during a real build. Instead buildwhy reads `build.make`, `flags.make`,
`link.txt` and the compiler's `.d` files (or `depend.make` on older CMake) and
compares file times the way make does.

Make doesn't log how long each step took, so for `time` (and for the time
estimates in the other reports) let buildwhy record them. It runs as a
compiler and linker launcher and writes `.buildwhy_log` in the build
directory:

```sh
cmake -G "Unix Makefiles" -B build \
  -DCMAKE_C_COMPILER_LAUNCHER="buildwhy;record" \
  -DCMAKE_CXX_COMPILER_LAUNCHER="buildwhy;record" \
  -DCMAKE_C_LINKER_LAUNCHER="buildwhy;record" \
  -DCMAKE_CXX_LINKER_LAUNCHER="buildwhy;record"
make -C build -j8
buildwhy time -C build
```

If you already use a launcher like ccache, put it after `record`:
`"buildwhy;record;ccache"`. The linker launcher needs CMake 3.21 or newer;
without it you still get compile times. Delete `.buildwhy_log` to start
over.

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

- **why**: with Ninja, runs `ninja -n -d explain`. For each step Ninja prints
  the first reason it found. With Make, buildwhy follows the targets from
  `CMakeFiles/Makefile2` into each target's `build.make` and checks every
  output against its inputs. A newer `flags.make` or `link.txt` means the
  command changed. A step whose input is rebuilt in the same run is a
  consequence, everything else is grouped by the file or kind of change.
  Times come from the last run of each step in the log.
- **time**: `.ninja_log` (or `.buildwhy_log`) has start and end times for every
  step. buildwhy takes the most recent build that compiled or linked
  something.
- **headers**: `ninja -t deps`, or the `.d` files with Make, list the headers
  every object file depends on. The recompile cost of a header is the sum of
  the last compile times of all object files that include it.

buildwhy never runs your build commands. The only things it runs are
`ninja -n` (a dry run) and `ninja -t deps`. `buildwhy record` runs the one
command make hands it, nothing else.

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
- With Make, `why` shows the newest changed input of each step, where make
  would list all of them. Custom targets that always run (`add_custom_target`
  without outputs) aren't listed.
- With Make, `time` only knows about steps that went through the launcher:
  compiles and links, not static archives or custom commands. Builds are told
  apart by the time `make` started, read from a file CMake writes for its
  progress output.

## Code layout

| File | |
| --- | --- |
| `src/main.rs` | command line options and printing |
| `src/build_dir.rs` | finding the build dir and its generator |
| `src/ninja.rs` | running ninja |
| `src/ninja_log.rs`, `explain.rs`, `deps.rs` | parsers for ninja's files |
| `src/make.rs`, `makefile.rs` | what make would rebuild, read from CMake's makefiles |
| `src/record.rs` | `buildwhy record` and `.buildwhy_log` |
| `src/build_log.rs` | build steps with times, shared by both |
| `src/trace.rs` | clang -ftime-trace files |
| `src/rebuild.rs`, `timing.rs`, `headers.rs` | the three reports |
| `src/render.rs` | text and Markdown output |
| `src/html.rs`, `report.html` | the HTML report and its page template |
| `src/paths.rs` | path helpers |

`cargo test` runs the unit tests, plus end-to-end tests that build a small
CMake project with Ninja and with Make when those are installed.

## License

MIT
