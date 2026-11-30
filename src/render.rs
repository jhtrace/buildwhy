//! Output: a small list of blocks (headings, paragraphs, lists, tables)
//! that can be printed as plain text or Markdown. JSON output is handled
//! separately with serde.
//!
//! Text in blocks may use Markdown backticks for file names. Plain text
//! output drops them.

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Format {
    Text,
    Md,
    Json,
}

pub enum Block {
    Title(String),
    Heading(String),
    Para(String),
    List(Vec<String>),
    Numbered(Vec<String>),
    Table {
        headers: Vec<String>,
        /// Indexes of right-aligned (numeric) columns.
        right: Vec<usize>,
        rows: Vec<Vec<String>>,
    },
}

pub fn table(headers: &[&str], right: &[usize], rows: Vec<Vec<String>>) -> Block {
    Block::Table {
        headers: headers.iter().map(|h| h.to_string()).collect(),
        right: right.to_vec(),
        rows,
    }
}

pub fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// 12 ms, 1.2 s, 2m 05s
pub fn fmt_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        let secs = ms / 1000;
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

/// Like `fmt_ms`, with one decimal for very short times.
pub fn fmt_ms_f64(ms: f64) -> String {
    if ms < 10.0 {
        format!("{ms:.1} ms")
    } else {
        fmt_ms(ms.round() as u64)
    }
}

pub fn render(blocks: &[Block], format: Format) -> String {
    let mut out = String::new();
    for block in blocks {
        match format {
            Format::Md => markdown(block, &mut out),
            _ => text(block, &mut out),
        }
    }
    out
}

/// `name` as Markdown code, for file and target names. Names can contain
/// anything: a backtick would end the code span early and let the rest of
/// the name through as Markdown, so it becomes `'`. Line breaks become
/// spaces so a name can't start a new line.
pub fn code(name: &str) -> String {
    format!("`{}`", name.replace('`', "'").replace(['\n', '\r'], " "))
}

/// Remove control characters (keeping newlines) and the Unicode characters
/// that change text direction. File names and saved logs come from outside:
/// escape sequences in them could mess with the terminal, and direction
/// changes could make a name look like a different one.
pub fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| *c == '\n' || !(c.is_control() || is_bidi_control(*c)))
        .collect()
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn plain(s: &str) -> String {
    clean(s).replace('`', "")
}

fn text(block: &Block, out: &mut String) {
    match block {
        Block::Title(t) => {
            let t = plain(t);
            out.push_str(&format!("{t}\n{}\n\n", "=".repeat(t.chars().count())));
        }
        Block::Heading(t) => {
            let t = plain(t);
            out.push_str(&format!("{t}\n{}\n", "-".repeat(t.chars().count())));
        }
        Block::Para(p) => out.push_str(&format!("{}\n\n", plain(p))),
        Block::List(items) => {
            for item in items {
                push_item(out, "  * ", "    ", &plain(item));
            }
            out.push('\n');
        }
        Block::Numbered(items) => {
            for (i, item) in items.iter().enumerate() {
                push_item(out, &format!("  {}. ", i + 1), "     ", &plain(item));
            }
            out.push('\n');
        }
        Block::Table { headers, right, rows } => {
            let rows: Vec<Vec<String>> = rows
                .iter()
                .map(|r| r.iter().map(|c| plain(c)).collect())
                .collect();
            let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
            for row in &rows {
                for (i, cell) in row.iter().enumerate() {
                    widths[i] = widths[i].max(cell.chars().count());
                }
            }
            let dashes: Vec<String> = widths.iter().map(|w| "-".repeat(*w)).collect();
            push_row(out, headers, &widths, right);
            push_row(out, &dashes, &widths, right);
            for row in &rows {
                push_row(out, row, &widths, right);
            }
            out.push('\n');
        }
    }
}

/// A list item whose later lines are indented under the first.
fn push_item(out: &mut String, first_prefix: &str, rest_prefix: &str, item: &str) {
    for (i, line) in item.lines().enumerate() {
        let prefix = if i == 0 { first_prefix } else { rest_prefix };
        out.push_str(&format!("{prefix}{line}\n"));
    }
}

fn push_row(out: &mut String, cells: &[String], widths: &[usize], right: &[usize]) {
    let cells: Vec<String> = cells
        .iter()
        .enumerate()
        .map(|(i, cell)| {
            if right.contains(&i) {
                format!("{cell:>w$}", w = widths[i])
            } else {
                format!("{cell:<w$}", w = widths[i])
            }
        })
        .collect();
    out.push_str(&format!("  {}\n", cells.join("  ").trim_end()));
}

fn markdown(block: &Block, out: &mut String) {
    match block {
        Block::Title(t) => out.push_str(&format!("# {}\n\n", clean(t))),
        Block::Heading(t) => out.push_str(&format!("## {}\n\n", clean(t))),
        Block::Para(p) => out.push_str(&format!("{}\n\n", clean(p))),
        Block::List(items) => {
            for item in items {
                out.push_str(&format!("- {}\n", clean(item).replace('\n', "\n  ")));
            }
            out.push('\n');
        }
        Block::Numbered(items) => {
            for (i, item) in items.iter().enumerate() {
                // Later lines need a 3-space indent to stay inside the item.
                out.push_str(&format!("{}. {}\n", i + 1, clean(item).replace('\n', "\n   ")));
            }
            out.push('\n');
        }
        Block::Table { headers, right, rows } => {
            let separators: Vec<&str> = (0..headers.len())
                .map(|i| if right.contains(&i) { "---:" } else { "---" })
                .collect();
            out.push_str(&format!("| {} |\n", headers.join(" | ")));
            out.push_str(&format!("| {} |\n", separators.join(" | ")));
            for row in rows {
                let cells: Vec<String> = row.iter().map(|c| clean(c).replace('|', "\\|")).collect();
                out.push_str(&format!("| {} |\n", cells.join(" | ")));
            }
            out.push('\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(fmt_ms(12), "12 ms");
        assert_eq!(fmt_ms(1234), "1.2 s");
        assert_eq!(fmt_ms(125_000), "2m 05s");
        assert_eq!(fmt_ms_f64(2.25), "2.2 ms");
    }

    #[test]
    fn tables() {
        let rows = vec![vec!["`x`".into(), "1".into()], vec!["long".into(), "22".into()]];
        let blocks = vec![table(&["A", "B"], &[1], rows)];
        assert_eq!(
            render(&blocks, Format::Text),
            "  A      B\n  ----  --\n  x      1\n  long  22\n\n"
        );
        assert!(render(&blocks, Format::Md).starts_with("| A | B |\n| --- | ---: |\n| `x` | 1 |"));
    }

    #[test]
    fn strips_control_characters() {
        let blocks = vec![Block::Para("evil\x1b[2J name\x07".into())];
        assert_eq!(render(&blocks, Format::Text), "evil[2J name\n\n");
        assert_eq!(render(&blocks, Format::Md), "evil[2J name\n\n");

        let blocks = vec![Block::Para("a\u{202e}h.cpp".into())];
        assert_eq!(render(&blocks, Format::Text), "ah.cpp\n\n");
    }

    #[test]
    fn names_stay_inside_code_spans() {
        assert_eq!(code("a`![x](http://e)`b"), "`a'![x](http://e)'b`");
        assert_eq!(code("a\n# b"), "`a # b`");
    }
}
