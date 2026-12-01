//! buildwhy: explains why a CMake build rebuilds, where the time goes, and
//! which headers cost the most. Works with the Ninja and Unix Makefiles
//! generators.
//!
//! `build_dir` finds the build and its generator, and `presets` reads
//! CMakePresets.json for `--preset`. For Ninja, the parsers for
//! ninja's files are `ninja_log`, `explain` and `deps`. For Make, `make`
//! reads CMake's makefiles (with the help of `makefile`) and `record` keeps
//! build times. `trace` reads clang's -ftime-trace files. Files from the
//! build dir are read with `files`. The three reports are in `rebuild`,
//! `timing` and `headers`. `includes` ranks `#include` lines by the code
//! they bring in, and `duplicates` finds code the linker throws away.

#![forbid(unsafe_code)]

pub mod advice;
pub mod blame;
pub mod build_dir;
pub mod build_log;
pub mod compdb;
pub mod deps;
pub mod duplicates;
pub mod explain;
pub mod files;
pub mod fullbuild;
pub mod headers;
pub mod html;
pub mod includes;
pub mod make;
pub mod makefile;
pub mod measure;
pub mod ninja;
pub mod ninja_log;
pub mod paths;
pub mod presets;
pub mod probe;
pub mod rebuild;
pub mod record;
pub mod render;
pub mod schedule;
pub mod settings;
pub mod targets;
pub mod timing;
pub mod trace;
