//! Parser for `.ninja_log` (format v5 and v6).
//!
//! After a header line, each line is
//! `start_ms <tab> end_ms <tab> mtime <tab> output <tab> command_hash`.
//! Times are milliseconds since the start of that ninja invocation.

use crate::build_log::{BuildLog, LogEntry, MAX_MS};

pub fn parse(text: &str) -> Result<BuildLog, String> {
    let mut lines = text.lines();
    let header = lines.next().ok_or("empty .ninja_log")?;
    let version: u32 = header
        .strip_prefix("# ninja log v")
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| format!("unknown .ninja_log header: {header:?}"))?;
    if version < 5 {
        return Err(format!(
            ".ninja_log v{version} is too old, ninja 1.6 or newer is needed"
        ));
    }

    let mut entries = Vec::new();
    for (index, line) in lines.enumerate() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line_no = index + 2;
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 5 {
            return Err(format!(
                ".ninja_log line {line_no}: expected 5 fields, got {}",
                fields.len()
            ));
        }
        let number = |s: &str| match s.parse::<u64>() {
            Ok(n) if n <= MAX_MS => Ok(n),
            _ => Err(format!(".ninja_log line {line_no}: {s:?} is not a valid time")),
        };
        entries.push(LogEntry {
            start_ms: number(fields[0])?,
            end_ms: number(fields[1])?,
            output: fields[3].to_string(),
            hash: fields[4].to_string(),
        });
    }
    Ok(BuildLog {
        runs: split_runs(entries),
    })
}

/// Split the log into ninja invocations, oldest first.
///
/// Ninja appends a line when a step finishes, so end times only go up
/// within one invocation. When the end time drops, a new one started.
/// This is a guess: when ninja compacts the log it rewrites old entries
/// in no particular order, and those may get split oddly. Entries added
/// after compaction are fine.
fn split_runs(entries: Vec<LogEntry>) -> Vec<Vec<LogEntry>> {
    let mut runs: Vec<Vec<LogEntry>> = Vec::new();
    for entry in entries {
        let new_run = match runs.last().and_then(|run| run.last()) {
            Some(prev) => entry.end_ms < prev.end_ms,
            None => true,
        };
        if new_run {
            runs.push(Vec::new());
        }
        runs.last_mut().unwrap().push(entry);
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_log::group_steps;

    const TWO_RUNS: &str = "# ninja log v5\n\
        0\t298\t1\tCMakeFiles/core.dir/src/a.cpp.o\te3\n\
        1\t306\t1\tCMakeFiles/app.dir/src/main.cpp.o\t6e\n\
        320\t401\t1\tlibcore.a\tbe\n\
        0\t120\t2\tCMakeFiles/core.dir/src/a.cpp.o\te3\n\
        0\t130\t2\tgen/a.h\tff\n\
        0\t130\t2\tgen/b.h\tff\n\
        130\t180\t2\tlibcore.a\tbe\n";

    #[test]
    fn splits_runs() {
        let log = parse(TWO_RUNS).unwrap();
        let runs = log.runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len(), 3);
        assert_eq!(runs[1].len(), 4);
        assert_eq!(log.latest_durations()["libcore.a"], 50);
    }

    #[test]
    fn groups_multi_output_steps() {
        let log = parse(TWO_RUNS).unwrap();
        let steps = group_steps(log.runs()[1]);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].outputs, vec!["gen/a.h", "gen/b.h"]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("").is_err());
        assert!(parse("hello").is_err());
        assert!(parse("# ninja log v4\n").is_err());
        assert!(parse("# ninja log v5\n1\t2\n").is_err());
        assert!(parse("# ninja log v5\nx\t2\t3\ta\tb\n").is_err());
        // Times this big would overflow once added up.
        assert!(parse("# ninja log v5\n0\t18446744073709551615\t1\ta\tb\n").is_err());
    }

    #[test]
    fn accepts_v6() {
        let log = parse("# ninja log v6\n0\t10\t1730000000000000000\tx.o\tab\n").unwrap();
        assert_eq!(log.runs[0][0].duration_ms(), 10);
    }
}
