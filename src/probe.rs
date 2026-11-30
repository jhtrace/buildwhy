//! `--probe`: measure what the build log can't tell, by running the
//! compiler again on a few files with the build's own flags (from
//! compile_commands.json).
//!
//! - For the slowest object files: how the time splits between the front
//!   end (parsing, templates) and the back end (optimising, generating
//!   code), with GCC's `-ftime-report` or clang's `-ftime-trace`, and how
//!   much of it is debug info (the same compile with `-g0`).
//! - For the targets that take the most compile time: which headers most
//!   of their files include, how long those take to parse, and how long a
//!   precompiled header of them takes to build and to load. That gives an
//!   estimate of what `target_precompile_headers` or a unity build would
//!   save.
//!
//! Nothing in the build directory is written: every output goes to a
//! temporary directory, and dependency-file flags are dropped. Commands are
//! run directly, never through a shell.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde::Serialize;

use crate::compdb::Compile;
use crate::paths::{self, PathCtx};
use crate::settings::CompilerKind;

pub struct Options {
    /// How many of the slowest files to break down.
    pub files: usize,
    /// How many targets to look at for precompiled headers.
    pub targets: usize,
}

/// The time in one compile, split up. All in milliseconds of CPU.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Breakdown {
    /// Parsing and semantic analysis, including headers and templates.
    pub frontend_ms: f64,
    /// Optimising and generating code.
    pub backend_ms: f64,
    /// Instantiating templates (part of the front end).
    pub templates_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileProbe {
    pub output: String,
    /// The time this step took in the build log.
    pub log_ms: u64,
    /// The time it took on its own, now.
    pub ms: u64,
    pub breakdown: Option<Breakdown>,
    /// How much faster it compiled with `-g0`, if it had debug info.
    pub debug_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeaderCost {
    pub path: String,
    /// Time to parse it on its own (with what it includes).
    pub ms: f64,
    /// Object files in the whole build that include it.
    pub includers: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TargetProbe {
    pub target: String,
    pub sources: usize,
    /// Headers most of the target's files include directly, in the order
    /// they were first included.
    pub headers: Vec<HeaderCost>,
    /// Time to parse all of them at once (less than the sum, since they
    /// share what they include).
    pub together_ms: f64,
    /// Time to build a precompiled header of them.
    pub pch_build_ms: f64,
    /// Time to load that precompiled header in a file. None if the
    /// compiler wouldn't use it.
    pub pch_load_ms: Option<f64>,
    /// Estimated parse time saved in each object file of the target with
    /// a precompiled header, before taking off the load time.
    #[serde(skip)]
    pub parse_saved_ms: BTreeMap<String, f64>,
    /// CPU time a precompiled header would save over the whole target.
    pub pch_saved_ms: f64,
    /// CPU time a unity build (batches of 8) would save.
    pub unity_saved_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProbeReport {
    pub files: Vec<FileProbe>,
    /// The breakdown summed over the files above.
    pub total: Breakdown,
    /// Log time divided by time on its own, for the files above. The
    /// savings estimated from probe times are scaled by it.
    pub load_factor: f64,
    pub targets: Vec<TargetProbe>,
    /// Probed headers, by estimated parse time over the whole build.
    pub headers: Vec<HeaderCost>,
    pub notes: Vec<String>,
}

/// Unity builds put this many files in one batch (CMake's default).
pub const UNITY_BATCH: usize = 8;
/// Most headers to time on their own per target.
const MAX_HEADERS: usize = 25;
/// Files whose `-H` output picks the headers of a target.
const SAMPLES: usize = 4;

/// What we know about the build that the probe needs.
pub struct Input<'a> {
    pub compiles: &'a [Compile],
    pub compiler: CompilerKind,
    /// Object file -> time in the build log.
    pub log_ms: &'a HashMap<String, u64>,
    /// Object file -> every header it includes (absolute paths).
    pub deps: &'a HashMap<String, HashSet<PathBuf>>,
    pub ctx: &'a PathCtx,
}

pub fn run(input: &Input, options: &Options) -> Result<ProbeReport, String> {
    let tmp = tempfile::Builder::new()
        .prefix("buildwhy-probe")
        .tempdir()
        .map_err(|e| format!("couldn't create a temporary directory: {e}"))?;
    let mut probe = Prober {
        input,
        tmp: tmp.path().to_path_buf(),
        counter: 0,
    };
    let mut report = ProbeReport::default();

    let mut by_time: Vec<&Compile> = input
        .compiles
        .iter()
        .filter(|c| input.log_ms.contains_key(&c.output))
        .collect();
    by_time.sort_by_key(|c| std::cmp::Reverse(input.log_ms[&c.output]));
    if by_time.is_empty() {
        report
            .notes
            .push("None of the compile commands match a step in the build log.".to_string());
        return Ok(report);
    }

    let picked = sample(by_time.len(), options.files);
    eprintln!("buildwhy: compiling {} files again...", picked.len());
    for c in picked.iter().map(|&i| by_time[i]) {
        match probe.file(c) {
            Ok(file) => report.files.push(file),
            Err(e) => report.notes.push(format!("`{}`: {e}", c.output)),
        }
    }
    for f in &report.files {
        if let Some(b) = &f.breakdown {
            report.total.frontend_ms += b.frontend_ms;
            report.total.backend_ms += b.backend_ms;
            report.total.templates_ms += b.templates_ms;
        }
    }
    let mut factors: Vec<f64> = report
        .files
        .iter()
        .filter(|f| f.ms > 0)
        .map(|f| f.log_ms as f64 / f.ms as f64)
        .collect();
    factors.sort_by(f64::total_cmp);
    report.load_factor = factors
        .get(factors.len() / 2)
        .copied()
        .unwrap_or(1.0)
        .clamp(0.5, 3.0);

    // Targets with the most compile time, and enough files to share work.
    let mut target_ms: HashMap<String, (u64, Vec<&Compile>)> = HashMap::new();
    for c in input.compiles {
        let entry = target_ms.entry(paths::cmake_target(&c.output)).or_default();
        entry.0 += input.log_ms.get(&c.output).copied().unwrap_or(0);
        entry.1.push(c);
    }
    let mut targets: Vec<(String, (u64, Vec<&Compile>))> = target_ms
        .into_iter()
        .filter(|(_, (_, list))| list.len() >= 2)
        .collect();
    targets.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
    for (target, (_, files)) in targets.into_iter().take(options.targets) {
        eprintln!("buildwhy: probing headers of {target}...");
        match probe.target(&target, &files) {
            Ok(Some(t)) => report.targets.push(t),
            Ok(None) => {}
            Err(e) => report.notes.push(format!("{target}: {e}")),
        }
    }

    let mut headers: HashMap<String, HeaderCost> = HashMap::new();
    for t in &report.targets {
        for h in &t.headers {
            headers.entry(h.path.clone()).or_insert_with(|| h.clone());
        }
    }
    report.headers = headers.into_values().collect();
    report.headers.sort_by(|a, b| {
        (b.ms * b.includers as f64)
            .total_cmp(&(a.ms * a.includers as f64))
            .then(a.path.cmp(&b.path))
    });
    Ok(report)
}

struct Prober<'a> {
    input: &'a Input<'a>,
    tmp: PathBuf,
    counter: usize,
}

struct Run {
    ms: f64,
    stderr: String,
}

impl Prober<'_> {
    fn file(&mut self, c: &Compile) -> Result<FileProbe, String> {
        let base = base_args(c);
        let source = c.file.to_string_lossy().into_owned();
        let object = self.temp_path("o");
        let compile = |extra: &[&str]| {
            let mut args = base.clone();
            args.extend(extra.iter().map(|s| s.to_string()));
            args.extend(["-c".into(), source.clone(), "-o".into(), object.clone()]);
            args
        };
        let plain = exec(&c.dir, &compile(&[]))?;

        let breakdown = match self.input.compiler {
            CompilerKind::Gcc => exec(&c.dir, &compile(&["-ftime-report"]))
                .ok()
                .and_then(|r| gcc_time_report(&r.stderr)),
            CompilerKind::Clang => exec(&c.dir, &compile(&["-ftime-trace"]))
                .ok()
                .and_then(|_| crate::files::read(&Path::new(&object).with_extension("json")).ok())
                .and_then(|text| clang_trace_totals(&text)),
            CompilerKind::Other => None,
        };

        let has_debug = base.iter().any(|a| a.starts_with("-g") && a != "-g0");
        let debug_ms = if has_debug {
            let mut args: Vec<String> = base.iter().filter(|a| !a.starts_with("-g")).cloned().collect();
            args.extend([
                "-g0".into(),
                "-c".into(),
                source.clone(),
                "-o".into(),
                object.clone(),
            ]);
            exec(&c.dir, &args)
                .ok()
                .map(|r| (plain.ms - r.ms).max(0.0).round() as u64)
        } else {
            None
        };
        Ok(FileProbe {
            output: c.output.clone(),
            log_ms: self.input.log_ms.get(&c.output).copied().unwrap_or(0),
            ms: plain.ms.round() as u64,
            breakdown,
            debug_ms,
        })
    }

    /// Header costs and precompiled-header estimate for one target.
    fn target(&mut self, target: &str, files: &[&Compile]) -> Result<Option<TargetProbe>, String> {
        let mut slowest: Vec<&&Compile> = files.iter().collect();
        slowest.sort_by_key(|c| std::cmp::Reverse(self.input.log_ms.get(&c.output).copied().unwrap_or(0)));
        let samples: Vec<&Compile> = slowest.iter().take(SAMPLES).map(|c| **c).collect();
        let model = samples[0];

        // Headers the sampled files include directly, in include order.
        let mut order: Vec<PathBuf> = Vec::new();
        let mut seen_in: HashMap<PathBuf, usize> = HashMap::new();
        for c in &samples {
            let mut args = base_args(c);
            args.extend([
                "-fsyntax-only".into(),
                "-H".into(),
                c.file.to_string_lossy().into_owned(),
            ]);
            let r = exec(&c.dir, &args)?;
            for header in direct_includes(&r.stderr, &c.dir) {
                if header == c.file || header.to_string_lossy().contains("cmake_pch") {
                    continue;
                }
                if !order.contains(&header) {
                    order.push(header.clone());
                }
                *seen_in.entry(header).or_default() += 1;
            }
        }
        let deps = self.input.deps;
        let with_deps: Vec<&&Compile> = files.iter().filter(|c| deps.contains_key(&c.output)).collect();
        let candidates: Vec<PathBuf> = order
            .into_iter()
            .filter(|h| seen_in[h] * 2 >= samples.len())
            .filter(|h| {
                with_deps.is_empty()
                    || with_deps.iter().filter(|c| deps[&c.output].contains(h)).count() * 2 >= with_deps.len()
            })
            .filter(|h| !h.to_string_lossy().contains(['"', '\n', '\r']))
            .take(MAX_HEADERS)
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }

        let ext = source_ext(model);
        let empty = self.write_source(&ext, "")?;
        let baseline = self.syntax_only(model, &empty)?;
        let mut headers = Vec::new();
        for h in &candidates {
            let src = self.write_source(&ext, &include_line(h))?;
            // A header that doesn't compile on its own is no candidate.
            if let Ok(ms) = self.syntax_only(model, &src) {
                headers.push((h.clone(), (ms - baseline).max(0.0)));
            }
        }
        if headers.is_empty() {
            return Ok(None);
        }
        let all: String = headers.iter().map(|(h, _)| include_line(h)).collect();
        let together_src = self.write_source(&ext, &all)?;
        let together = (self.syntax_only(model, &together_src)? - baseline).max(0.0);

        let (pch_build_ms, pch_load_ms) = self.pch(model, &ext, &all, baseline)?;

        let sum: f64 = headers.iter().map(|(_, ms)| ms).sum();
        let scale = if sum > 0.0 { together / sum } else { 0.0 };
        let mut parse_saved_ms = BTreeMap::new();
        for c in files {
            let saved: f64 = match deps.get(&c.output) {
                Some(included) => headers
                    .iter()
                    .filter(|(h, _)| included.contains(h))
                    .map(|(_, ms)| ms * scale)
                    .sum(),
                None => together,
            };
            parse_saved_ms.insert(c.output.clone(), saved);
        }
        let parse_total: f64 = parse_saved_ms.values().sum();
        let pch_saved_ms = match pch_load_ms {
            Some(load) => parse_total - load * files.len() as f64 - pch_build_ms,
            None => 0.0,
        };
        let unity_saved_ms = unity_saving(&parse_saved_ms);

        let includers = |h: &Path| deps.values().filter(|d| d.contains(h)).count();
        Ok(Some(TargetProbe {
            target: target.to_string(),
            sources: files.len(),
            headers: headers
                .iter()
                .map(|(h, ms)| HeaderCost {
                    path: self.input.ctx.display(&h.to_string_lossy()),
                    ms: *ms,
                    includers: includers(h),
                })
                .collect(),
            together_ms: together,
            pch_build_ms,
            pch_load_ms,
            parse_saved_ms,
            pch_saved_ms,
            unity_saved_ms,
        }))
    }

    /// Build a precompiled header from `text` and time loading it. Returns
    /// (build time, load time); the load time is None when the compiler
    /// refuses to use it.
    fn pch(
        &mut self,
        c: &Compile,
        ext: &str,
        text: &str,
        baseline: f64,
    ) -> Result<(f64, Option<f64>), String> {
        let dir = self.temp_path("pch");
        std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
        let header = format!("{dir}/pch.hxx");
        std::fs::write(&header, text).map_err(|e| e.to_string())?;
        let (lang, suffix) = match (ext, self.input.compiler) {
            ("c", CompilerKind::Clang) => ("c-header", "pch"),
            ("c", _) => ("c-header", "gch"),
            (_, CompilerKind::Clang) => ("c++-header", "pch"),
            _ => ("c++-header", "gch"),
        };
        let mut args = base_args(c);
        args.extend([
            "-x".into(),
            lang.into(),
            header.clone(),
            "-o".into(),
            format!("{header}.{suffix}"),
        ]);
        let build = exec(&c.dir, &args)?.ms;

        let empty = self.write_source(ext, "")?;
        let mut args = base_args(c);
        args.extend([
            "-fsyntax-only".into(),
            "-Winvalid-pch".into(),
            "-include".into(),
            header,
            empty,
        ]);
        let load = match exec(&c.dir, &args) {
            Ok(r) if !r.stderr.contains("invalid-pch") && !r.stderr.contains("not using") => {
                Some((r.ms - baseline).max(0.0))
            }
            _ => None,
        };
        Ok((build, load))
    }

    fn syntax_only(&self, c: &Compile, source: &str) -> Result<f64, String> {
        let mut args = base_args(c);
        args.extend(["-fsyntax-only".into(), source.to_string()]);
        // The quicker of two runs, since these are short.
        let first = exec(&c.dir, &args)?.ms;
        let second = exec(&c.dir, &args)?.ms;
        Ok(first.min(second))
    }

    fn temp_path(&mut self, ext: &str) -> String {
        self.counter += 1;
        self.tmp
            .join(format!("probe{}.{ext}", self.counter))
            .to_string_lossy()
            .into_owned()
    }

    fn write_source(&mut self, ext: &str, text: &str) -> Result<String, String> {
        let path = self.temp_path(ext);
        std::fs::write(&path, text).map_err(|e| format!("{path}: {e}"))?;
        Ok(path)
    }
}

/// Which of `n` files (slowest first) to compile again: the slowest half
/// of `k`, and the rest spread evenly over the others, so that the
/// estimates hold for the whole build and not only for the slow files.
fn sample(n: usize, k: usize) -> Vec<usize> {
    if k >= n {
        return (0..n).collect();
    }
    let top = k.div_ceil(2);
    let rest = k - top;
    let mut picked: Vec<usize> = (0..top).collect();
    for j in 1..=rest {
        picked.push(top + j * (n - top) / (rest + 1));
    }
    picked.dedup();
    picked
}

/// Saving from compiling the files in batches: each batch parses the
/// shared headers once instead of once per file.
fn unity_saving(parse_saved_ms: &BTreeMap<String, f64>) -> f64 {
    let saved: Vec<f64> = parse_saved_ms.values().copied().collect();
    saved
        .chunks(UNITY_BATCH)
        .map(|batch| {
            let k = batch.len() as f64;
            batch.iter().sum::<f64>() * (k - 1.0) / k
        })
        .sum()
}

fn include_line(header: &Path) -> String {
    format!("#include \"{}\"\n", header.to_string_lossy())
}

fn source_ext(c: &Compile) -> String {
    match c.file.extension().and_then(|e| e.to_str()) {
        Some("c") => "c".to_string(),
        _ => "cpp".to_string(),
    }
}

/// The compile command without its source file, output, dependency file
/// and other flags that would write files, and without `-Werror`.
pub fn base_args(c: &Compile) -> Vec<String> {
    const WITH_VALUE: &[&str] = &["-o", "-MF", "-MT", "-MQ", "-MJ", "--serialize-diagnostics"];
    const ALONE: &[&str] = &["-c", "-MD", "-MMD", "-MP", "-Werror"];
    let mut out = Vec::new();
    let mut iter = c.args.iter();
    while let Some(arg) = iter.next() {
        if WITH_VALUE.contains(&arg.as_str()) {
            iter.next();
        } else if ALONE.contains(&arg.as_str())
            || arg.starts_with("-Werror=")
            || arg.starts_with("-ftime-trace")
            || arg.starts_with("-save-temps")
            || (arg.starts_with("-o") && arg.len() > 2)
            || (arg.starts_with("-MJ") && arg.len() > 3)
            || paths::resolve(&c.dir, arg) == c.file
        {
            continue;
        } else {
            out.push(arg.clone());
        }
    }
    out
}

fn exec(dir: &Path, args: &[String]) -> Result<Run, String> {
    let (program, rest) = args.split_first().ok_or("empty compile command")?;
    let start = Instant::now();
    let output = Command::new(program)
        .args(rest)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("couldn't run `{program}`: {e}"))?;
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let first = stderr.lines().find(|l| l.contains("error")).unwrap_or("").trim();
        return Err(format!("the compiler failed: {first}"));
    }
    Ok(Run { ms, stderr })
}

/// The headers in `-H` output at depth one (`. /path/to/header.h`).
fn direct_includes(stderr: &str, dir: &Path) -> Vec<PathBuf> {
    stderr
        .lines()
        .filter_map(|line| line.strip_prefix(". "))
        .map(|path| paths::resolve(dir, path.trim()))
        .collect()
}

/// GCC `-ftime-report`. Uses the user + sys columns of the phase lines:
///
/// ```text
///  phase parsing                      :   0.22 ( 59%)   0.17 ( 85%)   0.44 ( 68%)    52M ( 71%)
/// ```
fn gcc_time_report(stderr: &str) -> Option<Breakdown> {
    let mut b = Breakdown::default();
    let mut found = false;
    for line in stderr.lines() {
        let Some((name, values)) = line.split_once(" : ") else {
            continue;
        };
        // Numbers in parentheses are percentages; the first two others are
        // user and system time in seconds.
        let mut seconds = values
            .split_whitespace()
            .filter(|w| !w.starts_with('(') && !w.ends_with(')'))
            .filter_map(|w| w.parse::<f64>().ok());
        let (Some(usr), Some(sys)) = (seconds.next(), seconds.next()) else {
            continue;
        };
        let ms = (usr + sys) * 1000.0;
        match name.trim() {
            "phase setup" | "phase parsing" | "phase lang. deferred" => b.frontend_ms += ms,
            "phase opt and generate" | "phase last asm" | "phase finalize" => b.backend_ms += ms,
            "template instantiation" => b.templates_ms += ms,
            _ => continue,
        }
        found = true;
    }
    found.then_some(b)
}

/// Totals from a clang `-ftime-trace` file.
fn clang_trace_totals(text: &str) -> Option<Breakdown> {
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let mut b = Breakdown::default();
    let mut found = false;
    for event in json.get("traceEvents")?.as_array()? {
        let name = event.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let ms = event.get("dur").and_then(|d| d.as_f64()).unwrap_or(0.0) / 1000.0;
        match name {
            "Total Frontend" => b.frontend_ms += ms,
            "Total Backend" => b.backend_ms += ms,
            "Total InstantiateFunction" | "Total InstantiateClass" => b.templates_ms += ms,
            _ => continue,
        }
        found = true;
    }
    found.then_some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(args: &[&str]) -> Compile {
        Compile {
            dir: "/b/lib".into(),
            file: "/s/a.cc".into(),
            output: "lib/CMakeFiles/core.dir/a.cc.o".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        }
    }

    #[test]
    fn drops_outputs_and_source() {
        let c = compile(&[
            "c++",
            "-I/s",
            "-O2",
            "-Werror",
            "-MD",
            "-MT",
            "x",
            "-MF",
            "a.d",
            "-o",
            "a.o",
            "-c",
            "/s/a.cc",
            "-ftime-trace",
            "-Werror=format",
        ]);
        assert_eq!(base_args(&c), ["c++", "-I/s", "-O2"]);
        let c = compile(&["c++", "-oa.o", "-c", "../../s/a.cc"]);
        assert_eq!(base_args(&c), ["c++"]);
    }

    #[test]
    fn reads_gcc_report() {
        let text = "\
Time variable                                   usr           sys          wall           GGC
 phase setup                        :   0.00 (  0%)   0.00 (  0%)   0.01 (  2%)  1890k (  3%)
 phase parsing                      :   0.22 ( 59%)   0.17 ( 85%)   0.44 ( 68%)    52M ( 71%)
 phase lang. deferred               :   0.03 (  8%)   0.02 ( 10%)   0.04 (  6%)  8166k ( 11%)
 phase opt and generate             :   0.11 ( 30%)   0.01 (  5%)   0.15 ( 23%)    10M ( 15%)
 template instantiation             :   0.07 ( 19%)   0.04 ( 20%)   0.12 ( 18%)    15M ( 22%)
 TOTAL                              :   0.37          0.20          0.65           73M
a.cc:3:1: warning: something: odd
";
        let b = gcc_time_report(text).unwrap();
        assert!((b.frontend_ms - 440.0).abs() < 0.01);
        assert!((b.backend_ms - 120.0).abs() < 0.01);
        assert!((b.templates_ms - 110.0).abs() < 0.01);
        assert!(gcc_time_report("nothing here").is_none());
    }

    #[test]
    fn reads_clang_totals() {
        let text = r#"{"traceEvents":[
          {"ph":"X","name":"Total Frontend","dur":3000},
          {"ph":"X","name":"Total Backend","dur":1000},
          {"ph":"X","name":"Total InstantiateFunction","dur":500}
        ]}"#;
        let b = clang_trace_totals(text).unwrap();
        assert_eq!((b.frontend_ms, b.backend_ms, b.templates_ms), (3.0, 1.0, 0.5));
    }

    #[test]
    fn reads_direct_includes() {
        let text = ". /usr/include/c++/13/map\n.. /usr/include/c++/13/bits/x.h\n. ./p.hxx\nMultiple include guards may be useful for:\n/x.h\n";
        assert_eq!(
            direct_includes(text, Path::new("/b")),
            [
                PathBuf::from("/usr/include/c++/13/map"),
                PathBuf::from("/b/p.hxx")
            ]
        );
    }

    #[test]
    fn samples_spread_out() {
        assert_eq!(sample(3, 8), [0, 1, 2]);
        assert_eq!(sample(100, 6), [0, 1, 2, 27, 51, 75]);
    }

    #[test]
    fn unity_batches() {
        let saved: BTreeMap<String, f64> = (0..10).map(|i| (format!("{i:02}.o"), 100.0)).collect();
        // A batch of 8 saves 7 parses, a batch of 2 saves 1.
        assert!((unity_saving(&saved) - 800.0).abs() < 0.01);
    }
}
