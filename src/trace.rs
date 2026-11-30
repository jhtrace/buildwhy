//! Reader for clang `-ftime-trace` JSON files.
//!
//! Each `Source` event is the time clang spent parsing one included file,
//! including everything that file includes in turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{files, render};

#[derive(Debug, Default, Clone)]
pub struct TraceSummary {
    pub file: PathBuf,
    /// Header path -> parse time in microseconds.
    pub source_us: HashMap<PathBuf, u64>,
}

/// Returns `None` if the text is not a clang time trace.
///
/// Older clang writes each `Source` event as one complete event (`"ph":"X"`
/// with a `dur`). Clang 19 and newer write a begin event (`"ph":"b"`) and an
/// end event (`"ph":"e"`) with the same `id` instead.
pub fn parse(file: &Path, text: &str) -> Option<TraceSummary> {
    let json: Value = serde_json::from_str(text).ok()?;
    let events = json.get("traceEvents")?.as_array()?;
    let mut summary = TraceSummary {
        file: file.to_path_buf(),
        source_us: HashMap::new(),
    };
    // Begin events waiting for their end event: id -> (header, start time).
    let mut open: HashMap<u64, (PathBuf, u64)> = HashMap::new();

    for event in events {
        if event.get("name").and_then(Value::as_str) != Some("Source") {
            continue;
        }
        let phase = event.get("ph").and_then(Value::as_str).unwrap_or("");
        let time = event.get("ts").and_then(Value::as_u64).unwrap_or(0);
        let id = event.get("id").and_then(Value::as_u64);
        let header = event
            .pointer("/args/detail")
            .and_then(Value::as_str)
            .map(|h| crate::paths::clean(Path::new(h)));

        match (phase, header, id) {
            ("X", Some(header), _) => {
                let duration = event.get("dur").and_then(Value::as_u64).unwrap_or(0);
                add_time(&mut summary, header, duration);
            }
            ("b", Some(header), Some(id)) => {
                open.insert(id, (header, time));
            }
            ("e", _, Some(id)) => {
                if let Some((header, start)) = open.remove(&id) {
                    add_time(&mut summary, header, time.saturating_sub(start));
                }
            }
            _ => {}
        }
    }
    Some(summary)
}

/// Normally there is one event per header (include guards), but a header
/// without guards shows up every time it's included, so times are added.
fn add_time(summary: &mut TraceSummary, header: PathBuf, us: u64) {
    let total = summary.source_us.entry(header).or_default();
    // Saturating, since the times come straight from the file.
    *total = total.saturating_add(us);
}

/// Find and parse all clang time traces under `dir`.
///
/// Clang writes `foo.cpp.json` next to `foo.cpp.o`, so we only look at JSON
/// files that have an object file beside them. Symlinked directories are not
/// followed.
pub fn find_traces(dir: &Path) -> Vec<TraceSummary> {
    let mut traces = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(current) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                dirs.push(path);
            } else if file_type.is_file()
                && is_trace_candidate(&path)
                && let Some(trace) = read_trace(&path)
            {
                traces.push(trace);
            }
        }
    }
    traces.sort_by(|a, b| a.file.cmp(&b.file));
    traces
}

fn is_trace_candidate(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "json")
        && (path.with_extension("o").is_file() || path.with_extension("obj").is_file())
}

/// Real traces are a few MB. Bigger files are skipped with a message.
fn read_trace(path: &Path) -> Option<TraceSummary> {
    let text = match files::read(path) {
        Ok(text) => text,
        Err(e) => {
            let name = render::clean(&path.display().to_string());
            eprintln!("buildwhy: skipping {name}: {e}");
            return None;
        }
    };
    parse(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_source_events() {
        let text = r#"{"traceEvents":[
          {"ph":"X","ts":1,"dur":500,"name":"Source","args":{"detail":"/usr/bin/../include/x.h"}},
          {"ph":"X","ts":2,"dur":200,"name":"Source","args":{"detail":"/p/a.h"}},
          {"ph":"X","ts":3,"dur":100,"name":"Source","args":{"detail":"/p/a.h"}},
          {"ph":"X","ts":0,"dur":10,"name":"ParseClass","args":{"detail":"Foo"}}
        ]}"#;
        let s = parse(Path::new("a.json"), text).unwrap();
        assert_eq!(s.source_us.len(), 2);
        assert_eq!(s.source_us[&PathBuf::from("/usr/include/x.h")], 500);
        assert_eq!(s.source_us[&PathBuf::from("/p/a.h")], 300);
    }

    #[test]
    fn reads_begin_end_pairs() {
        // Clang 19+ style, with nested headers.
        let text = r#"{"traceEvents":[
          {"ph":"b","id":1,"ts":100,"name":"Source","args":{"detail":"/p/a.h"}},
          {"ph":"b","id":2,"ts":150,"name":"Source","args":{"detail":"/p/b.h"}},
          {"ph":"e","id":2,"ts":250,"name":"Source"},
          {"ph":"e","id":1,"ts":400,"name":"Source"},
          {"ph":"e","id":9,"ts":500,"name":"Source"}
        ]}"#;
        let s = parse(Path::new("a.json"), text).unwrap();
        assert_eq!(s.source_us[&PathBuf::from("/p/a.h")], 300);
        assert_eq!(s.source_us[&PathBuf::from("/p/b.h")], 100);
    }

    #[test]
    fn huge_times_do_not_overflow() {
        let text = r#"{"traceEvents":[
          {"ph":"X","dur":18446744073709551615,"name":"Source","args":{"detail":"/p/a.h"}},
          {"ph":"X","dur":5,"name":"Source","args":{"detail":"/p/a.h"}}
        ]}"#;
        let s = parse(Path::new("a.json"), text).unwrap();
        assert_eq!(s.source_us[&PathBuf::from("/p/a.h")], u64::MAX);
    }

    #[test]
    fn ignores_other_json() {
        assert!(parse(Path::new("x.json"), r#"{"version":1}"#).is_none());
        assert!(parse(Path::new("x.json"), "not json").is_none());
    }

    #[test]
    fn finds_traces_next_to_objects() {
        let dir = tempfile::tempdir().unwrap();
        let trace = r#"{"traceEvents":[]}"#;
        std::fs::write(dir.path().join("a.cpp.o"), "").unwrap();
        std::fs::write(dir.path().join("a.cpp.json"), trace).unwrap();
        std::fs::write(dir.path().join("compile_commands.json"), trace).unwrap();
        let found = find_traces(dir.path());
        assert_eq!(found.len(), 1);
        assert!(found[0].file.ends_with("a.cpp.json"));
    }
}
