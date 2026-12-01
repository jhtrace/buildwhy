# Example: fmt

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
[how close they get](includes.md#how-much-sooner-the-build-ends).

<p align="center">
  <img src="images/graph.webp" alt="The dependency graph of fmt's build turning, then flying to include/fmt/format.h and listing the 22 targets that include it" width="100%">
</p>

*The dependency graph from `buildwhy html`: targets in cyan, object files in
violet, headers in amber, sized by compile time. Picking `format.h` lights up
the 22 targets that include it.*

## The run

The run behind these numbers:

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

The same run with `--html` writes one HTML page with the 3D dependency graph
and these sections, among others:

![Include lines that cost the most, with how much sooner the build would end and who added each line](images/includes.png)

![Code the linker throws away, by template](images/duplicates.png)

![Timeline of the build, one row per parallel job](images/timeline.png)

![Full build section: critical path and suggestions with the time each saves](images/full-build.png)

These numbers are from one machine and will differ on yours. The savings are
estimates from a model of the build, see [Limitations](how-it-works.md#limitations).
