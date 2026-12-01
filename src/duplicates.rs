//! `buildwhy duplicates`: code that many files compile and the linker then
//! throws away.
//!
//! A template instantiated in a header, or an inline function, is compiled
//! into every object file that uses it. The linker keeps one copy and drops
//! the rest. All of them cost compile time. `nm` shows these as weak
//! symbols in the object files, so counting the same symbol across objects
//! says how much was compiled for nothing.
//!
//! The bytes are turned into time by compiling a few files twice, once in
//! full and once with `-fsyntax-only`: the difference is the time spent
//! generating code, per byte of the object file. With the log of a full
//! build, the result is also priced in wall time by replaying the build
//! (see `schedule`).
//!
//! Nothing is written to the build directory. Commands run directly, never
//! through a shell.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde::Serialize;

use crate::compdb::Compile;
use crate::includes::fmt_bytes;
use crate::probe::base_args;
use crate::render::{Block, code, fmt_ms, fmt_ms_f64, plural, table};
use crate::schedule::Replay;

pub struct Options {
    /// Objects read at once.
    pub jobs: usize,
    pub top: usize,
    /// Files compiled to measure how long generating code takes.
    pub samples: usize,
}

/// What the fix for a group looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Members of one class template instantiation, like `Foo<int>`.
    ClassTemplate,
    /// One function template instantiation, like `parse<int>`.
    FunctionTemplate,
    /// An inline function (or variable) defined in a header.
    Inline,
}

/// Duplicated code of one template (all its instantiations) or one inline
/// function.
#[derive(Debug, Clone, Serialize)]
pub struct Group {
    /// The template without its arguments, like `ns::Box`, or the function.
    pub name: String,
    pub kind: Kind,
    /// Instantiations with copies, like `ns::Box<int>` and `ns::Box<char>`.
    pub instances: usize,
    /// The one with the most bytes thrown away, as the demangler writes it.
    pub example: String,
    /// Object files with a copy (the most for any of its symbols).
    pub objects: usize,
    pub symbols: usize,
    /// Bytes in all copies but one.
    pub duplicate_bytes: u64,
    /// Estimated time spent generating those copies.
    pub ms: Option<f64>,
    /// How much sooner a full build would end without them.
    pub wall_saving_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DuplicateReport {
    pub objects: usize,
    /// Objects nm couldn't read (missing, or not built yet).
    pub failed: usize,
    /// Code and data defined in all object files.
    pub defined_bytes: u64,
    /// The part of it the linker throws away.
    pub duplicate_bytes: u64,
    /// Time to generate a byte of object code, measured.
    pub ms_per_kb: Option<f64>,
    pub timed_files: usize,
    /// Estimated CPU time spent on the duplicates.
    pub ms: Option<f64>,
    /// How much sooner a full build would end without any of them.
    pub wall_saving_ms: Option<u64>,
    pub replay_jobs: Option<usize>,
    pub groups: Vec<Group>,
    pub notes: Vec<String>,
}

/// One symbol nm lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub size: u64,
}

/// With a replay, this many times `top` groups are priced in wall time.
const CANDIDATES: usize = 5;
const MAX_REPLAYS: usize = 200;

pub fn run(
    compiles: &[Compile],
    build_dir: &Path,
    options: &Options,
    durations: &HashMap<String, u64>,
    replay: Option<&Replay>,
) -> DuplicateReport {
    // Weak symbols of each object, and everything it defines.
    let read: Mutex<Vec<(usize, Vec<Symbol>, u64)>> = Mutex::new(Vec::new());
    let failed = AtomicUsize::new(0);
    let not_elf = AtomicUsize::new(0);
    let next = AtomicUsize::new(0);
    let jobs = options.jobs.clamp(1, compiles.len().max(1));
    eprintln!(
        "buildwhy: reading symbols of {}...",
        plural(compiles.len(), "object file", "object files")
    );
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(c) = compiles.get(i) else { break };
                    let object = build_dir.join(&c.output);
                    if object.is_file() && !is_elf(&object) {
                        not_elf.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    match symbols(&object) {
                        Ok((weak, defined)) => {
                            let mut read = read.lock().unwrap_or_else(|e| e.into_inner());
                            read.push((i, weak, defined));
                        }
                        Err(_) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let mut read = read.into_inner().unwrap_or_else(|e| e.into_inner());
    read.sort_by_key(|(i, _, _)| *i);

    let mut report = DuplicateReport {
        objects: read.len(),
        failed: failed.into_inner(),
        defined_bytes: read.iter().map(|(_, _, d)| d).sum(),
        ..DuplicateReport::default()
    };
    let not_elf = not_elf.into_inner();
    if not_elf > 0 {
        report.notes.push(format!(
            "{} not in ELF format (the object format on Linux and most other Unix \
             systems), so they were skipped. Mach-O (macOS) and COFF (Windows) object files don't \
             give symbol sizes the same way.",
            plural(not_elf, "object file is", "object files are")
        ));
    }
    if report.failed > 0 {
        report.notes.push(format!(
            "Couldn't read the symbols of {}. They need `nm` on the PATH and a build that has \
             finished.",
            plural(report.failed, "object file", "object files")
        ));
    }

    // Each symbol's copies: (object, size).
    let mut copies: HashMap<&str, Vec<(usize, u64)>> = HashMap::new();
    for (index, weak, _) in &read {
        for sym in weak {
            let list = copies.entry(&sym.name).or_default();
            // Constructors and destructors have two symbols with the same
            // name (often at the same address), so count one per object.
            match list.last_mut() {
                Some(last) if last.0 == *index => last.1 = last.1.max(sym.size),
                _ => list.push((*index, sym.size)),
            }
        }
    }
    // The copy the linker keeps doesn't matter; count it in the object that
    // compiles fastest, where an explicit instantiation would go.
    let compile_ms = |index: usize| durations.get(&compiles[index].output).copied().unwrap_or(0);
    // Group -> (kind, symbols, most copies, duplicate bytes, bytes per object)
    let mut groups: HashMap<String, GroupTotal> = HashMap::new();
    for (name, list) in &copies {
        if list.len() < 2 {
            continue;
        }
        let keep = list
            .iter()
            .min_by_key(|(index, _)| (compile_ms(*index), *index))
            .map(|(index, _)| *index);
        let (instance, kind) = group_of(name);
        let g = groups
            .entry(template_name(&instance))
            .or_insert_with(|| GroupTotal::new(kind));
        g.symbols += 1;
        g.objects = g.objects.max(list.len());
        for &(index, size) in list {
            if Some(index) != keep {
                g.bytes += size;
                *g.by_object.entry(index).or_default() += size;
                *g.instances.entry(instance.clone()).or_default() += size;
            }
        }
    }
    report.duplicate_bytes = groups.values().map(|g| g.bytes).sum();

    let sizes: Vec<(usize, u64)> = read.iter().map(|(i, _, d)| (*i, *d)).collect();
    let rates = time_samples(compiles, &sizes, options.samples);
    report.timed_files = rates.len();
    let ms_per_byte = median(rates);
    report.ms_per_kb = ms_per_byte.map(|r| r * 1000.0);
    report.ms = ms_per_byte.map(|r| r * report.duplicate_bytes as f64);

    let mut sorted: Vec<(String, GroupTotal)> = groups.into_iter().collect();
    sorted.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes).then(a.0.cmp(&b.0)));

    let replay = match (replay, ms_per_byte) {
        (Some(replay), Some(rate)) => {
            let in_log = compiles.iter().filter(|c| replay.has(&c.output)).count();
            if in_log * 10 >= compiles.len() * 9 {
                Some((replay, rate))
            } else {
                report.notes.push(
                    "The build log doesn't hold a full build, so there are no wall times. Build \
                     from an empty build directory first, or use `buildwhy measure --duplicates`."
                        .into(),
                );
                None
            }
        }
        _ => None,
    };
    let mut rows: Vec<Group> = Vec::new();
    if let Some((replay, rate)) = replay {
        let faster = |by_object: &HashMap<usize, u64>| {
            let mut out: HashMap<String, u64> = HashMap::new();
            for (&index, &bytes) in by_object {
                *out.entry(compiles[index].output.clone()).or_default() +=
                    (bytes as f64 * rate).round() as u64;
            }
            out
        };
        let mut all: HashMap<usize, u64> = HashMap::new();
        for (_, g) in &sorted {
            for (&index, &bytes) in &g.by_object {
                *all.entry(index).or_default() += bytes;
            }
        }
        report.wall_saving_ms = Some(replay.saving(&faster(&all)));
        report.replay_jobs = Some(replay.jobs());
        sorted.truncate(
            options
                .top
                .saturating_mul(CANDIDATES)
                .min(MAX_REPLAYS)
                .max(options.top),
        );
        eprintln!(
            "buildwhy: replaying the build for {}...",
            plural(sorted.len(), "group", "groups")
        );
        for (name, g) in &sorted {
            let mut row = g.row(name, Some(rate));
            row.wall_saving_ms = Some(replay.saving(&faster(&g.by_object)));
            rows.push(row);
        }
        // Most wall time first; bytes break ties (the sort is stable).
        rows.sort_by_key(|r| std::cmp::Reverse(r.wall_saving_ms));
    } else {
        rows = sorted.iter().map(|(name, g)| g.row(name, ms_per_byte)).collect();
    }
    rows.truncate(options.top);
    report.groups = rows;

    if ms_per_byte.is_none() && report.objects > 0 {
        report
            .notes
            .push("Couldn't time any file, so there are sizes but no times.".into());
    }
    report
}

struct GroupTotal {
    kind: Kind,
    symbols: usize,
    objects: usize,
    bytes: u64,
    /// Duplicate bytes in each object (index into the compile list).
    by_object: HashMap<usize, u64>,
    /// Duplicate bytes of each instantiation.
    instances: HashMap<String, u64>,
}

impl GroupTotal {
    fn new(kind: Kind) -> GroupTotal {
        GroupTotal {
            kind,
            symbols: 0,
            objects: 0,
            bytes: 0,
            by_object: HashMap::new(),
            instances: HashMap::new(),
        }
    }

    fn row(&self, name: &str, ms_per_byte: Option<f64>) -> Group {
        let example = self
            .instances
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
            .map(|(name, _)| name.clone())
            .unwrap_or_default();
        Group {
            name: name.to_string(),
            kind: self.kind,
            instances: self.instances.len(),
            example,
            objects: self.objects,
            symbols: self.symbols,
            duplicate_bytes: self.bytes,
            ms: ms_per_byte.map(|r| r * self.bytes as f64),
            wall_saving_ms: None,
        }
    }
}

/// The weak symbols an object defines (the ones the linker deduplicates),
/// and the total size of everything it defines.
/// ELF object files start with 0x7f 'E' 'L' 'F'.
fn is_elf(object: &Path) -> bool {
    let mut magic = [0u8; 4];
    std::fs::File::open(object)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic))
        .is_ok_and(|()| magic == *b"\x7fELF")
}

fn symbols(object: &Path) -> Result<(Vec<Symbol>, u64), String> {
    // An absolute path can't be taken for an option. (LLVM's nm doesn't
    // accept `--` before file names.)
    let object = std::path::absolute(object).map_err(|e| e.to_string())?;
    let output = Command::new("nm")
        .args(["--defined-only", "-C", "-S"])
        .arg(&object)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run nm: {e}"))?;
    if !output.status.success() {
        return Err("nm failed".into());
    }
    Ok(parse_nm(&String::from_utf8_lossy(&output.stdout)))
}

/// Parse `nm --defined-only -C -S` output: address, size, type, name.
pub fn parse_nm(text: &str) -> (Vec<Symbol>, u64) {
    let mut weak = Vec::new();
    let mut defined = 0;
    for line in text.lines() {
        let mut parts = line.splitn(4, ' ');
        let (Some(_), Some(size), Some(kind), Some(name)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let Ok(size) = u64::from_str_radix(size, 16) else {
            continue;
        };
        defined += size;
        // W/V: weak code/data, u: a "unique" global (static data members of
        // templates). Lowercase w/v are weak references, not definitions.
        if matches!(kind, "W" | "V" | "u") {
            weak.push(Symbol {
                name: name.to_string(),
                size,
            });
        }
    }
    (weak, defined)
}

/// The class instantiation or function a symbol belongs to.
pub fn group_of(name: &str) -> (String, Kind) {
    for prefix in [
        "vtable for ",
        "VTT for ",
        "typeinfo for ",
        "typeinfo name for ",
        "construction vtable for ",
    ] {
        if let Some(class) = name.strip_prefix(prefix) {
            let kind = if class.ends_with('>') {
                Kind::ClassTemplate
            } else {
                Kind::Inline
            };
            return (class.to_string(), kind);
        }
    }
    let name = name.strip_prefix("guard variable for ").unwrap_or(name);
    let function = without_return_type(without_parameters(name));
    // `ns::Foo<int>::bar` belongs to `ns::Foo<int>`.
    if let Some(cut) = last_scope(function)
        && function[..cut].ends_with('>')
    {
        return (function[..cut].to_string(), Kind::ClassTemplate);
    }
    let kind = if function.ends_with('>') {
        Kind::FunctionTemplate
    } else {
        Kind::Inline
    };
    (function.to_string(), kind)
}

/// `ns::Box<int>::Inner<char>` -> `ns::Box::Inner`, so that all
/// instantiations of a template count together. Operators are left alone:
/// their `<` can't be told from a bracket.
pub fn template_name(name: &str) -> String {
    if name.contains("operator") {
        return name.to_string();
    }
    let mut out = String::new();
    let mut depth = 0;
    for c in name.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// `foo<int>(int) const` -> `foo<int>`. `operator()` keeps its parentheses.
fn without_parameters(name: &str) -> &str {
    let mut depth = 0i32;
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'{' | b'[' => depth += 1,
            b'>' | b'}' | b']' => depth -= 1,
            b'(' if depth <= 0 => {
                if bytes[..i].ends_with(b"operator") {
                    // `operator()(...)`: the first pair is the name.
                    i += 2;
                    continue;
                }
                return &name[..i];
            }
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        // `operator<` and `operator<<` aren't brackets.
        if bytes[..=i].ends_with(b"operator") {
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b'<' | b'>' | b'=' | b'-') {
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    name
}

/// `int ns::parse<int>` -> `ns::parse<int>`: function templates carry their
/// return type in front.
fn without_return_type(name: &str) -> &str {
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in name.char_indices() {
        match c {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            ' ' if depth == 0 && !name.as_bytes()[..i].ends_with(b"operator") => start = i + 1,
            _ => {}
        }
    }
    &name[start..]
}

/// Where the last top-level `::` starts.
fn last_scope(name: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut last = None;
    let bytes = name.as_bytes();
    for i in 0..bytes.len() {
        match bytes[i] {
            b'<' | b'(' | b'{' | b'[' => depth += 1,
            b'>' | b')' | b'}' | b']' => depth -= 1,
            b':' if depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b':' => last = Some(i),
            _ => {}
        }
    }
    // `operator<` inside the last part would have thrown the count off.
    last.filter(|_| depth == 0)
}

/// Time to generate code, in ms per byte of object file, for a few files:
/// a full compile minus a parse-only one.
fn time_samples(compiles: &[Compile], sizes: &[(usize, u64)], count: usize) -> Vec<f64> {
    let mut by_size: Vec<(usize, u64)> = sizes.iter().filter(|s| s.1 > 0).copied().collect();
    by_size.sort_by_key(|s| (s.1, s.0));
    if by_size.is_empty() || count == 0 {
        return Vec::new();
    }
    let Ok(dir) = tempfile::tempdir() else {
        return Vec::new();
    };
    let count = count.min(by_size.len());
    eprintln!("buildwhy: timing {}...", plural(count, "file", "files"));
    let mut rates = Vec::new();
    for k in 0..count {
        let (index, bytes) = by_size[(by_size.len() - 1) * (k + 1) / count];
        let c = &compiles[index];
        let file = c.file.to_string_lossy().into_owned();
        let out: PathBuf = dir.path().join("sample.o");
        let mut full = base_args(c);
        full.extend([
            "-c".into(),
            file.clone(),
            "-o".into(),
            out.to_string_lossy().into_owned(),
        ]);
        let mut parse = base_args(c);
        parse.extend(["-fsyntax-only".into(), file]);
        let (Some(full_ms), Some(parse_ms)) = (time(&c.dir, &full), time(&c.dir, &parse)) else {
            continue;
        };
        // A tiny file can parse as slowly as it compiles; that's no time
        // spent on code, not a failed sample.
        rates.push((full_ms - parse_ms).max(0.0) / bytes as f64);
    }
    rates
}

fn time(dir: &Path, args: &[String]) -> Option<f64> {
    let (program, rest) = args.split_first()?;
    let start = Instant::now();
    let ok = Command::new(program)
        .args(rest)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    ok.then(|| start.elapsed().as_secs_f64() * 1000.0)
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

/// Long template names cut in the middle to fit a table.
fn short(name: &str) -> String {
    const MAX: usize = 90;
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= MAX {
        return name.to_string();
    }
    let head: String = chars[..MAX / 2].iter().collect();
    let tail: String = chars[chars.len() - (MAX / 2 - 3)..].iter().collect();
    format!("{head}...{tail}")
}

pub fn to_blocks(r: &DuplicateReport) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("What does the linker throw away?".into())];
    if r.objects == 0 {
        blocks.push(Block::Para("No object file could be read.".into()));
        blocks.extend(r.notes.iter().map(|n| Block::Para(n.clone())));
        return blocks;
    }
    let share = 100.0 * r.duplicate_bytes as f64 / r.defined_bytes.max(1) as f64;
    let mut intro = format!(
        "The {} define {} of code and data. {} of it ({share:.0}%) are extra copies of templates \
         and inline functions that other files compile too. The linker keeps one copy and drops \
         the rest.",
        plural(r.objects, "object file", "object files"),
        fmt_bytes(r.defined_bytes),
        fmt_bytes(r.duplicate_bytes),
    );
    if let (Some(rate), Some(ms)) = (r.ms_per_kb, r.ms) {
        intro.push_str(&format!(
            " Generating code takes about {} per KB here (timed on {}), so the copies cost about \
             {} of CPU time.",
            fmt_ms_f64(rate),
            plural(r.timed_files, "file", "files"),
            fmt_ms_f64(ms)
        ));
    }
    if let (Some(saving), Some(jobs)) = (r.wall_saving_ms, r.replay_jobs) {
        intro.push_str(&format!(
            " Replaying the last build ({}) without any of them, it would end {} sooner.",
            plural(jobs, "job", "jobs"),
            fmt_ms(saving)
        ));
    }
    blocks.push(Block::Para(intro));

    if !r.groups.is_empty() {
        let priced = r.replay_jobs.is_some();
        blocks.push(Block::Para(
            "What is copied the most, by template (all its instantiations together) or inline \
             function. \"Most copies\" is how many object files compile the same instantiation:"
                .into(),
        ));
        let rows = r
            .groups
            .iter()
            .map(|g| {
                let kind = match g.kind {
                    Kind::ClassTemplate => "class template",
                    Kind::FunctionTemplate => "function template",
                    Kind::Inline => "inline",
                };
                let mut row = vec![
                    code(&short(&g.name)),
                    kind.to_string(),
                    g.instances.to_string(),
                    g.objects.to_string(),
                    fmt_bytes(g.duplicate_bytes),
                    g.ms.map_or("-".into(), fmt_ms_f64),
                ];
                if priced {
                    row.push(g.wall_saving_ms.map_or("-".into(), fmt_ms));
                }
                row
            })
            .collect();
        if priced {
            blocks.push(table(
                &[
                    "Code",
                    "Kind",
                    "Instances",
                    "Most copies",
                    "Thrown away",
                    "CPU time",
                    "Build ends sooner",
                ],
                &[2, 3, 4, 5, 6],
                rows,
            ));
        } else {
            blocks.push(table(
                &[
                    "Code",
                    "Kind",
                    "Instances",
                    "Most copies",
                    "Thrown away",
                    "CPU time",
                ],
                &[2, 3, 4, 5],
                rows,
            ));
        }
    }
    blocks.push(Block::List(vec![
        "Class template: put `extern template class Foo<int>;` after the template in its header, \
         and `template class Foo<int>;` in one .cpp file. Every other file then uses that copy \
         instead of compiling its own."
            .into(),
        "Function template: the same with the function, `extern template int parse<int>(const \
         char*);` in the header and `template int parse<int>(const char*);` in one .cpp file."
            .into(),
        "Inline function: if it isn't small, move its body from the header into a .cpp file.".into(),
        "Only do this for templates of your own, or standard ones used with your own types. With \
         optimization on, some copies are inlined anyway, so the saving is smaller than in a \
         debug build."
            .into(),
    ]));
    blocks.extend(r.notes.iter().map(|n| Block::Para(n.clone())));
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nm_output() {
        let text = "\
0000000000000000 000000000000002a W int ns::parse<int>(char const*)
0000000000000000 0000000000000010 T main
0000000000000000 0000000000000008 V vtable for ns::Box<int>
0000000000000000 0000000000000004 u ns::Box<int>::count
0000000000000000 w __gmon_start__
                 U puts
";
        let (weak, defined) = parse_nm(text);
        assert_eq!(defined, 0x2a + 0x10 + 8 + 4);
        let names: Vec<&str> = weak.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "int ns::parse<int>(char const*)",
                "vtable for ns::Box<int>",
                "ns::Box<int>::count"
            ]
        );
        assert_eq!(weak[0].size, 0x2a);
    }

    #[test]
    fn groups() {
        let check = |symbol: &str, name: &str, kind: Kind| {
            assert_eq!(group_of(symbol), (name.to_string(), kind), "{symbol}");
        };
        check(
            "int fmt::detail::format_float<double>(double, int, fmt::format_specs const&)",
            "fmt::detail::format_float<double>",
            Kind::FunctionTemplate,
        );
        check(
            "std::vector<int, std::allocator<int> >::push_back(int const&)",
            "std::vector<int, std::allocator<int> >",
            Kind::ClassTemplate,
        );
        check(
            "fmt::basic_appender<char> fmt::write<char, fmt::basic_appender<char> >(fmt::basic_appender<char>, int)",
            "fmt::write<char, fmt::basic_appender<char> >",
            Kind::FunctionTemplate,
        );
        check("ns::helper(int)", "ns::helper", Kind::Inline);
        check("ns::Widget::size() const", "ns::Widget::size", Kind::Inline);
        check("vtable for ns::Box<int>", "ns::Box<int>", Kind::ClassTemplate);
        check("typeinfo for ns::Shape", "ns::Shape", Kind::Inline);
        check(
            "ns::Box<int>::operator()(int) const",
            "ns::Box<int>",
            Kind::ClassTemplate,
        );
        check(
            "bool ns::operator< <int>(ns::Box<int> const&, ns::Box<int> const&)",
            "ns::operator< <int>",
            Kind::FunctionTemplate,
        );
        check(
            "ns::Box<int>::get()::{lambda(int)#1}::operator()(int) const",
            "ns::Box<int>",
            Kind::ClassTemplate,
        );
        check(
            "guard variable for ns::Box<int>::count",
            "ns::Box<int>",
            Kind::ClassTemplate,
        );
    }

    #[test]
    fn template_names() {
        assert_eq!(template_name("ns::Box<int>::Inner<char>"), "ns::Box::Inner");
        assert_eq!(
            template_name("fmt::write<char, fmt::basic_appender<char> >"),
            "fmt::write"
        );
        assert_eq!(template_name("ns::helper"), "ns::helper");
        assert_eq!(template_name("ns::operator< <int>"), "ns::operator< <int>");
    }

    #[test]
    fn long_names_are_cut() {
        let name = format!("a{}z", "x".repeat(200));
        let cut = short(&name);
        assert_eq!(cut.chars().count(), 90);
        assert!(cut.starts_with('a') && cut.ends_with('z') && cut.contains("..."));
        assert_eq!(short("abc"), "abc");
    }
}
