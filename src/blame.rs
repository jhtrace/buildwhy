//! Who added a line, and who owns a file: `git blame` and CODEOWNERS.
//!
//! Used to put a name and a date on the costliest include lines, so a team
//! knows whom to ask and can see whether the cost is old or new.
//!
//! git runs directly, never through a shell. Nothing is written. Settings
//! in a repository's own config that run commands (fsmonitor, textconv
//! filters) are turned off for these calls.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;

/// The commit that last changed a line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Added {
    /// Short commit id, or empty for a line that isn't committed yet.
    pub commit: String,
    pub author: String,
    /// `YYYY-MM-DD`
    pub date: String,
    /// Seconds since 1970.
    pub time: i64,
    pub summary: String,
}

/// A git work tree with its CODEOWNERS rules.
pub struct Repo {
    root: PathBuf,
    owners: Vec<Rule>,
}

struct Rule {
    pattern: String,
    owners: Vec<String>,
}

impl Repo {
    /// The repository `dir` is in, if git is installed and it is one.
    pub fn find(dir: &Path) -> Option<Repo> {
        let output = git()
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--show-toplevel"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let root = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let owners = [
            "CODEOWNERS",
            ".github/CODEOWNERS",
            "docs/CODEOWNERS",
            ".gitlab/CODEOWNERS",
        ]
        .iter()
        .find_map(|name| crate::files::read(&root.join(name)).ok())
        .map(|text| parse_codeowners(&text))
        .unwrap_or_default();
        Some(Repo { root, owners })
    }

    /// Who last changed `line` (from 1) of `file`.
    pub fn blame(&self, file: &Path, line: u32) -> Option<Added> {
        let range = format!("{line},{line}");
        let output = git()
            .arg("-C")
            .arg(&self.root)
            .args(["blame", "--porcelain", "--no-textconv", "-L", &range, "--"])
            .arg(file)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_blame(&String::from_utf8_lossy(&output.stdout))
    }

    /// The owners CODEOWNERS gives `file`, if any.
    pub fn owners(&self, file: &Path) -> Vec<String> {
        // git gives the root with symlinks resolved (on macOS /var is
        // really /private/var), so resolve the file too.
        let file = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
        let Ok(rel) = file.strip_prefix(&self.root) else {
            return Vec::new();
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        // The last matching rule wins.
        self.owners
            .iter()
            .rev()
            .find(|rule| matches(&rule.pattern, &rel))
            .map(|rule| rule.owners.clone())
            .unwrap_or_default()
    }

    pub fn has_owners(&self) -> bool {
        !self.owners.is_empty()
    }
}

/// git with the settings that could run other programs turned off.
fn git() -> Command {
    let mut command = Command::new("git");
    command.args(["-c", "core.fsmonitor=false"]);
    command
}

/// Read `git blame --porcelain` output for one line.
pub fn parse_blame(text: &str) -> Option<Added> {
    let mut lines = text.lines();
    let commit = lines.next()?.split(' ').next()?;
    let mut added = Added {
        commit: if commit.bytes().all(|b| b == b'0') {
            String::new()
        } else {
            commit.chars().take(10).collect()
        },
        author: String::new(),
        date: String::new(),
        time: 0,
        summary: String::new(),
    };
    for line in lines {
        if let Some(name) = line.strip_prefix("author ") {
            added.author = name.to_string();
        } else if let Some(time) = line.strip_prefix("author-time ") {
            added.time = time.trim().parse().ok()?;
        } else if let Some(summary) = line.strip_prefix("summary ") {
            added.summary = summary.to_string();
        } else if line.starts_with('\t') {
            break;
        }
    }
    added.date = date(added.time);
    Some(added)
}

/// `YYYY-MM-DD` of a Unix time, in UTC.
pub fn date(time: i64) -> String {
    // Days to a civil date, from Howard Hinnant's date algorithms.
    let days = time.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn parse_codeowners(text: &str) -> Vec<Rule> {
    text.lines()
        .filter_map(|line| {
            let line = line.split('#').next()?.trim();
            let mut parts = line.split_whitespace();
            let pattern = parts.next()?.to_string();
            Some(Rule {
                pattern,
                owners: parts.map(String::from).collect(),
            })
        })
        .collect()
}

/// Whether a CODEOWNERS pattern (gitignore style) matches `path`, a path
/// relative to the repository root with `/` separators.
pub fn matches(pattern: &str, path: &str) -> bool {
    let dir_only = pattern.ends_with('/');
    let pattern = pattern.trim_end_matches('/');
    // A pattern with a slash before its end is anchored at the root;
    // without one it matches at any depth.
    let anchored = pattern.contains('/');
    let pattern = pattern.trim_start_matches('/');
    let pat: Vec<&str> = if anchored {
        pattern.split('/').collect()
    } else {
        ["**", pattern].to_vec()
    };
    let parts: Vec<&str> = path.split('/').collect();
    // A pattern that matches a directory matches everything in it.
    (0..=parts.len()).any(|n| {
        let whole = n == parts.len();
        (!dir_only || !whole) && segments_match(&pat, &parts[..n])
    })
}

fn segments_match(pat: &[&str], parts: &[&str]) -> bool {
    match pat.split_first() {
        None => parts.is_empty(),
        Some((&"**", rest)) => (0..=parts.len()).any(|i| segments_match(rest, &parts[i..])),
        Some((first, rest)) => match parts.split_first() {
            Some((part, others)) => glob(first, part) && segments_match(rest, others),
            None => false,
        },
    }
}

/// `*` and `?` within one path segment.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blame_output() {
        let text = "3f2a1c9d8e7b6a5f4e3d2c1b0a9f8e7d6c5b4a3f 12 12 1\n\
                    author Jane Doe\n\
                    author-mail <jane@example.com>\n\
                    author-time 1700000000\n\
                    author-tz +0100\n\
                    summary Add the widget cache\n\
                    filename src/widget.h\n\
                    \t#include <regex>\n";
        let added = parse_blame(text).unwrap();
        assert_eq!(added.commit, "3f2a1c9d8e");
        assert_eq!(added.author, "Jane Doe");
        assert_eq!(added.date, "2023-11-14");
        assert_eq!(added.summary, "Add the widget cache");

        let uncommitted = "0000000000000000000000000000000000000000 1 1 1\n\
                           author Not Committed Yet\nauthor-time 1700000000\n";
        assert_eq!(parse_blame(uncommitted).unwrap().commit, "");
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_764_547_200), "2025-12-01");
    }

    #[test]
    fn codeowners_patterns() {
        assert!(matches("*", "src/a.h"));
        assert!(matches("*.h", "src/deep/a.h"));
        assert!(!matches("*.h", "src/a.cpp"));
        assert!(matches("/src/", "src/a.h"));
        assert!(!matches("/src/", "lib/src/a.h"));
        assert!(matches("src/", "lib/src/a.h"));
        assert!(matches("docs", "docs/x.md"));
        assert!(matches("docs", "a/docs/x.md"));
        assert!(matches("src/net/**", "src/net/http/a.h"));
        assert!(matches("src/*/a.h", "src/net/a.h"));
        assert!(!matches("src/*/a.h", "src/net/http/a.h"));
        assert!(matches("/include/fmt/format.h", "include/fmt/format.h"));
    }

    #[test]
    fn last_rule_wins() {
        let repo = Repo {
            root: PathBuf::from("/r"),
            owners: parse_codeowners("# owners\n* @all\n/src/net/ @net-team @bob # network\n"),
        };
        assert_eq!(repo.owners(Path::new("/r/src/net/a.h")), ["@net-team", "@bob"]);
        assert_eq!(repo.owners(Path::new("/r/src/a.h")), ["@all"]);
        assert!(repo.owners(Path::new("/elsewhere/a.h")).is_empty());
    }
}
