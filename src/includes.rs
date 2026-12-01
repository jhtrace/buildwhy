//! `buildwhy includes`: which `#include` lines make the compiler read the
//! most code in a full build.
//!
//! Every file in compile_commands.json is run through the preprocessor
//! (`-E`, with the build's own flags). Its output says, with line markers,
//! which file each piece of code came from and on which line each header
//! was included:
//!
//! ```text
//! # 1 "src/widget.h" 1        <- entering widget.h
//! ...                         <- code from widget.h (and what it includes)
//! # 12 "src/main.cpp" 2       <- back in main.cpp, after the include on line 11
//! ```
//!
//! So for each include line we know how much code it brought in, in every
//! file. A header that was already included earlier brings in nothing
//! (include guards), so the cost lands on the line that included it first.
//!
//! The amount of code is turned into time by compiling a few files with
//! `-fsyntax-only` (parsing only, no code generation) and timing them.
//!
//! Nothing is written to the build directory. Commands run directly, never
//! through a shell.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde::Serialize;

use crate::compdb::Compile;
use crate::paths::{self, PathCtx};
use crate::probe::base_args;
use crate::render::{Block, code, fmt_ms_f64, plural, table};

pub struct Options {
    /// Files preprocessed at once.
    pub jobs: usize,
    /// Rows in each table.
    pub top: usize,
    /// Files compiled to measure how fast the compiler parses.
    pub samples: usize,
}

/// One `#include` line in the project, over the whole build.
#[derive(Debug, Clone, Serialize)]
pub struct IncludeLine {
    /// The header the line is in, and its line number. None for the same
    /// include in source files, which are counted together: each source
    /// file is compiled once, so one line on its own is rarely worth a row.
    pub file: Option<String>,
    pub line: Option<u32>,
    /// The line itself, like `#include <vector>`.
    pub text: String,
    /// The header it includes.
    pub header: String,
    /// Files in the build where this line brought the header in. For
    /// source files, how many of them have the line.
    pub files: usize,
    /// Code it brought in, summed over those files.
    pub bytes: u64,
    /// Estimated time to parse that code.
    pub ms: Option<f64>,
}

/// One header, over the whole build, wherever it was included from.
#[derive(Debug, Clone, Serialize)]
pub struct HeaderLoad {
    pub header: String,
    pub project: bool,
    pub files: usize,
    /// Code it brings in (with what it includes), summed over the files.
    pub bytes: u64,
    pub ms: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct IncludeReport {
    /// Files preprocessed.
    pub files: usize,
    /// Files the preprocessor failed on.
    pub failed: usize,
    /// Code the compiler reads over the whole build, headers included.
    pub total_bytes: u64,
    /// The part of it that is in the source files themselves.
    pub source_bytes: u64,
    /// Measured parse speed. None if no file could be timed.
    pub ms_per_mb: Option<f64>,
    /// Files the parse speed was measured on.
    pub timed_files: usize,
    pub lines: Vec<IncludeLine>,
    pub headers: Vec<HeaderLoad>,
    pub notes: Vec<String>,
}

/// What one include brought into one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Include {
    /// The file with the `#include` line.
    pub parent: PathBuf,
    pub line: u32,
    pub header: PathBuf,
    pub bytes: u64,
}

/// The preprocessor output of one file, summed up.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub total_bytes: u64,
    /// Code in the source file itself.
    pub own_bytes: u64,
    pub includes: Vec<Include>,
}

/// Sums over the whole build, filled in by the workers.
#[derive(Default)]
struct Totals {
    files: usize,
    total_bytes: u64,
    source_bytes: u64,
    /// (file, line, header) -> (files, bytes)
    lines: HashMap<(PathBuf, u32, PathBuf), (usize, u64)>,
    /// header -> (files, bytes)
    headers: HashMap<PathBuf, (usize, u64)>,
    /// Index into the compile list, and the file's total bytes.
    sizes: Vec<(usize, u64)>,
    errors: Vec<String>,
}

pub fn run(compiles: &[Compile], ctx: &PathCtx, options: &Options) -> IncludeReport {
    let totals = Mutex::new(Totals::default());
    let next = AtomicUsize::new(0);
    let jobs = options.jobs.clamp(1, compiles.len().max(1));
    eprintln!(
        "buildwhy: preprocessing {}...",
        plural(compiles.len(), "file", "files")
    );
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(c) = compiles.get(i) else { break };
                    let result = preprocess(c, base_args(c));
                    let mut totals = totals.lock().unwrap_or_else(|e| e.into_inner());
                    match result {
                        Ok(scan) => totals.add(i, scan),
                        Err(e) => totals.errors.push(format!("{}: {e}", ctx.display(&c.output))),
                    }
                }
            });
        }
    });
    let totals = totals.into_inner().unwrap_or_else(|e| e.into_inner());

    let mut report = IncludeReport {
        files: totals.files,
        failed: totals.errors.len(),
        total_bytes: totals.total_bytes,
        source_bytes: totals.source_bytes,
        ..IncludeReport::default()
    };
    if let Some(first) = totals.errors.first() {
        report.notes.push(format!(
            "The preprocessor failed on {}. The first one: {}. If headers are generated during \
             the build, build once before running this.",
            plural(totals.errors.len(), "file", "files"),
            code(first)
        ));
    }

    if compiles
        .iter()
        .any(|c| c.args.iter().any(|a| a.contains("cmake_pch")))
    {
        report.notes.push(
            "Some files use precompiled headers. The preprocessor reads those headers as text, \
             so their cost is counted here even though the real build loads them precompiled."
                .into(),
        );
    }

    let timed = time_samples(compiles, &totals.sizes, options.samples);
    report.timed_files = timed.len();
    let ms_per_byte = median(timed);
    report.ms_per_mb = ms_per_byte.map(|r| r * 1_000_000.0);
    let ms = |bytes: u64| ms_per_byte.map(|r| r * bytes as f64);

    // Headers that project files include themselves. The ones only
    // included by other system headers are out of the project's hands.
    let mut direct: HashSet<PathBuf> = HashSet::new();
    // Each row with the file and line its text is read from, once the
    // top rows are known.
    let mut lines: Vec<(IncludeLine, PathBuf, u32)> = Vec::new();
    // Header -> (source files, bytes, one of the lines)
    let mut from_sources: HashMap<PathBuf, (usize, u64, PathBuf, u32)> = HashMap::new();
    for ((file, line, header), (files, bytes)) in totals.lines {
        let name = file.to_string_lossy();
        if !ctx.is_project(&name) {
            continue;
        }
        direct.insert(header.clone());
        if bytes == 0 {
            continue;
        }
        if paths::is_source_file(&name) {
            let entry = from_sources.entry(header).or_insert((0, 0, file.clone(), line));
            entry.0 += files;
            entry.1 += bytes;
            continue;
        }
        let row = IncludeLine {
            text: String::new(),
            file: Some(ctx.display(&name)),
            line: Some(line),
            header: short_header(&header, ctx),
            files,
            bytes,
            ms: ms(bytes),
        };
        lines.push((row, file, line));
    }
    for (header, (files, bytes, file, line)) in from_sources {
        let row = IncludeLine {
            text: String::new(),
            file: None,
            line: None,
            header: short_header(&header, ctx),
            files,
            bytes,
            ms: ms(bytes),
        };
        lines.push((row, file, line));
    }
    lines.sort_by(|(a, _, _), (b, _, _)| {
        b.bytes
            .cmp(&a.bytes)
            .then(a.file.cmp(&b.file))
            .then(a.line.cmp(&b.line))
            .then(a.header.cmp(&b.header))
    });
    lines.truncate(options.top);
    for (mut row, file, line) in lines {
        row.text = line_text(&file, line).unwrap_or_default();
        report.lines.push(row);
    }

    let mut headers: Vec<HeaderLoad> = totals
        .headers
        .into_iter()
        .filter(|(header, _)| direct.contains(header))
        .map(|(header, (files, bytes))| HeaderLoad {
            project: ctx.is_project(&header.to_string_lossy()),
            header: short_header(&header, ctx),
            files,
            bytes,
            ms: ms(bytes),
        })
        .collect();
    headers.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.header.cmp(&b.header)));
    headers.truncate(options.top);
    report.headers = headers;

    if ms_per_byte.is_none() && report.files > 0 {
        report
            .notes
            .push("Couldn't time any file with -fsyntax-only, so there are sizes but no times.".into());
    }
    report
}

impl Totals {
    fn add(&mut self, index: usize, scan: Scan) {
        self.files += 1;
        self.total_bytes += scan.total_bytes;
        self.source_bytes += scan.own_bytes;
        self.sizes.push((index, scan.total_bytes));
        // The same line can bring code in twice in one file (a header
        // without include guards), but it is one file.
        let mut lines_seen = HashSet::new();
        let mut headers_seen = HashSet::new();
        for inc in scan.includes {
            let header = self.headers.entry(inc.header.clone()).or_default();
            if headers_seen.insert(inc.header.clone()) {
                header.0 += 1;
            }
            header.1 += inc.bytes;
            let key = (inc.parent, inc.line, inc.header);
            let line = self.lines.entry(key.clone()).or_default();
            if lines_seen.insert(key) {
                line.0 += 1;
            }
            line.1 += inc.bytes;
        }
    }
}

/// Run the preprocessor on one file and sum up its output as it streams
/// in, so a big file never has to fit in memory.
fn preprocess(c: &Compile, mut args: Vec<String>) -> Result<Scan, String> {
    args.extend(["-E".to_string(), c.file.to_string_lossy().into_owned()]);
    let (program, rest) = args.split_first().ok_or("empty compile command")?;
    // Errors go to a file: a pipe that nobody reads could fill up and
    // stop the compiler while we wait for its output.
    let mut errors = tempfile::tempfile().map_err(|e| format!("couldn't create a temporary file: {e}"))?;
    let errors_out = errors.try_clone().map_err(|e| e.to_string())?;
    // Like --probe, this runs the build's own compile commands.
    let mut child = Command::new(program)
        .args(rest)
        .current_dir(&c.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(errors_out)
        .spawn()
        .map_err(|e| format!("couldn't run `{program}`: {e}"))?;
    let stdout = child.stdout.take().ok_or("no output")?;
    let scan = scan(BufReader::new(stdout), &c.dir);
    if scan.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        let mut text = String::new();
        let _ = errors.rewind();
        let _ = errors.take(64 * 1024).read_to_string(&mut text);
        let first = text.lines().find(|l| l.contains("error")).unwrap_or("").trim();
        return Err(format!("the preprocessor failed: {first}"));
    }
    scan.map_err(|e| format!("couldn't read the preprocessor output: {e}"))
}

/// Sum up preprocessor output. Paths in line markers are relative to `dir`.
pub fn scan(mut reader: impl BufRead, dir: &Path) -> std::io::Result<Scan> {
    // The files being read, innermost last, with the total when each was
    // entered.
    let mut stack: Vec<(PathBuf, u64)> = Vec::new();
    let mut out = Scan::default();
    let mut buf = Vec::new();
    loop {
        let len = read_line(&mut reader, &mut buf)?;
        if len == 0 {
            break;
        }
        let whole = len == buf.len() as u64;
        let marker = if whole { line_marker(&buf) } else { None };
        let Some(marker) = marker else {
            if !whole || !buf.iter().all(u8::is_ascii_whitespace) {
                out.total_bytes += len;
                if stack.len() == 1 {
                    out.own_bytes += len;
                }
            }
            continue;
        };
        // `<built-in>` and `<command-line>` aren't files.
        let path = if marker.file.starts_with('<') {
            PathBuf::from(&marker.file)
        } else {
            paths::resolve(dir, &marker.file)
        };
        if marker.enter {
            stack.push((path, out.total_bytes));
        } else if marker.leave {
            let Some((header, start)) = stack.pop() else {
                continue;
            };
            if let Some((parent, _)) = stack.last()
                && *parent == path
                && !parent.to_string_lossy().starts_with('<')
                && !header.to_string_lossy().starts_with('<')
                && marker.line > 1
            {
                out.includes.push(Include {
                    parent: parent.clone(),
                    line: marker.line - 1,
                    header,
                    bytes: out.total_bytes - start,
                });
            }
        } else {
            // A new line number, or GCC switching between the source file
            // and `<built-in>` / `<command-line>` at the top.
            match stack.last_mut() {
                Some(top) => top.0 = path,
                None => stack.push((path, out.total_bytes)),
            }
        }
    }
    Ok(out)
}

/// Line markers are short. Longer lines are code and only counted.
const MAX_KEPT: usize = 8192;

/// Read one line, keeping at most `MAX_KEPT` bytes of it in `buf`, so a
/// huge generated line can't use up memory. Returns the length of the whole
/// line, 0 at the end.
fn read_line(reader: &mut impl BufRead, buf: &mut Vec<u8>) -> std::io::Result<u64> {
    buf.clear();
    let mut len = 0;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(len);
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let used = end.map_or(chunk.len(), |i| i + 1);
        let keep = used.min(MAX_KEPT - buf.len().min(MAX_KEPT));
        buf.extend_from_slice(&chunk[..keep]);
        len += used as u64;
        reader.consume(used);
        if end.is_some() {
            return Ok(len);
        }
    }
}

struct Marker {
    line: u32,
    file: String,
    enter: bool,
    leave: bool,
}

/// `# 12 "path/to/file.h" 2 3`: a line number, a file and flags (1 entering
/// a file, 2 going back to one, 3 and 4 for system headers).
fn line_marker(line: &[u8]) -> Option<Marker> {
    let rest = line.strip_prefix(b"# ")?;
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let number: u32 = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
    let rest = rest[digits..].strip_prefix(b" \"")?;
    let mut name = Vec::new();
    let mut i = 0;
    while i < rest.len() && rest[i] != b'"' {
        if rest[i] == b'\\' && i + 1 < rest.len() {
            i += 1;
            // Octal escapes (`\303`) for bytes that aren't printable.
            let octal = rest[i..]
                .iter()
                .take(3)
                .take_while(|b| (b'0'..=b'7').contains(b))
                .count();
            if octal > 0 {
                let value = rest[i..i + octal]
                    .iter()
                    .fold(0u32, |v, b| v * 8 + u32::from(b - b'0'));
                name.push(value as u8);
                i += octal;
                continue;
            }
        }
        name.push(rest[i]);
        i += 1;
    }
    let flags = std::str::from_utf8(rest.get(i + 1..)?).ok()?;
    let flags: Vec<&str> = flags.split_whitespace().collect();
    Some(Marker {
        line: number,
        file: String::from_utf8_lossy(&name).into_owned(),
        enter: flags.contains(&"1"),
        leave: flags.contains(&"2"),
    })
}

/// Time `-fsyntax-only` on a few files of different sizes, and return the
/// milliseconds per byte of preprocessed code for each. Without
/// precompiled headers: a file that loads one parses much less text than
/// its preprocessor output shows.
fn time_samples(compiles: &[Compile], sizes: &[(usize, u64)], count: usize) -> Vec<f64> {
    let mut by_size: Vec<(usize, u64)> = sizes.iter().filter(|s| s.1 > 0).copied().collect();
    by_size.sort_by_key(|s| (s.1, s.0));
    if by_size.is_empty() || count == 0 {
        return Vec::new();
    }
    let count = count.min(by_size.len());
    eprintln!("buildwhy: timing {}...", plural(count, "file", "files"));
    let mut rates = Vec::new();
    for k in 0..count {
        // Spread over the sizes, biggest included.
        let (index, _) = by_size[(by_size.len() - 1) * (k + 1) / count];
        let c = &compiles[index];
        let base = without_pch(base_args(c));
        let Ok(bytes) = preprocess(c, base.clone()).map(|scan| scan.total_bytes) else {
            continue;
        };
        if bytes == 0 {
            continue;
        }
        let mut args = base;
        args.extend(["-fsyntax-only".to_string(), c.file.to_string_lossy().into_owned()]);
        let Some((program, rest)) = args.split_first() else {
            continue;
        };
        let start = Instant::now();
        let ok = Command::new(program)
            .args(rest)
            .current_dir(&c.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            rates.push(start.elapsed().as_secs_f64() * 1000.0 / bytes as f64);
        }
    }
    rates
}

/// The arguments without CMake's precompiled header: `-include
/// .../cmake_pch.hxx` for GCC, and with clang also `-Xclang -include-pch
/// -Xclang .../cmake_pch.hxx.pch`.
fn without_pch(args: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for arg in args {
        if arg.contains("cmake_pch") {
            while out
                .last()
                .is_some_and(|a| matches!(a.as_str(), "-include" | "-include-pch" | "-Xclang"))
            {
                out.pop();
            }
            continue;
        }
        out.push(arg);
    }
    out
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// The text of line `number` in `file`, if it is an `#include`.
fn line_text(file: &Path, number: u32) -> Option<String> {
    let text = crate::files::read(file).ok()?;
    let line = text.lines().nth(number.checked_sub(1)? as usize)?.trim();
    let directive = line.strip_prefix('#')?.trim_start();
    if !directive.starts_with("include") && !directive.starts_with("import") {
        return None;
    }
    Some(line.chars().take(200).collect())
}

/// A header's path, short: relative to the project, or from the last
/// `include/` on for system and third-party headers
/// (`/usr/include/c++/13/vector` -> `c++/13/vector`).
fn short_header(path: &Path, ctx: &PathCtx) -> String {
    let text = path.to_string_lossy();
    if ctx.is_project(&text) {
        return ctx.display(&text);
    }
    match text.rfind("/include/") {
        Some(i) => text[i + "/include/".len()..].replace('`', "'"),
        None => ctx.display(&text),
    }
}

pub fn to_blocks(r: &IncludeReport) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("Which includes cost the most?".into())];
    if r.files == 0 {
        blocks.push(Block::Para("No file could be preprocessed.".into()));
        blocks.extend(r.notes.iter().map(|n| Block::Para(n.clone())));
        return blocks;
    }
    let header_share = 100.0 * (r.total_bytes - r.source_bytes) as f64 / r.total_bytes.max(1) as f64;
    let mut intro = format!(
        "Over a full build the compiler reads {} of code for {}. {:.0}% of it comes from headers.",
        fmt_bytes(r.total_bytes),
        plural(r.files, "file", "files"),
        header_share
    );
    if let Some(rate) = r.ms_per_mb {
        intro.push_str(&format!(
            " Parsing takes about {} per MB here (timed on {}), so that is about {} of CPU time \
             before any code is generated.",
            fmt_ms_f64(rate),
            plural(r.timed_files, "file", "files"),
            fmt_ms_f64(rate * r.total_bytes as f64 / 1_000_000.0)
        ));
    }
    blocks.push(Block::Para(intro));

    if !r.lines.is_empty() {
        blocks.push(Block::Para(
            "Include lines in the project that bring in the most code. A header costs nothing \
             the second time a file includes it, so the cost is counted where it comes in first:"
                .into(),
        ));
        let rows = r
            .lines
            .iter()
            .map(|l| {
                let include = if l.text.is_empty() {
                    l.header.clone()
                } else {
                    l.text.clone()
                };
                let place = match (&l.file, l.line) {
                    (Some(file), Some(line)) => code(&format!("{file}:{line}")),
                    _ => plural(l.files, "source file", "source files"),
                };
                vec![
                    place,
                    code(&include),
                    l.files.to_string(),
                    fmt_bytes(l.bytes),
                    l.ms.map_or("-".into(), fmt_ms_f64),
                ]
            })
            .collect();
        blocks.push(table(
            &["Where", "Include", "Files", "Code", "Parse time"],
            &[2, 3, 4],
            rows,
        ));
    }
    if !r.headers.is_empty() {
        blocks.push(Block::Para(
            "Headers the project includes that bring in the most code, with everything they \
             include, wherever they are included from:"
                .into(),
        ));
        let rows = r
            .headers
            .iter()
            .map(|h| {
                vec![
                    code(&h.header),
                    h.files.to_string(),
                    fmt_bytes(h.bytes),
                    h.ms.map_or("-".into(), fmt_ms_f64),
                ]
            })
            .collect();
        blocks.push(table(
            &["Header", "Files", "Code", "Parse time"],
            &[1, 2, 3],
            rows,
        ));
    }
    blocks.push(Block::List(vec![
        "If a header only needs a class by pointer or reference, forward-declare the class \
         (`class Foo;`) and include its header in the .cpp file instead."
            .into(),
        "Move includes that only the implementation needs from headers into the .cpp files.".into(),
        "Removing a line only helps if nothing later in the same files includes that header too. \
         The times are estimates from the amount of code; template-heavy code parses slower \
         than the average."
            .into(),
    ]));
    blocks.extend(r.notes.iter().map(|n| Block::Para(n.clone())));
    blocks
}

/// 512 KB, 3.4 MB, 1.2 GB
pub fn fmt_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1e3 {
        format!("{bytes} B")
    } else if b < 1e6 {
        format!("{:.0} KB", b / 1e3)
    } else if b < 1e9 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.1} GB", b / 1e9)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_text(text: &str) -> Scan {
        scan(text.as_bytes(), Path::new("/p")).unwrap()
    }

    #[test]
    fn gcc_output() {
        let out = scan_text(
            "# 0 \"m.cpp\"\n\
             # 0 \"<built-in>\"\n\
             # 0 \"<command-line>\"\n\
             # 1 \"/usr/include/stdc-predef.h\" 1 3 4\n\
             # 0 \"<command-line>\" 2\n\
             # 1 \"m.cpp\"\n\
             # 1 \"b.h\" 1\n\
             \n\
             # 1 \"a.h\" 1\n\
             int a;\n\
             # 4 \"b.h\" 2\n\
             int b;\n\
             # 2 \"m.cpp\" 2\n\
             int main() {}\n",
        );
        assert_eq!(out.total_bytes, 7 + 7 + 14);
        assert_eq!(out.own_bytes, 14);
        assert_eq!(
            out.includes,
            vec![
                Include {
                    parent: "/p/b.h".into(),
                    line: 3,
                    header: "/p/a.h".into(),
                    bytes: 7
                },
                Include {
                    parent: "/p/m.cpp".into(),
                    line: 1,
                    header: "/p/b.h".into(),
                    bytes: 14
                },
            ]
        );
    }

    #[test]
    fn clang_output() {
        let out = scan_text(
            "# 1 \"m.cpp\"\n\
             # 1 \"<built-in>\" 1\n\
             # 1 \"<built-in>\" 3\n\
             # 1 \"<command line>\" 1\n\
             # 1 \"<built-in>\" 2\n\
             # 1 \"m.cpp\" 2\n\
             # 1 \"./a.h\" 1\n\
             int a;\n\
             # 2 \"m.cpp\" 2\n",
        );
        assert_eq!(out.own_bytes, 0);
        assert_eq!(
            out.includes,
            vec![Include {
                parent: "/p/m.cpp".into(),
                line: 1,
                header: "/p/a.h".into(),
                bytes: 7
            }]
        );
    }

    #[test]
    fn escaped_and_odd_markers() {
        let m = line_marker(b"# 7 \"dir\\\\with \\\"quote\\\"\\303\\251.h\" 1 3\n").unwrap();
        assert_eq!(m.file, "dir\\with \"quote\"\u{e9}.h");
        assert!(m.enter && !m.leave);
        assert!(line_marker(b"#pragma once\n").is_none());
        assert!(line_marker(b"# define X\n").is_none());
        assert!(line_marker(b"# 3 \"unterminated").is_none());
        // A return with nothing open is ignored.
        assert_eq!(scan_text("# 2 \"m.cpp\" 2\nint x;\n").total_bytes, 7);
    }

    #[test]
    fn long_lines_are_counted_but_not_kept() {
        let long = format!("int x[] = {{{}}};\n", "1,".repeat(10_000));
        // A marker too long to keep is counted as code.
        let marker = format!("# 2 \"{}\" 1\n", "a".repeat(9000));
        let out = scan_text(&format!("# 1 \"m.cpp\"\n{long}{marker}"));
        assert_eq!(out.total_bytes, (long.len() + marker.len()) as u64);
        assert!(out.includes.is_empty());
    }

    #[test]
    fn same_line_twice_in_one_file_counts_once() {
        let mut totals = Totals::default();
        let inc = Include {
            parent: "/p/m.cpp".into(),
            line: 1,
            header: "/p/x.def".into(),
            bytes: 10,
        };
        totals.add(
            0,
            Scan {
                total_bytes: 20,
                own_bytes: 0,
                includes: vec![inc.clone(), inc],
            },
        );
        let key = (PathBuf::from("/p/m.cpp"), 1, PathBuf::from("/p/x.def"));
        assert_eq!(totals.lines[&key], (1, 20));
        assert_eq!(totals.headers[Path::new("/p/x.def")], (1, 20));
    }

    #[test]
    fn pch_flags_are_dropped() {
        let args = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(
            without_pch(args("g++ -Winvalid-pch -include /b/cmake_pch.hxx -O2")),
            args("g++ -Winvalid-pch -O2")
        );
        assert_eq!(
            without_pch(args(
                "clang++ -Xclang -include-pch -Xclang /b/cmake_pch.hxx.pch -Xclang -include -Xclang /b/cmake_pch.hxx -g"
            )),
            args("clang++ -g")
        );
    }

    #[test]
    fn short_header_names() {
        let ctx = PathCtx::new("/p/build".into(), Some("/p".into()));
        assert_eq!(
            short_header(Path::new("/usr/include/c++/13/vector"), &ctx),
            "c++/13/vector"
        );
        assert_eq!(short_header(Path::new("/p/include/x.h"), &ctx), "include/x.h");
        assert_eq!(fmt_bytes(1_500_000), "1.5 MB");
    }
}
