//! Parser for `ninja -t deps` output (the content of `.ninja_deps`).
//!
//! ```text
//! CMakeFiles/core.dir/src/a.cpp.o: #deps 3, deps mtime 123 (VALID)
//!     /src/a.cpp
//!     /src/common.h
//!
//! ```

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsEntry {
    pub output: String,
    pub deps: Vec<String>,
    pub stale: bool,
}

pub fn parse(text: &str) -> Vec<DepsEntry> {
    let mut out: Vec<DepsEntry> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(cur) = out.last_mut() {
                cur.deps.push(line.trim().to_string());
            }
            continue;
        }
        // Header line. The output path may itself contain ": ", so split at
        // the last ": #deps".
        if let Some(idx) = line.rfind(": #deps") {
            let output = line[..idx].to_string();
            let stale = line.contains("(STALE)");
            out.push(DepsEntry {
                output,
                deps: Vec::new(),
                stale,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries() {
        let text = "a.o: #deps 2, deps mtime 5 (VALID)\n    ../a.cpp\n    ../a.h\n\n\
b.o: #deps 1, deps mtime 0 (STALE)\n    ../b.cpp\n\n";
        let d = parse(text);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].output, "a.o");
        assert_eq!(d[0].deps, vec!["../a.cpp", "../a.h"]);
        assert!(!d[0].stale);
        assert!(d[1].stale);
    }
}
