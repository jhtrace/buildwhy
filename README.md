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

## Installing

Prebuilt binaries for Linux, macOS and Windows are on the
[releases page](https://github.com/jhtrace/buildwhy/releases). The Linux ones
are static (musl), so they run on any distribution without installing
anything else. On x86_64 Linux:

```sh
curl -LO https://github.com/jhtrace/buildwhy/releases/latest/download/buildwhy-x86_64-unknown-linux-musl.tar.gz
tar xzf buildwhy-x86_64-unknown-linux-musl.tar.gz
mkdir -p ~/.local/bin && install -m 755 buildwhy-x86_64-unknown-linux-musl/buildwhy ~/.local/bin/
```

For ARM Linux use `aarch64-unknown-linux-musl`, for macOS
`aarch64-apple-darwin` or `x86_64-apple-darwin`, and for Windows the
`x86_64-pc-windows-msvc` zip. `SHA256SUMS` on the same page has the
checksums (`sha256sum -c SHA256SUMS --ignore-missing`). Releases from v0.1.1
on also come with a build attestation, so you can check that a file was
built by this repository's release workflow:

```sh
gh attestation verify buildwhy-x86_64-unknown-linux-musl.tar.gz --repo jhtrace/buildwhy
```

To build it yourself you need Rust 1.88 or newer:

```sh
cargo install --locked --git https://github.com/jhtrace/buildwhy
```

For Ninja builds, `ninja` has to be on your `PATH`.

## Usage

Run it from a CMake build directory, pass the directory with `-C`, or run it
from the source directory with `--preset <name>` if you build with
`cmake --preset`. It reads the generator from `CMakeCache.txt`, so Ninja and Unix Makefiles builds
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
| `--preset <name>` | Use the build directory of this CMake preset. |
| `--format text\|md\|json` | Plain text (default), Markdown, or JSON. |
| `--top <n>` | Rows per table, 10 by default. |
| `--ninja <path>` | Ninja binary to use. |

`why <target>...` only looks at what building those targets would do.
`why --explain-log <file>` reads saved output of a real
`ninja -d explain` build instead of doing a dry run (`-` reads stdin). This is
handy for CI logs. `headers --system` includes system and third-party headers
in the recompile cost ranking.

### HTML report

`buildwhy html` writes `buildwhy-report.html` in the current directory, or,
if that can't be written, in the build directory or your home directory, and
prints where it went. With `-o` you pick the place, and `--open` opens the
page in your browser. A file of that name that isn't an earlier report is
never overwritten unless you name it with `-o`.

The page is one file with no outside scripts or fonts, so it opens offline
and can be kept as a CI artifact. It has:

- a 3D graph of headers, object files and targets (2D is one click away).
  Node size is compile time (for a header, the time to recompile everything
  that includes it), and a red ring marks what the next build will redo. Drag
  to turn it, scroll to zoom, and click a node (or search for it) to fly to it
  with everything it touches lit up. The panel next to the graph lists what
  the node is linked to, costliest first, and each row opens to show the next
  level down (a header's targets, then their object files). Click a row to
  jump to that node. With nothing picked, the panel shows the whole build:
  wall and CPU time, then every target, slowest first, opening down to its
  files and their headers. The biggest nodes carry their times as labels. Esc
  or "Reset view" goes back.
- a timeline of the last build, one row per parallel job
- bar charts of the headers that cost the most to touch and to parse
- what to fix first (see below)
- the `why` causes and the notes from all three reports

On big projects the graph keeps the 400 slowest object files and the 60
costliest headers. `--graph-objects` and `--graph-headers` change that. Past
150 nodes the page also starts with each target's object files folded into
the target (click a target to open it, or untick "Group object files by
target"), stops spinning, and only redraws when something moves, so it stays
smooth on machines without a GPU.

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

With presets, put the launchers in `cacheVariables` of your configure
preset (or in a preset of your own in `CMakeUserPresets.json`). `buildwhy`
has to be on the `PATH` of the build, or give its full path:

```json
{
  "version": 3,
  "configurePresets": [
    {
      "name": "dev-timing",
      "inherits": "dev",
      "cacheVariables": {
        "CMAKE_C_COMPILER_LAUNCHER": "buildwhy;record",
        "CMAKE_CXX_COMPILER_LAUNCHER": "buildwhy;record",
        "CMAKE_C_LINKER_LAUNCHER": "buildwhy;record",
        "CMAKE_CXX_LINKER_LAUNCHER": "buildwhy;record"
      }
    }
  ]
}
```

```sh
cmake --preset dev-timing
cmake --build --preset dev-timing -j8   # or a build preset that points at it
buildwhy --preset dev-timing time
```

If you already use a launcher like ccache, put it after `record`:
`"buildwhy;record;ccache"`. The linker launcher needs CMake 3.21 or newer;
without it you still get compile times. Delete `.buildwhy_log` to start
over.

### Presets

`--preset` reads `CMakePresets.json` and `CMakeUserPresets.json` in the
current directory, including files they `include`. The name can be a
configure preset or a build preset; for a build preset buildwhy follows its
`configurePreset`. The build directory is the preset's `binaryDir`, found
through `inherits` like CMake does, with `${sourceDir}`, `${presetName}`,
`${fileDir}`, `$env{...}` and the other macros expanded. `condition` is
ignored, and a preset without a `binaryDir` needs `-C` instead.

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
| `src/presets.rs` | `--preset`: the build dir from CMakePresets.json |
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
