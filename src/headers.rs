//! `buildwhy headers`: which headers are expensive.
//!
//! Two different costs:
//! - touching a header recompiles every object file that includes it
//!   (from the dependency info plus the last compile times);
//! - parsing a header takes time in every file that includes it
//!   (from clang's -ftime-trace output, if there is any).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::Serialize;

use crate::build_log::BuildLog;
use crate::deps::DepsEntry;
use crate::paths::{self, PathCtx, StepKind};
use crate::rebuild::TargetCount;
use crate::render::{Block, fmt_ms, fmt_ms_f64, plural, table};
use crate::trace::TraceSummary;

#[derive(Debug, Clone, Serialize)]
pub struct HeaderStat {
    pub path: String,
    /// In the source or build tree (not a system or third-party header).
    pub project: bool,
    /// Number of object files that depend on this header.
    pub includers: usize,
    /// CPU time to recompile all of them, from their last compile times.
    pub rebuild_ms: u64,
    /// Time clang spent parsing this header, summed over all traced files.
    pub parse_ms: Option<f64>,
    /// Number of traced files that parsed this header.
    pub parse_tus: usize,
    /// The target with the most object files that include this header, and
    /// how many of its object files do.
    pub main_target: Option<TargetCount>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeaderReport {
    pub objects: usize,
    pub stale_objects: usize,
    pub traces: usize,
    pub has_timing: bool,
    pub costly_to_touch: Vec<HeaderStat>,
    pub costly_to_parse: Vec<HeaderStat>,
    pub notes: Vec<String>,
}

pub struct Options {
    pub include_system: bool,
    pub top: usize,
}

pub fn analyze(
    deps: &[DepsEntry],
    traces: &[TraceSummary],
    log: Option<&BuildLog>,
    ctx: &PathCtx,
    options: &Options,
) -> HeaderReport {
    let durations = log.map(|l| l.latest_durations()).unwrap_or_default();
    let has_traces = !traces.is_empty();
    let mut stats: HashMap<PathBuf, HeaderStat> = HashMap::new();

    let new_stat = |raw: &str| HeaderStat {
        path: ctx.display(raw),
        project: ctx.is_project(raw),
        includers: 0,
        rebuild_ms: 0,
        parse_ms: has_traces.then_some(0.0),
        parse_tus: 0,
        main_target: None,
    };
    // Header -> target -> number of its objects that include the header.
    let mut targets: HashMap<PathBuf, HashMap<String, usize>> = HashMap::new();

    // Only compile steps. Newer CMake also records deps for link steps,
    // and those list object files and libraries, not headers.
    let deps: Vec<&DepsEntry> = deps
        .iter()
        .filter(|d| paths::step_kind(&d.output) == StepKind::Compile)
        .collect();

    for entry in &deps {
        let compile_ms = durations.get(&entry.output).copied().unwrap_or(0);
        // The same header can be listed twice under different spellings.
        let mut seen = HashSet::new();
        for dep in &entry.deps {
            let abs = ctx.abs(dep);
            if paths::is_source_file(dep) || !seen.insert(abs.clone()) {
                continue;
            }
            *targets
                .entry(abs.clone())
                .or_default()
                .entry(paths::cmake_target(&entry.output))
                .or_default() += 1;
            let stat = stats.entry(abs).or_insert_with(|| new_stat(dep));
            stat.includers += 1;
            stat.rebuild_ms += compile_ms;
        }
    }

    for trace in traces {
        for (path, us) in &trace.source_us {
            let raw = path.to_string_lossy();
            if paths::is_source_file(&raw) {
                continue;
            }
            let stat = stats.entry(path.clone()).or_insert_with(|| new_stat(&raw));
            stat.parse_ms = Some(stat.parse_ms.unwrap_or(0.0) + *us as f64 / 1000.0);
            stat.parse_tus += 1;
        }
    }

    for (path, stat) in stats.iter_mut() {
        stat.main_target = targets.get(path).and_then(|counts| {
            let (name, count) = counts.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))?;
            Some(TargetCount {
                target: name.clone(),
                count: *count,
            })
        });
    }
    let all: Vec<HeaderStat> = stats.into_values().collect();

    let mut costly_to_touch: Vec<HeaderStat> = all
        .iter()
        .filter(|h| h.includers > 0 && (options.include_system || h.project))
        .cloned()
        .collect();
    costly_to_touch.sort_by(|a, b| {
        b.rebuild_ms
            .cmp(&a.rebuild_ms)
            .then(b.includers.cmp(&a.includers))
            .then(a.path.cmp(&b.path))
    });
    costly_to_touch.truncate(options.top);

    let mut costly_to_parse: Vec<HeaderStat> = all.into_iter().filter(|h| h.parse_tus > 0).collect();
    costly_to_parse.sort_by(|a, b| {
        let a_ms = a.parse_ms.unwrap_or(0.0);
        let b_ms = b.parse_ms.unwrap_or(0.0);
        b_ms.total_cmp(&a_ms).then(a.path.cmp(&b.path))
    });
    costly_to_parse.truncate(options.top);

    let has_timing = deps.iter().any(|d| durations.contains_key(&d.output));
    let stale_objects = deps.iter().filter(|d| d.stale).count();

    let mut notes = Vec::new();
    if deps.is_empty() {
        notes.push("There is no header dependency data yet. Build the project first.".to_string());
    } else if !has_timing {
        notes.push(
            "No build times recorded, so headers are ranked by how many files include them.".to_string(),
        );
    }
    if !has_traces {
        notes.push(
            "No clang -ftime-trace files found. With clang, configure with \
             `-DCMAKE_CXX_FLAGS=-ftime-trace` and rebuild to see parse times too."
                .to_string(),
        );
    }
    if stale_objects > 0 {
        notes.push(format!(
            "{} stale dependency info, so their numbers may be out of date.",
            if stale_objects == 1 {
                "1 object has".to_string()
            } else {
                format!("{stale_objects} objects have")
            }
        ));
    }

    HeaderReport {
        objects: deps.len(),
        stale_objects,
        traces: traces.len(),
        has_timing,
        costly_to_touch,
        costly_to_parse,
        notes,
    }
}

pub fn to_blocks(r: &HeaderReport) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("Which headers cost the most?".into())];
    let mut intro = format!(
        "Read dependency info for {}",
        plural(r.objects, "object file", "object files")
    );
    if r.traces > 0 {
        intro.push_str(&format!(
            " and {}",
            plural(r.traces, "clang time trace", "clang time traces")
        ));
    }
    intro.push('.');
    blocks.push(Block::Para(intro));

    if !r.costly_to_touch.is_empty() {
        blocks.push(Block::Para(
            "Costliest to touch. Editing one of these recompiles every file that includes it:".into(),
        ));
        let mut headers = vec!["Header", "Included by", "Recompile cost"];
        if r.traces > 0 {
            headers.push("Parse time (incl. nested)");
        }
        let rows = r
            .costly_to_touch
            .iter()
            .map(|h| {
                let mut row = vec![format!("`{}`", h.path), h.includers.to_string()];
                row.push(if r.has_timing {
                    fmt_ms(h.rebuild_ms)
                } else {
                    "-".into()
                });
                if r.traces > 0 {
                    row.push(h.parse_ms.map_or("-".into(), fmt_ms_f64));
                }
                row
            })
            .collect();
        blocks.push(table(&headers, &[1, 2, 3], rows));
    }

    if !r.costly_to_parse.is_empty() {
        blocks.push(Block::Para(
            "Costliest to parse, system headers included. This is the time clang spent reading each \
             header and everything it includes, added up over all files:"
                .into(),
        ));
        let rows = r
            .costly_to_parse
            .iter()
            .map(|h| {
                let total = h.parse_ms.unwrap_or(0.0);
                vec![
                    format!("`{}`", h.path),
                    plural(h.parse_tus, "file", "files"),
                    fmt_ms_f64(total),
                    fmt_ms_f64(total / h.parse_tus.max(1) as f64),
                ]
            })
            .collect();
        blocks.push(table(
            &["Header", "Parsed in", "Total parse time", "Per file"],
            &[1, 2, 3],
            rows,
        ));
    }

    if !r.notes.is_empty() {
        blocks.push(Block::List(
            r.notes.iter().map(|n| format!("Note: {n}")).collect(),
        ));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps;

    #[test]
    fn ranks_by_recompile_cost() {
        let ctx = PathCtx::new("/p/build".into(), Some("/p".into()));
        let deps = deps::parse(
            "CMakeFiles/core.dir/src/a.cpp.o: #deps 3, deps mtime 1 (VALID)\n    /p/src/a.cpp\n    /p/src/common.h\n    /usr/include/stdio.h\n\n\
             CMakeFiles/core.dir/src/b.cpp.o: #deps 3, deps mtime 1 (VALID)\n    /p/src/b.cpp\n    /p/src/common.h\n    /p/src/b.h\n\n\
             CMakeFiles/app.dir/src/main.cpp.o: #deps 2, deps mtime 1 (VALID)\n    /p/src/main.cpp\n    ../src/b.h\n\n\
             app: #deps 2, deps mtime 1 (VALID)\n    CMakeFiles/app.dir/src/main.cpp.o\n    libcore.a\n\n",
        );
        let log = crate::ninja_log::parse(
            "# ninja log v5\n\
             0\t300\t1\tCMakeFiles/core.dir/src/a.cpp.o\th1\n\
             0\t310\t1\tCMakeFiles/app.dir/src/main.cpp.o\th3\n\
             0\t320\t1\tCMakeFiles/core.dir/src/b.cpp.o\th2\n",
        )
        .unwrap();

        let project_only = Options {
            include_system: false,
            top: 10,
        };
        let r = analyze(&deps, &[], Some(&log), &ctx, &project_only);
        // The link step's deps (objects, libraries) are ignored.
        assert_eq!(r.objects, 3);
        let names: Vec<&str> = r.costly_to_touch.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(names, vec!["src/b.h", "src/common.h"]);
        assert_eq!(r.costly_to_touch[0].rebuild_ms, 320 + 310);
        assert_eq!(r.costly_to_touch[0].includers, 2);
        assert!(r.costly_to_parse.is_empty());

        let with_system = Options {
            include_system: true,
            top: 10,
        };
        let r = analyze(&deps, &[], Some(&log), &ctx, &with_system);
        assert!(r.costly_to_touch.iter().any(|h| h.path == "/usr/include/stdio.h"));
    }
}
