# How it works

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
