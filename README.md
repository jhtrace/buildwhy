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

buildwhy is a command line tool for C and C++ projects built with CMake. It
times a clean build in a separate directory, then tells you which targets,
`#include` lines and templates the build spends its time on, and how much
sooner the build would end if you fixed each one. Your CMakeLists.txt,
presets and build settings stay as they are.

```sh
buildwhy measure --preset dev --includes --duplicates --html
```

## At a glance

A clean Debug build of [fmt](https://github.com/fmtlib/fmt) 11.1.4 with its
tests (GCC 13.3, Unix Makefiles, 4 cores), measured with buildwhy 0.1.11:

| | Measured |
| --- | --- |
| Clean build | 27.4 s wall time, 1 min 32 s of CPU time, 72 steps |
| Parsing headers | 98% of the 120.5 MB the compiler reads comes from headers, about 32 s of CPU time |
| Costliest include line | `#include "gtest-extra.h"` in 18 test files. Without it the build would end about 2.4 s sooner |
| Code the linker throws away | 41% of the object code is extra copies of templates and inline functions. Without them the build would end about 5.5 s sooner |
| Critical path | 11.5 s, even with unlimited cores (gtest, then test-main, then format-test) |
| Time for the whole run | 2 min 40 s, including the build itself, the probe compiles, includes and duplicates |

The "sooner" numbers come from replaying the real build log with the change
applied, not from adding up CPU time. They are estimates; see
[how close they get](#how-much-sooner-the-build-ends).

<p align="center">
  <img src="docs/images/graph.webp" alt="The dependency graph of fmt's build turning, then flying to include/fmt/format.h and listing the 22 targets that include it" width="100%">
</p>

*The dependency graph from `buildwhy html`: targets in cyan, object files in
violet, headers in amber, sized by compile time. Picking `format.h` lights up
the 22 targets that include it.*

## What it tells you

| Command | Question it answers |
| --- | --- |
| `buildwhy measure` | How long does a clean build take, and what bounds it? Builds from scratch in a separate directory next to your usual one. |
| `buildwhy includes` | Which `#include` lines make the compiler read the most code, how much sooner the build would end without each, and who added it (git blame, CODEOWNERS). |
| `buildwhy duplicates` | Which templates and inline functions get compiled again in many files, only for the linker to drop the copies. |
| `buildwhy full --probe` | Where the time goes inside the slowest files (parsing, templates, code generation, debug info) and what precompiled headers would save. |
| `buildwhy why` | Why the next build is going to rebuild things, grouped by what changed. |
| `buildwhy html` | All of the above as one offline HTML page with the 3D graph and a build timeline. |

## Supported platforms

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Prebuilt binary | x86_64, aarch64 (static) | Apple silicon, Intel | x86_64 |
| Tested in CI | yes | yes | no |
| `why`, `time`, `headers`, `full`, `measure`, `html` | yes | yes | untested |
| `includes` | yes | yes | untested |
| `duplicates` | yes | no (needs ELF objects) | no |

- Build systems: CMake with Ninja or Unix Makefiles, with or without
  `CMakePresets.json`.
- Compilers: GCC and clang. MSVC is not supported.
- Ninja builds need `ninja` on the `PATH`; `duplicates` needs `nm`; the
  blame columns need `git`.

## Quick start

Install a prebuilt binary (Linux x86_64 shown, [other platforms](#installing)):

```sh
curl -LO https://github.com/jhtrace/buildwhy/releases/latest/download/buildwhy-x86_64-unknown-linux-musl.tar.gz
tar xzf buildwhy-x86_64-unknown-linux-musl.tar.gz
mkdir -p ~/.local/bin && install -m 755 buildwhy-x86_64-unknown-linux-musl/buildwhy ~/.local/bin/
```

Then, from your project's source directory:

```sh
buildwhy measure --preset dev --includes --duplicates --html
```

Use the name of your configure preset, or leave out `--preset` for CMake's
defaults. With a preset the build goes next to the preset's build directory
(`build/dev` becomes `build/dev-buildwhy`), otherwise to
`~/.cache/buildwhy/measure-<project>`. buildwhy prints the path at the end so
you can delete it.

## An example: fmt

The run behind the numbers above:

```sh
git clone https://github.com/fmtlib/fmt && cd fmt && git checkout 11.1.4
buildwhy measure --probe --includes --duplicates --html -- -G "Unix Makefiles" -DCMAKE_BUILD_TYPE=Debug
```

The start of the report:

```console
What bounds a full build?
-------------------------
72 steps, 27.4 s wall time, 1m 32s CPU time. At most 4 steps at once (4 cores here), 3.4 on average.

Critical path: with unlimited jobs the build would still take 11.5 s, for this chain of targets.

  Target       Slowest compile    Link  Slowest file
  -----------  ---------------  ------  ----------------------------------------------------
  gtest                  3.9 s    0 ms  test/gtest/CMakeFiles/gtest.dir/gmock-gtest-all.cc.o
  test-main             790 ms    0 ms  test/CMakeFiles/test-main.dir/gtest-extra.cc.o
  format-test            6.7 s  190 ms  test/CMakeFiles/format-test.dir/format-test.cc.o
```

The `#include` lines that hold up the build the most:

```console
  Where                         Include                                           Files     Code  Parse time  Build ends sooner
  ----------------------------  ------------------------------------------------  -----  -------  ----------  -----------------
  18 source files               #include "gtest-extra.h"  // EXPECT_THROW_MSG        18  27.8 MB       7.4 s              2.4 s
  13 source files               #include "gtest/gtest.h"                             13  22.7 MB       6.1 s              2.1 s
  test/gtest-extra.h:16         #include "gmock/gmock.h"                             14  17.9 MB       4.8 s              1.7 s
  include/fmt/os.h:11           #include "format.h"                                  21  19.0 MB       5.1 s              1.2 s
  include/fmt/format.h:44       #  include <cmath>    // std::signbit                41  12.1 MB       3.2 s             951 ms
```

And the code the linker throws away, by template:

```console
  Code                                   Kind               Instances  Most copies  Thrown away  CPU time  Build ends sooner
  -------------------------------------  -----------------  ---------  -----------  -----------  --------  -----------------
  fmt::v11::detail::do_write_float       function template         14           25       559 KB     2.7 s             635 ms
  fmt::v11::detail::write_padded         function template        166           28       422 KB     2.0 s             461 ms
  fmt::v11::detail::write_significand    function template         46           27       188 KB    907 ms             198 ms
  fmt::v11::detail::format_float         function template          3           27       155 KB    747 ms             176 ms
```

What that says about this build:

- The top three include lines are in the tests: `gtest-extra.h` brings in
  all of gmock and gtest. In the library itself, `include/fmt/os.h` pulls in
  all of `format.h` on line 11.
- `do_write_float` is compiled again in up to 25 object files. An `extern
  template` in the header and one explicit instantiation in a .cpp file
  would leave one copy.
- More cores won't help much past a point: even with unlimited jobs the
  chain gtest, test-main, format-test takes 11.5 s.

The same run with `--html` writes one page with the graph above and these
sections, among others:

![Include lines that cost the most, with how much sooner the build would end and who added each line](docs/images/includes.png)

![Code the linker throws away, by template](docs/images/duplicates.png)

![Timeline of the build, one row per parallel job](docs/images/timeline.png)

![Full build section: critical path and suggestions with the time each saves](docs/images/full-build.png)

These numbers are from one machine and will differ on yours. The savings are
estimates from a model of the build, see [Limitations](#limitations).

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

### Full builds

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
cmake --preset dev -DCMAKE_EXPORT_COMPILE_COMMANDS=ON   # plus the launchers with Make, see below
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

### Which includes cost the most

Most of a C++ build is often spent parsing the same headers again and again.
`buildwhy includes` finds the `#include` lines responsible, without changing
any build settings:

```console
$ buildwhy includes --preset dev
Over a full build the compiler reads 8.1 MB of code for 5 files. 100% of it comes from headers.
Parsing takes about 224 ms per MB here (timed on 5 files), so that is about 1.8 s of CPU time
before any code is generated.

  Where                    Include                   Files    Code  Parse time
  -----------------------  ------------------------  -----  ------  ----------
  4 source files           #include "demo/store.h"       4  6.5 MB       1.5 s
  include/demo/config.h:2  #include <regex>              5  5.8 MB       1.3 s
  include/demo/store.h:4   #include "demo/config.h"      4  4.2 MB      936 ms
  include/demo/store.h:2   #include <map>                4  1.8 MB      407 ms
```

It runs the preprocessor (`-E`) on every file in `compile_commands.json`,
with the build's own flags, and follows the line markers in its output to see
how much code each include line brought into each file. A header that a file
already included costs nothing the second time, so the cost goes to the line
that included it first. The same include in several source files is one row;
lines in headers get a row each, since one line in a widely used header can
cost more than everything else.

The amount of code is turned into time by compiling a few files with
`-fsyntax-only` and timing them (`--timed-files`, 8 by default). That is an
average: template-heavy code parses slower than plain declarations. The usual
fixes are to forward-declare classes that a header only uses by pointer or
reference, and to move includes that only the implementation needs into the
.cpp files.

It works with GCC and clang and needs `compile_commands.json`
(`-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`, which doesn't change what gets built),
or run it as part of a measured build: `buildwhy measure --preset dev
--includes`. Generated headers have to exist, so build once first. Like
`--probe`, it runs the build's compile commands, so only use it on a build
you trust. `buildwhy html --includes` adds the same list to the HTML page.

#### How much sooner the build ends

Parse time is CPU time. With several jobs, what matters is whether the build
has to wait for those files. Taking 4 s off a file that runs next to a slower
one saves nothing; taking 1 s off the file the rest of the build waits for
saves the whole second. So when the build directory has the log of a full
build (always the case with `measure --includes`), buildwhy replays that
build for each candidate line, with the same number of jobs and the order
make or Ninja would use, and the line's parse time taken off every file it
is in. The table gets a "Build ends sooner" column and is sorted by it. On
fmt (4 jobs, Make):

```console
  Where                         Include                    Files     Code  Parse time  Build ends sooner
  ----------------------------  -------------------------  -----  -------  ----------  -----------------
  18 source files               #include "gtest-extra.h"     18  27.8 MB      10.4 s              3.2 s
  13 source files               #include "gtest/gtest.h"      13  22.7 MB       8.4 s              2.6 s
  test/gtest-extra.h:16         #include "gmock/gmock.h"      14  17.9 MB       6.7 s              2.2 s
  include/fmt/os.h:11           #include "format.h"           21  19.0 MB       7.1 s              1.8 s
  2 source files                #include "fmt/std.h"           2   3.2 MB       1.2 s             956 ms
  9 source files                #include "fmt/os.h"            9   9.4 MB       3.5 s             913 ms
```

`fmt/std.h` brings in a third of the code `fmt/os.h` does, but it is in the
files the build waits for, so fixing it pays about as much.

How close is it? We checked on that fmt build by adding include lines and
timing real clean builds (three runs each, 36.4 s without changes):

| Added | Real build | Predicted |
| --- | --- | --- |
| a 16 MB header in `test/gtest-extra.h` (18 files) | 1.3 s slower | 1.8 s |
| 12 MB of generated code in `format-test.cc` (on the critical path) | 10.7 s slower | 4.7 s |
| the same in `assert-test.cc` | 6.4 s slower | 4.4 s |

Given the real time each file took, the replay alone came within 10 to 35%
(it tends to be a little high). Most of the error is in turning code size
into time: the generated code took four times longer than the average the
tool measured, because a file's own code can be much slower or faster to
compile than the headers it was timed on. Read the column as a ranking and a
rough size, not a promise. Savings of different lines don't add up, since
after one fix other files may become the ones the build waits for.

#### Who added them

When the source directory is a git repository, each line also gets the
commit that last changed it, from `git blame`: date, commit and author. For
an include in several source files it is the most recent of them. If the
repository has a CODEOWNERS file (at the top, in `.github/`, `docs/` or
`.gitlab/`), the owners of the file are listed too. On fmt:

```console
  Where                         Header                    Added       Commit      Author
  ----------------------------  ------------------------  ----------  ----------  ------------------
  18 source files               test/gtest-extra.h        2022-09-29  ad91cab374  Vladislav Shchapov
  include/fmt/os.h:11           include/fmt/format.h      2024-06-16  febd8ed5fe  Victor Zverovich
  include/fmt/format.h:44       c++/13/cmath              2024-11-03  56ce41ef63  Victor Zverovich
```

So it is easy to see whether a cost is old or came in recently, and whom
to ask about it. A line that was moved or reformatted shows that commit,
not the one that first added it (`git log -L` follows it further back).

### Code the linker throws away

A template used in a header, or an inline function, is compiled again in
every file that uses it. The linker keeps one copy and drops the others, but
each one took time to compile. `buildwhy duplicates` reads the object files
with `nm`, counts the copies, and groups them by template:

```console
$ buildwhy measure --duplicates
The 50 object files define 10.2 MB of code and data. 4.2 MB of it (41%) are extra copies of
templates and inline functions that other files compile too. The linker keeps one copy and drops
the rest. Generating code takes about 6.8 ms per KB here (timed on 5 files), so the copies cost
about 28.7 s of CPU time. Replaying the last build (4 jobs) without any of them, it would end
7.5 s sooner.

  Code                                Kind               Instances  Most copies  Thrown away  CPU time  Build ends sooner
  ----------------------------------  -----------------  ---------  -----------  -----------  --------  -----------------
  fmt::v11::detail::do_write_float    function template         14           25       559 KB     3.8 s             892 ms
  fmt::v11::detail::write_padded      function template        166           28       422 KB     2.9 s             665 ms
  fmt::v11::detail::format_float      function template          3           27       155 KB     1.1 s             221 ms
  fmt::v11::detail::format_dragon     inline                     1           27        71 KB     485 ms            120 ms
```

That is fmt's Debug build with its tests. The fix for a template is an
`extern template` declaration in the header, so other files stop compiling
it, and one explicit instantiation in a .cpp file. For a big inline
function, move its body into a .cpp file. Only do it for your own templates,
or standard ones used with your own types.

Bytes become time by compiling a few files twice, once in full and once with
`-fsyntax-only`; the difference is the time spent generating code. To check
the estimate, we added `extern template` for `format_float<double>` and
`format_float<long double>` to fmt. That removed 122 KB of copies from the
objects, and the sum of all compile times went down by 1.2 to 1.9 s (two
runs, each file timed on its own). The table above says 1.1 s, so the
estimate is in the right range and probably a little low. In optimized
builds many small copies are inlined away, so expect less there.

It needs `nm`, a finished build and `compile_commands.json`, and reads ELF
object files only (Linux and most other Unix systems). macOS object files
don't carry the symbol sizes it needs. `buildwhy html --duplicates` adds a section to the
HTML page.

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
- the full-build section: critical path and suggestions with their savings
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

- **full**: the build log plus the target graph (`CMakeFiles/Makefile2` with
  Make, the link statements in `build.ninja` with Ninja), replayed with list
  scheduling: whenever a job is free, the ready step that started first in
  the real build goes next.

Without `--probe`, buildwhy never runs your build commands. The only things
it runs are `ninja -n` (a dry run) and `ninja -t deps`. `buildwhy record`
runs the one command make hands it, nothing else. With `--probe` it runs the
compile commands from `compile_commands.json` (directly, not through a
shell), with the output sent to a temporary directory, and only those that
start with the compiler named in `CMakeCache.txt`. Compiler flags can still
load plugins or run other programs, so only use `--probe` on a build
directory you would build yourself.

## Limitations

- Ninja only reports the first reason per step, so a step listed under one
  cause can be affected by another one too.
- When `build.ninja` is out of date, a dry run can't see past the CMake step.
  Build once and run `buildwhy why` again.
- Telling builds apart in `.ninja_log` is a guess based on timestamps, and it
  can get confused right after Ninja compacts the log.
- In `why` and `headers`, time estimates are CPU time from the previous run,
  not a wall clock prediction.
- Per-header parse times from the build itself need clang's `-ftime-trace`.
  With GCC, `full --probe` measures them by compiling the headers on their
  own, which counts a header's own includes too. MSVC isn't supported.
- Savings are estimates from a model of the build, not promises. Checked
  against real clean builds of abseil-cpp and cppcheck (GCC 13, Make, 4
  cores), the debug info estimate was off by 25 to 40% (in both directions)
  and the Ninja estimate was low by up to 40%, so two suggestions of similar
  size can come out in the wrong order. Try a change in a real clean build
  before you commit to it.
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
| `src/rebuild.rs`, `timing.rs`, `headers.rs` | the why, time and headers reports |
| `src/fullbuild.rs` | the full-build report and its suggestions |
| `src/measure.rs` | `buildwhy measure`: a clean build in a separate directory |
| `src/includes.rs` | `buildwhy includes`: the cost of each `#include` line |
| `src/duplicates.rs` | `buildwhy duplicates`: copies of code the linker drops |
| `src/blame.rs` | `git blame` and CODEOWNERS for the include lines |
| `src/targets.rs`, `schedule.rs` | target graph, critical path and build replay |
| `src/probe.rs`, `compdb.rs`, `settings.rs` | `--probe`, compile_commands.json, build settings |
| `src/render.rs` | text and Markdown output |
| `src/html.rs`, `report.html` | the HTML report and its page template |
| `src/paths.rs` | path helpers |

`cargo test` runs the unit tests, plus end-to-end tests that build a small
CMake project with Ninja and with Make when those are installed.

## License

MIT
