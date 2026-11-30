//! Parser for `ninja -d explain` output.
//!
//! Ninja prints one line per decision, for example:
//!
//! ```text
//! ninja explain: output foo.o older than most recent input ../foo.h (1 vs 2)
//! ninja explain: foo.o is dirty
//! ninja explain: command line changed for bar.o
//! ```

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Explain {
    /// The output file does not exist (deleted, or never built).
    OutputMissing { output: String },
    /// An input is newer than the output (also covers `restat of output` and
    /// `recorded mtime of`).
    InputNewer { output: String, input: String },
    /// The command hash in `.ninja_log` differs (flags/defines changed).
    CommandChanged { output: String },
    /// There is no entry in `.ninja_log` for this output.
    NoLogEntry { output: String },
    /// Header dependency info (`.ninja_deps`/depfile) is missing.
    DepsMissing { output: String },
    /// A source file needed by the build is missing and nothing generates it.
    InputMissing { path: String },
    /// `X is dirty`: the consequence line ninja prints after each decision.
    Dirty { node: String },
    /// Any line we do not understand yet.
    Other { text: String },
}

const PREFIX: &str = "ninja explain: ";

/// Extract all explain records from ninja output (other lines are ignored,
/// so a full `ninja -d explain` build log can be fed in directly).
pub fn parse(text: &str) -> Vec<Explain> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_end_matches('\r');
            let idx = l.find(PREFIX)?;
            Some(parse_line(&l[idx + PREFIX.len()..]))
        })
        .collect()
}

/// Strip a trailing ` (123 vs 456)` mtime annotation.
fn strip_mtimes(s: &str) -> &str {
    match s.rfind(" (") {
        Some(i) if s.ends_with(')') && s[i..].contains(" vs ") => &s[..i],
        _ => s,
    }
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('\'').to_string()
}

pub fn parse_line(msg: &str) -> Explain {
    const OLDER: &str = " older than most recent input ";
    for prefix in ["output ", "restat of output ", "recorded mtime of "] {
        if let Some(rest) = msg.strip_prefix(prefix)
            && let Some(i) = rest.find(OLDER)
        {
            return Explain::InputNewer {
                output: rest[..i].to_string(),
                input: strip_mtimes(&rest[i + OLDER.len()..]).to_string(),
            };
        }
    }
    if let Some(rest) = msg.strip_prefix("output ")
        && let Some(o) = rest.strip_suffix(" doesn't exist")
    {
        // "output X of phony edge with no inputs doesn't exist"
        let o = o.strip_suffix(" of phony edge with no inputs").unwrap_or(o);
        return Explain::OutputMissing {
            output: o.to_string(),
        };
    }
    if let Some(o) = msg.strip_prefix("command line changed for ") {
        return Explain::CommandChanged {
            output: o.to_string(),
        };
    }
    if let Some(o) = msg.strip_prefix("command line not found in log for ") {
        return Explain::NoLogEntry {
            output: o.to_string(),
        };
    }
    if let Some(rest) = msg.strip_prefix("deps for ")
        && let Some(o) = rest.strip_suffix(" are missing")
    {
        return Explain::DepsMissing { output: unquote(o) };
    }
    if let Some(p) = msg.strip_suffix(" has no in-edge and is missing") {
        return Explain::InputMissing { path: p.to_string() };
    }
    if let Some(n) = msg.strip_suffix(" is dirty") {
        return Explain::Dirty { node: n.to_string() };
    }
    Explain::Other {
        text: msg.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_known_forms() {
        let text = "ninja: Entering directory `build'\n\
ninja explain: output a.o older than most recent input /src/my dir/common.h (17 vs 18)\n\
ninja explain: a.o is dirty\n\
ninja explain: output b.o doesn't exist\n\
ninja explain: command line changed for c.o\n\
ninja explain: command line not found in log for d.o\n\
ninja explain: deps for 'e.o' are missing\n\
ninja explain: restat of output f older than most recent input g (1 vs 2)\n\
ninja explain: recorded mtime of h older than most recent input i (1 vs 2)\n\
ninja explain: ../x.cpp has no in-edge and is missing\n\
ninja explain: output all of phony edge with no inputs doesn't exist\n\
[1/5] Building CXX object a.o\n\
ninja explain: something new\n";
        let e = parse(text);
        assert_eq!(e.len(), 11);
        assert_eq!(
            e[0],
            Explain::InputNewer {
                output: "a.o".into(),
                input: "/src/my dir/common.h".into()
            }
        );
        assert_eq!(e[1], Explain::Dirty { node: "a.o".into() });
        assert_eq!(e[2], Explain::OutputMissing { output: "b.o".into() });
        assert_eq!(e[3], Explain::CommandChanged { output: "c.o".into() });
        assert_eq!(e[4], Explain::NoLogEntry { output: "d.o".into() });
        assert_eq!(e[5], Explain::DepsMissing { output: "e.o".into() });
        assert_eq!(
            e[6],
            Explain::InputNewer {
                output: "f".into(),
                input: "g".into()
            }
        );
        assert_eq!(
            e[7],
            Explain::InputNewer {
                output: "h".into(),
                input: "i".into()
            }
        );
        assert_eq!(
            e[8],
            Explain::InputMissing {
                path: "../x.cpp".into()
            }
        );
        assert_eq!(e[9], Explain::OutputMissing { output: "all".into() });
        assert_eq!(
            e[10],
            Explain::Other {
                text: "something new".into()
            }
        );
    }

    #[test]
    fn odd_lines_do_not_panic() {
        for line in [
            "ninja explain: ",
            "ninja explain: output ",
            "ninja explain: output  older than most recent input ",
            "ninja explain: deps for '' are missing",
            "ninja explain:  is dirty",
            "ninja explain: output x older than most recent input y (",
            "ninja explain: \u{1b}[31m red is dirty",
        ] {
            assert_eq!(parse(line).len(), 1, "{line}");
        }
    }
}
