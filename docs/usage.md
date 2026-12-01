# Usage

Run it from a CMake build directory, pass the directory with `-C`, or run it
from the source directory with `--preset <name>` if you build with
`cmake --preset`. It reads the generator from `CMakeCache.txt`, so Ninja and Unix Makefiles builds
work the same way. Without a subcommand you get all the reports.

```sh
buildwhy                  # everything
buildwhy why              # what will rebuild and why (builds nothing)
buildwhy why -v           # same, with every affected file listed
buildwhy time             # the last build: slowest steps, time per target
buildwhy headers          # headers ranked by recompile cost and parse time
buildwhy full             # what bounds a full build, and what would help
buildwhy full --probe     # same, with header, PCH and debug info costs measured
buildwhy includes         # which #include lines make the compiler read the most
buildwhy duplicates       # templates and inline functions the linker throws away
buildwhy html             # everything as one HTML page with pictures
```

For example, after touching a header in fmt:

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

The longer reports have pages of their own: [includes](includes.md),
[duplicates](duplicates.md), and [Make builds](make.md) for timing builds
that use make.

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

## Full builds

The quickest way, with nothing to set up and nothing changed in the project:

```sh
cd your-project
buildwhy measure --preset dev --probe
```

`measure` configures a separate build directory with the same preset, passing
the `buildwhy record` launchers and `CMAKE_EXPORT_COMPILE_COMMANDS` as `-D`
options, builds it from scratch, and prints the report
below. Your source tree, `CMakePresets.json` and usual build directory are not
touched. The build goes next to the preset's build directory (`build/dev`
becomes `build/dev-buildwhy`), or to `~/.cache/buildwhy/measure-<project>`
when there is no preset or it has no `binaryDir`; `--out <dir>` picks another
place. buildwhy prints the path at the end so you can delete it. It only ever
empties a directory an earlier `measure` made. Without `--preset` it
configures the source directory with CMake's defaults. `-j` sets the number of
jobs, `--html` also writes the HTML page into the build directory, and
anything after `--` goes to the configure step
(`buildwhy measure --preset dev -- -DBUILD_TESTING=OFF`).

A launcher the project already sets (in the preset or in the environment) runs
after `buildwhy record`, so a wrapper that runs the compiler in a container
keeps working. A compiler cache like ccache is left out, so that every file is
really compiled. Builds that run in a container usually see only the source
tree, which is why the build directory goes next to your usual one; if the
build can't find its directory there either, pass `--out` with a directory the
container sees.

It builds with one job per core, but no more than one per 2 GB of free memory,
since a compiler that runs out of memory gets killed (`g++: internal compiler
error: Killed`). `-j` sets the number yourself. If the build fails part way,
the other targets are still built (`make -k`, `ninja -k 0`) and the report
and HTML page cover the steps that finished; buildwhy then exits with an
error.

If you'd rather use your own build, `buildwhy full` looks at the last build in
the log and assumes it was a full one (it tells you when it wasn't). So build
from an empty build directory first, then run it:

```sh
rm -rf build
cmake --preset dev -DCMAKE_EXPORT_COMPILE_COMMANDS=ON   # plus the launchers with Make, see make.md
cmake --build --preset dev -j
buildwhy --preset dev full --probe
```

From the build log and the target graph it reports:

- wall time against CPU time, and how much of the build ran with how many
  jobs at once
- stretches where only one step was running, and which step that was
- the critical path: the chain of targets that bounds the build even with
  unlimited cores. Make starts a target only once every target it depends on
  is completely built; Ninja only makes the link wait. The report knows which
  one you use.

`--probe` also compiles a few files again with the build's own flags (from
`compile_commands.json`), so it works the same with GCC and clang:

- for a sample of files (the slowest, and some spread over the rest): front
  end, template and back end time (GCC `-ftime-report`, clang
  `-ftime-trace`), and how much faster each one compiles with `-g0`
- for the targets with the most compile time: the headers most of their files
  include, how long they take to parse, and how long a precompiled header of
  them takes to build and to load

The probe writes only to a temporary directory and leaves out the flags that
write dependency files, so the build directory stays as it was. On a big
project it takes a few minutes: about three compiles of each sample file and
a few dozen short ones per target. `--probe-files` and `--probe-targets`
change how many.

Each suggestion comes with the wall time it would save. buildwhy gets that
number by replaying the build log as a schedule, with the same number of
jobs and the generator's ordering, once as it was and once with the change
(more jobs, Ninja instead of Make, files made faster by a precompiled header,
files merged into unity batches, compiles without debug info). The report
shows how long the plain replay takes next to the real build, so you can see
how close the model is. With Make the replay misses the time make spends
between targets, which is why the Ninja estimate is compared with the real
build instead.

Some suggestions have no number, because nothing was measured for them: a
faster linker, turning off LTO in development builds, and a compiler cache
(which doesn't help the very first build, only the ones after it).

## HTML report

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
- the full-build section: critical path and suggestions with their savings
- bar charts of the headers that cost the most to touch and to parse
- [what to fix first](#what-to-fix-first)
- the `why` causes and the notes from all three reports

On big projects the graph keeps the 400 slowest object files and the 60
costliest headers. `--graph-objects` and `--graph-headers` change that. Past
150 nodes the page also starts with each target's object files folded into
the target (click a target to open it, or untick "Group object files by
target"), stops spinning, and only redraws when something moves, so it stays
smooth on machines without a GPU.

## What to fix first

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

## What `why` can tell apart

- a header, source file, generated file or CMake file that changed
- compile or link commands that changed (flags, defines, build type, compiler)
- outputs that don't exist yet
- steps with no entry in `.ninja_log` (first build, deleted log, interrupted build)
- missing header dependency info
- `build.ninja` being out of date, so CMake runs first
- a source file that is gone and that nothing generates

Archives and links that only rerun because their inputs changed are counted
separately, so the list stays short.

## Presets

`--preset` reads `CMakePresets.json` and `CMakeUserPresets.json` in the
current directory, including files they `include`. The name can be a
configure preset or a build preset; for a build preset buildwhy follows its
`configurePreset`. The build directory is the preset's `binaryDir`, found
through `inherits` like CMake does, with `${sourceDir}`, `${presetName}`,
`${fileDir}`, `$env{...}` and the other macros expanded. `condition` is
ignored, and a preset without a `binaryDir` needs `-C` instead.

## Parse times with clang

```sh
cmake -G Ninja -B build -DCMAKE_CXX_COMPILER=clang++ -DCMAKE_CXX_FLAGS=-ftime-trace
cmake --build build
buildwhy headers -C build
```

## In CI

```sh
buildwhy -C build --format md >> "$GITHUB_STEP_SUMMARY"
```
