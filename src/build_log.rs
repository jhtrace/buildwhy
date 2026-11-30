//! Build steps with start and end times, read from `.ninja_log` (see
//! `ninja_log`) or from the log `buildwhy record` writes for Make builds
//! (see `record`).

use std::collections::HashMap;

/// Times in a log above this (about a year, in milliseconds) can't come
/// from a real build. They only show up in a broken or made-up log, and
/// adding them up could overflow, so the parsers drop them.
pub const MAX_MS: u64 = 1 << 35;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    /// Milliseconds since the start of the build this entry belongs to.
    pub start_ms: u64,
    pub end_ms: u64,
    pub output: String,
    /// Entries of one step share start, end and hash.
    pub hash: String,
}

impl LogEntry {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// One build step. A step with several outputs has one log entry per output.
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
pub struct BuildLog {
    /// One list of entries per build, oldest build first.
    pub runs: Vec<Vec<LogEntry>>,
}

impl BuildLog {
    pub fn runs(&self) -> Vec<&[LogEntry]> {
        self.runs.iter().map(Vec::as_slice).collect()
    }

    /// The most recent duration of each output, over the whole log.
    pub fn latest_durations(&self) -> HashMap<String, u64> {
        self.runs
            .iter()
            .flatten()
            .map(|e| (e.output.clone(), e.duration_ms()))
            .collect()
    }
}

/// Merge log entries that belong to one step.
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
