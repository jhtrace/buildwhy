# Code the linker throws away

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
