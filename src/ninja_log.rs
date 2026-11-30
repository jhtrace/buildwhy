//! Parser for `.ninja_log` (format v5 and v6).
//!
//! After a header line, each line is
//! `start_ms <tab> end_ms <tab> mtime <tab> output <tab> command_hash`.
//! Times are milliseconds since the start of that ninja invocation.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub start_ms: u64,
    pub end_ms: u64,
    pub output: String,
    pub hash: String,
}

impl LogEntry {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// One build step. A step with several outputs has one log line per output,
/// all with the same start, end and hash.
#[derive(Debug, Clone)]
pub struct Step {
    pub start_ms: u64,
    pub end_ms: u64,
    pub outputs: Vec<String>,
}

impl Step {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

#[derive(Debug, Clone, Default)]
pub struct NinjaLog {
    pub version: u32,
    /// Entries in file order.
    pub entries: Vec<LogEntry>,
}

impl NinjaLog {
    pub fn parse(text: &str) -> Result<Self, String> {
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
            let number = |s: &str| {
                s.parse::<u64>()
                    .map_err(|_| format!(".ninja_log line {line_no}: {s:?} is not a number"))
            };
            entries.push(LogEntry {
                start_ms: number(fields[0])?,
                end_ms: number(fields[1])?,
                output: fields[3].to_string(),
                hash: fields[4].to_string(),
            });
        }
        Ok(NinjaLog { version, entries })
    }

    /// Split the log into ninja invocations, oldest first.
    ///
    /// Ninja appends a line when a step finishes, so end times only go up
    /// within one invocation. When the end time drops, a new one started.
    /// This is a guess: when ninja compacts the log it rewrites old entries
    /// in no particular order, and those may get split oddly. Entries added
    /// after compaction are fine.
    pub fn runs(&self) -> Vec<&[LogEntry]> {
        let mut runs = Vec::new();
        let mut start = 0;
        for i in 1..self.entries.len() {
            if self.entries[i].end_ms < self.entries[i - 1].end_ms {
                runs.push(&self.entries[start..i]);
                start = i;
            }
        }
        if start < self.entries.len() {
            runs.push(&self.entries[start..]);
        }
        runs
    }

    /// The most recent duration of each output, over the whole log.
    pub fn latest_durations(&self) -> HashMap<String, u64> {
        self.entries
            .iter()
            .map(|e| (e.output.clone(), e.duration_ms()))
            .collect()
    }
}

/// Merge log lines that belong to one step.
pub fn group_steps(entries: &[LogEntry]) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    let mut index_of: HashMap<(u64, u64, &str), usize> = HashMap::new();
    for e in entries {
        let key = (e.start_ms, e.end_ms, e.hash.as_str());
        if let Some(&i) = index_of.get(&key) {
            steps[i].outputs.push(e.output.clone());
        } else {
            index_of.insert(key, steps.len());
            steps.push(Step {
                start_ms: e.start_ms,
                end_ms: e.end_ms,
                outputs: vec![e.output.clone()],
            });
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let log = NinjaLog::parse(TWO_RUNS).unwrap();
        assert_eq!(log.version, 5);
        let runs = log.runs();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len(), 3);
        assert_eq!(runs[1].len(), 4);
        assert_eq!(log.latest_durations()["libcore.a"], 50);
    }

    #[test]
    fn groups_multi_output_steps() {
        let log = NinjaLog::parse(TWO_RUNS).unwrap();
        let steps = group_steps(log.runs()[1]);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1].outputs, vec!["gen/a.h", "gen/b.h"]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(NinjaLog::parse("").is_err());
        assert!(NinjaLog::parse("hello").is_err());
        assert!(NinjaLog::parse("# ninja log v4\n").is_err());
        assert!(NinjaLog::parse("# ninja log v5\n1\t2\n").is_err());
        assert!(NinjaLog::parse("# ninja log v5\nx\t2\t3\ta\tb\n").is_err());
    }

    #[test]
    fn accepts_v6() {
        let log = NinjaLog::parse("# ninja log v6\n0\t10\t1730000000000000000\tx.o\tab\n").unwrap();
        assert_eq!(log.version, 6);
        assert_eq!(log.entries[0].duration_ms(), 10);
    }
}
