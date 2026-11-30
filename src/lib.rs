//! buildwhy: explains why a CMake + Ninja build rebuilds, where the time
//! goes, and which headers cost the most.
//!
//! Parsers for ninja's files live in `ninja_log`, `explain`, `deps` and
//! `trace`. The three reports are in `rebuild`, `timing` and `headers`.

#![forbid(unsafe_code)]

pub mod deps;
pub mod explain;
pub mod headers;
pub mod ninja;
pub mod ninja_log;
pub mod paths;
pub mod rebuild;
pub mod render;
pub mod timing;
pub mod trace;
