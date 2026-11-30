//! Reads the rules out of the makefiles CMake generates, and out of the
//! dependency files compilers write (`-MD`). Only `target: prerequisites`
//! lines and `.PHONY` are kept. Recipes, variables and pattern rules are
//! skipped, since CMake's rules don't need them to be understood.
//!
//! ```text
//! CMakeFiles/core.dir/src/a.cpp.o: CMakeFiles/core.dir/flags.make
//! CMakeFiles/core.dir/src/a.cpp.o: /src/a.cpp \
//!   /src/common.h
//! .PHONY : CMakeFiles/core.dir/build
//! ```

use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Debug, Clone, Default)]
pub struct Rules {
    /// Prerequisites of each target.
    pub prereqs: BTreeMap<String, BTreeSet<String>>,
    pub phony: HashSet<String>,
}

impl Rules {
    /// Add the rules found in one makefile.
    pub fn add(&mut self, text: &str) {
        for line in logical_lines(text) {
            if let Some((targets, prereqs)) = split_rule(&line) {
                self.add_rule(targets, prereqs);
            }
        }
    }

    fn add_rule(&mut self, targets: Vec<String>, prereqs: Vec<String>) {
        if targets.iter().any(|t| t == ".PHONY") {
            self.phony.extend(prereqs);
            return;
        }
        for target in targets {
            // .SUFFIXES, .DELETE_ON_ERROR and other special targets.
            if target.starts_with('.') && !target.contains('/') {
                continue;
            }
            self.prereqs
                .entry(target)
                .or_default()
                .extend(prereqs.iter().cloned());
        }
    }
}

/// Lines with `\` continuations joined. Recipe lines (starting with a tab),
/// comments and blank lines are dropped.
fn logical_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        if current.is_empty() && (raw.starts_with('\t') || raw.starts_with('#')) {
            continue;
        }
        match raw.strip_suffix('\\') {
            Some(start) => {
                current.push_str(start);
                current.push(' ');
            }
            None => {
                current.push_str(raw);
                if !current.trim().is_empty() {
                    lines.push(current.clone());
                }
                current.clear();
            }
        }
    }
    if !current.trim().is_empty() {
        lines.push(current);
    }
    lines
}

/// Split `targets: prerequisites` into words. Returns None for anything
/// that isn't a plain rule (variables, pattern rules, `include`, ...).
fn split_rule(line: &str) -> Option<(Vec<String>, Vec<String>)> {
    if line.contains("$(") || line.contains('%') {
        return None;
    }
    let colon = rule_colon(line)?;
    let (left, right) = (&line[..colon], &line[colon + 1..]);
    if left.contains('=') || right.starts_with('=') || right.starts_with(':') {
        return None;
    }
    let targets = words(left);
    if targets.is_empty() {
        return None;
    }
    Some((targets, words(right)))
}

/// The byte index of the `:` that separates targets from prerequisites:
/// the first one that isn't escaped and is followed by a space or the end
/// of the line. That skips a `:` inside an escaped file name.
fn rule_colon(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b':' if bytes
                .get(i + 1)
                .is_none_or(|b| b.is_ascii_whitespace() || *b == b'=' || *b == b':') =>
            {
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Split on whitespace and undo make's escapes: `\ ` for a space in a file
/// name, `\#`, `\:`, `\\` and `$$`.
fn words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if matches!(chars.peek(), Some(' ' | '#' | ':' | '\\')) => {
                word.push(chars.next().unwrap_or('\\'));
            }
            '$' if chars.peek() == Some(&'$') => {
                chars.next();
                word.push('$');
            }
            c if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reads_cmake_build_make() {
        let mut rules = Rules::default();
        rules.add(
            "# comment\n\
             .SUFFIXES:\n\
             % : %,v\n\
             $(VERBOSE).SILENT:\n\
             SHELL = /bin/sh\n\
             EQUALS = =\n\
             include CMakeFiles/app.dir/flags.make\n\
             CMakeFiles/app.dir/main.cpp.o: CMakeFiles/app.dir/flags.make\n\
             CMakeFiles/app.dir/main.cpp.o: /src/main.cpp\n\
             \t@echo \"Building: not a rule\"\n\
             \tcd /build && c++ -o x.o\n\
             app: CMakeFiles/app.dir/main.cpp.o\n\
             CMakeFiles/app.dir/build: app\n\
             .PHONY : CMakeFiles/app.dir/build\n\
             cmake_force:\n",
        );
        assert_eq!(rules.prereqs.len(), 4, "{:?}", rules.prereqs);
        assert_eq!(
            rules.prereqs["CMakeFiles/app.dir/main.cpp.o"],
            set(&["CMakeFiles/app.dir/flags.make", "/src/main.cpp"])
        );
        assert!(rules.prereqs["cmake_force"].is_empty());
        assert!(rules.phony.contains("CMakeFiles/app.dir/build"));
    }

    #[test]
    fn reads_compiler_depfiles() {
        let mut rules = Rules::default();
        rules.add(
            "lib/CMakeFiles/sub.dir/s.cpp.o: /src/lib/s.cpp \\\n \
             /src/my\\ dir/a.h /src/b$$.h \\\n  /src/c.h\n\
             /src/c.h:\n",
        );
        assert_eq!(
            rules.prereqs["lib/CMakeFiles/sub.dir/s.cpp.o"],
            set(&["/src/lib/s.cpp", "/src/my dir/a.h", "/src/b$.h", "/src/c.h"])
        );
        assert!(rules.prereqs["/src/c.h"].is_empty());
    }

    #[test]
    fn odd_lines_do_not_panic() {
        let mut rules = Rules::default();
        rules.add(":\n::\n:=\na:=b\n\\\n\\:\nx\\: y\n a \\\n");
        assert!(rules.prereqs.is_empty(), "{:?}", rules.prereqs);
    }
}
