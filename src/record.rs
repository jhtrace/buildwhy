//! `buildwhy record`: build times for Make builds.
//!
//! Make doesn't keep a log like `.ninja_log`, so buildwhy can sit in front
//! of the compiler and linker as a CMake launcher and write one itself:
//!
//! ```sh
//! cmake -G "Unix Makefiles" -B build \
//!   -DCMAKE_CXX_COMPILER_LAUNCHER="buildwhy;record" \
//!   -DCMAKE_CXX_LINKER_LAUNCHER="buildwhy;record"
//! ```
//!
//! Each finished step adds a line to `.buildwhy_log` in the build dir:
//! `build_start_ms <tab> start_ms <tab> end_ms <tab> output`, all in
//! milliseconds since 1970. The build start comes from
//! `CMakeFiles/Progress/count.txt`, which CMake's makefiles create anew at
//! the start of every `make` run, so lines from one build share it.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::build_log::{BuildLog, LogEntry, MAX_MS};
use crate::paths;

pub const LOG_FILE: &str = ".buildwhy_log";

/// Run `command`, then note how long it took. Returns its exit code.
/// Recording is best effort: if it fails the build carries on as if
/// buildwhy wasn't there.
pub fn run(command: &[String]) -> i32 {
    let Some((program, args)) = command.split_first() else {
        eprintln!("buildwhy record: no command given");
        return 2;
    };
    let start = SystemTime::now();
    let status = match Command::new(program).args(args).status() {
        Ok(status) => status,
        Err(e) => {
            eprintln!("buildwhy record: couldn't run `{program}`: {e}");
            return 127;
        }
    };
    if status.success() {
        let _ = save(args, start, SystemTime::now());
    }
    status.code().unwrap_or(1)
}

fn save(args: &[String], start: SystemTime, end: SystemTime) -> Option<()> {
    let output = output_arg(args)?;
    let cwd = std::env::current_dir().ok()?;
    let build_dir = find_build_dir(&cwd)?;
    let output = relative_output(&build_dir, &cwd.join(output))?;
    let build_start = std::fs::metadata(build_dir.join("CMakeFiles/Progress/count.txt"))
        .and_then(|m| m.modified())
        .map(epoch_ms)
        .unwrap_or(0);
    let line = format!(
        "{build_start}\t{}\t{}\t{output}\n",
        epoch_ms(start),
        epoch_ms(end)
    );
    let path = build_dir.join(LOG_FILE);
    // Don't write through a symlink someone left in the build dir.
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return None;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path).ok()?;
    // One write per line, so lines from parallel jobs don't get mixed up.
    file.write_all(line.as_bytes()).ok()
}

/// The value of the last `-o <file>` or `-o<file>` argument.
fn output_arg(args: &[String]) -> Option<&str> {
    let mut found = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-o" {
            found = iter.next().map(String::as_str);
        } else if let Some(value) = arg.strip_prefix("-o")
            && !value.is_empty()
        {
            found = Some(value);
        }
    }
    found
}

/// The closest directory at or above `dir` with a CMakeCache.txt.
fn find_build_dir(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|d| d.join("CMakeCache.txt").is_file())
        .map(Path::to_path_buf)
}

/// The output relative to the build dir, the way the makefiles name it.
/// None for a name that would break the log's format.
fn relative_output(build_dir: &Path, output: &Path) -> Option<String> {
    let output = paths::clean(output);
    let name = output
        .strip_prefix(build_dir)
        .unwrap_or(&output)
        .to_str()?
        .to_string();
    if name.contains(['\t', '\n', '\r']) {
        return None;
    }
    Some(name)
}

fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Read `.buildwhy_log`. Lines that don't parse (say, from an interrupted
/// write) are skipped.
pub fn parse(text: &str) -> BuildLog {
    let mut builds: BTreeMap<u64, Vec<(u64, u64, String)>> = BTreeMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [build, start, end, output] = fields[..] else {
            continue;
        };
        let (Ok(build), Ok(start), Ok(end)) = (build.parse(), start.parse(), end.parse()) else {
            continue;
        };
        builds
            .entry(build)
            .or_default()
            .push((start, end, output.to_string()));
    }

    let mut log = BuildLog::default();
    for (_, mut steps) in builds {
        steps.sort_by_key(|(start, end, _)| (*end, *start));
        let first = steps.iter().map(|(start, _, _)| *start).min().unwrap_or(0);
        let run: Vec<LogEntry> = steps
            .into_iter()
            .map(|(start, end, output)| LogEntry {
                start_ms: start - first,
                end_ms: end.max(start) - first,
                // Every line is its own step.
                hash: output.clone(),
                output,
            })
            .filter(|e| e.end_ms <= MAX_MS)
            .collect();
        if !run.is_empty() {
            log.runs.push(run);
        }
    }
    log
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_output_argument() {
        assert_eq!(
            output_arg(&strings(&["c++", "-c", "a.cpp", "-o", "a.o"])),
            Some("a.o")
        );
        assert_eq!(output_arg(&strings(&["cc", "-oa.o", "-c", "a.c"])), Some("a.o"));
        assert_eq!(output_arg(&strings(&["ar", "qc", "liba.a", "a.o"])), None);
        assert_eq!(output_arg(&strings(&["cc", "-o"])), None);
    }

    #[test]
    fn output_relative_to_build_dir() {
        let build = Path::new("/p/build");
        assert_eq!(
            relative_output(build, Path::new("/p/build/lib/CMakeFiles/s.dir/s.cpp.o")).as_deref(),
            Some("lib/CMakeFiles/s.dir/s.cpp.o")
        );
        assert_eq!(
            relative_output(build, Path::new("/p/build/lib/../app")).as_deref(),
            Some("app")
        );
        assert_eq!(
            relative_output(build, Path::new("/elsewhere/x")).as_deref(),
            Some("/elsewhere/x")
        );
        assert_eq!(relative_output(build, Path::new("/p/build/a\tb")), None);
    }

    #[test]
    fn groups_lines_by_build() {
        let log = parse(
            "1000\t1010\t1300\ta.o\n\
             1000\t1005\t1200\tb.o\n\
             garbage\n\
             1000\t1300\t1400\tapp\n\
             5000\t5001\t5101\ta.o\n\
             1000\t1",
        );
        assert_eq!(log.runs.len(), 2);
        let first = &log.runs[0];
        assert_eq!(first.len(), 3);
        assert_eq!(
            (first[0].output.as_str(), first[0].start_ms, first[0].end_ms),
            ("b.o", 0, 195)
        );
        assert_eq!(
            (first[2].output.as_str(), first[2].start_ms, first[2].end_ms),
            ("app", 295, 395)
        );
        assert_eq!(log.latest_durations()["a.o"], 100);
    }

    #[test]
    fn drops_impossible_times() {
        let log = parse("1\t1000\t1100\ta.o\n1\t1000\t18446744073709551615\tb.o\n");
        assert_eq!(log.runs.len(), 1);
        assert_eq!(log.runs[0].len(), 1);
        assert_eq!(log.runs[0][0].output, "a.o");
        assert!(parse("1\t0\t18446744073709551615\tb.o\n").runs.is_empty());
    }
}
