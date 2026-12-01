# Which includes cost the most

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

## How much sooner the build ends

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

## Who added them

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
