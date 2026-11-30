//! What to fix first: concrete suggestions based on the time and headers
//! reports. Each one says what was measured and what to try.

use serde::Serialize;

use crate::headers::{HeaderReport, HeaderStat};
use crate::paths::StepKind;
use crate::render::{Block, code, fmt_ms, fmt_ms_f64, plural};
use crate::timing::TimeReport;

#[derive(Debug, Clone, Serialize)]
pub struct Advice {
    /// The file, step or setting the advice is about.
    pub subject: String,
    /// What was measured.
    pub problem: String,
    /// Things to try, best first.
    pub fixes: Vec<String>,
    /// CPU or wall time at stake. Used to put the biggest wins first.
    pub cost_ms: u64,
    /// Estimated wall time a full build would save, when it was measured.
    pub saving_ms: Option<u64>,
}

/// How many headers of each kind get their own advice.
const HEADERS: usize = 3;

pub fn suggest(time: Option<&TimeReport>, headers: Option<&HeaderReport>, make: bool) -> Vec<Advice> {
    let mut out = Vec::new();
    if let Some(t) = time {
        out.extend(slow_step(t));
        out.extend(slow_linking(t));
        out.extend(low_parallelism(t, make));
    }
    if let Some(h) = headers {
        out.extend(costly_to_touch(h));
        out.extend(costly_to_parse(h));
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.cost_ms));
    out
}

/// One step that takes a large part of the wall time. Everything else
/// finishes and then waits for it.
fn slow_step(t: &TimeReport) -> Option<Advice> {
    let step = t.slowest.first()?;
    if t.steps < 2 || t.wall_ms == 0 || step.ms * 100 < t.wall_ms * 30 {
        return None;
    }
    let share = step.ms * 100 / t.wall_ms;
    let problem = format!(
        "This one step took {} ({share}% of the build's wall time). The rest of the build can't \
         make up for it with more jobs.",
        fmt_ms(step.ms)
    );
    let fixes = match step.kind {
        StepKind::Compile => vec![
            format!(
                "Split {} into a few smaller source files so they compile in parallel.",
                code(&source_of(&step.output))
            ),
            "Build it once with clang and `-ftime-trace`, then open the .json next to the object \
             file in https://ui.perfetto.dev (it reads the file in the browser, nothing is \
             uploaded) to see which headers or template instantiations take the time."
                .to_string(),
            "If most of the time is in a few templates, move their instantiations into one .cpp with \
             `extern template` in the header."
                .to_string(),
        ],
        StepKind::Link => vec![linker_fix(), shared_libs_fix()],
        StepKind::Other => vec![
            "This is a custom command. Check whether it needs to run on every build, and whether its \
             outputs are listed so the build knows when it can skip it."
                .to_string(),
        ],
    };
    Some(Advice {
        // Backticks would break the Markdown code span around it.
        subject: step.output.clone(),
        problem,
        fixes,
        cost_ms: step.ms,
        saving_ms: None,
    })
}

fn slow_linking(t: &TimeReport) -> Option<Advice> {
    let link_ms = t
        .by_kind
        .iter()
        .find(|g| g.name == StepKind::Link.label())?
        .cpu_ms;
    if t.cpu_ms == 0 || link_ms * 100 < t.cpu_ms * 25 {
        return None;
    }
    Some(Advice {
        subject: "linking".to_string(),
        problem: format!(
            "Linking and archiving took {} ({}% of CPU time).",
            fmt_ms(link_ms),
            link_ms * 100 / t.cpu_ms
        ),
        fixes: vec![linker_fix(), shared_libs_fix()],
        cost_ms: link_ms,
        saving_ms: None,
    })
}

fn linker_fix() -> String {
    "Use a faster linker: configure with `-DCMAKE_LINKER_TYPE=MOLD` or `=LLD` (CMake 3.29+), or add \
     `-fuse-ld=lld` to `CMAKE_EXE_LINKER_FLAGS` and `CMAKE_SHARED_LINKER_FLAGS`."
        .to_string()
}

fn shared_libs_fix() -> String {
    "For development builds, `-DBUILD_SHARED_LIBS=ON` makes each relink smaller.".to_string()
}

fn low_parallelism(t: &TimeReport, make: bool) -> Option<Advice> {
    if t.steps < 8 || t.parallelism >= 1.5 {
        return None;
    }
    let mut fixes = Vec::new();
    if make {
        fixes.push(
            "make runs one job at a time unless told otherwise. Build with `make -j$(nproc)` or \
             `cmake --build build -j`, or set `CMAKE_BUILD_PARALLEL_LEVEL`."
                .to_string(),
        );
    } else {
        fixes.push("Check that nothing passes a low `-j` to ninja.".to_string());
    }
    fixes.push(
        "Look for targets that wait on each other. `target_link_libraries` between static \
         libraries is enough for CMake to build them in order, even when the objects could compile \
         at the same time."
            .to_string(),
    );
    Some(Advice {
        subject: "parallelism".to_string(),
        problem: format!(
            "On average only {:.1} steps ran at once over {} of wall time.",
            t.parallelism,
            fmt_ms(t.wall_ms)
        ),
        fixes,
        cost_ms: t.wall_ms,
        saving_ms: None,
    })
}

/// Project headers that a large share of the object files include.
fn costly_to_touch(h: &HeaderReport) -> Option<Advice> {
    let worst: Vec<&HeaderStat> = h
        .costly_to_touch
        .iter()
        .filter(|s| s.project && s.includers >= 5 && s.includers * 4 >= h.objects)
        .take(HEADERS)
        .collect();
    let first = worst.first()?;
    let measured: Vec<String> = worst
        .iter()
        .map(|s| {
            let cost = if h.has_timing {
                format!(", {} of CPU", fmt_ms(s.rebuild_ms))
            } else {
                String::new()
            };
            format!("{} ({} of {} files{cost})", code(&s.path), s.includers, h.objects)
        })
        .collect();
    let problem = format!(
        "Editing {} recompiles most of the project: {}.",
        if worst.len() == 1 {
            "this header"
        } else {
            "any of these headers"
        },
        measured.join(", ")
    );

    let mut fixes = Vec::new();
    if worst.iter().any(|s| s.path.starts_with("<build>/")) {
        fixes.push(
            "Generated headers: make sure the generator only rewrites them when the content changes (`configure_file` already does; for custom commands write to a temp file and use `cmake -E copy_if_different`). Move values that change often, like a version or git hash, into a small header that only the files using them include."
                .to_string(),
        );
    }
    if worst.iter().any(|s| !s.path.starts_with("<build>/")) {
        fixes.extend([
            "In other headers, forward-declare classes that are only used by pointer or reference, and include the full header from the .cpp files instead."
                .to_string(),
            "If only part of a header changes often, split that part out so the rest stays stable."
                .to_string(),
            "For a class whose private members change a lot, move them behind a pointer (pimpl) so edits stay in one .cpp file."
                .to_string(),
        ]);
    }
    Some(Advice {
        subject: first.path.clone(),
        problem,
        fixes,
        cost_ms: worst.iter().map(|s| s.rebuild_ms).sum(),
        saving_ms: None,
    })
}

/// Headers that take long to parse and are parsed by many files.
fn costly_to_parse(h: &HeaderReport) -> Option<Advice> {
    let worst: Vec<&HeaderStat> = h
        .costly_to_parse
        .iter()
        .filter(|s| s.parse_tus >= 5 && per_file_ms(s) >= 100.0)
        .take(HEADERS)
        .collect();
    let first = worst.first()?;
    let measured: Vec<String> = worst
        .iter()
        .map(|s| {
            format!(
                "{} ({} in {}, about {} each)",
                code(&s.path),
                fmt_ms_f64(s.parse_ms.unwrap_or(0.0)),
                plural(s.parse_tus, "file", "files"),
                fmt_ms_f64(per_file_ms(s))
            )
        })
        .collect();
    let problem = format!(
        "Parsing {} again in every file adds up: {}. Times include the headers they pull in.",
        if worst.len() == 1 {
            "this header"
        } else {
            "these headers"
        },
        measured.join(", ")
    );

    let mut fixes = Vec::new();
    // Precompiled headers are set per target. Put them on the target with the
    // most files that parse the worst header, and let other targets reuse it
    // when the files are spread out.
    if let Some(main) = &first.main_target {
        let names: Vec<String> = worst.iter().map(|s| pch_name(s)).collect();
        let mut fix = format!(
            "Precompile {}: `target_precompile_headers({} PRIVATE {})`.",
            if names.len() == 1 { "it" } else { "them" },
            main.target,
            names.join(" ")
        );
        if worst.iter().any(|s| main.count * 2 < s.parse_tus) {
            fix.push_str(&format!(
                " Most of the files that use them are in other targets, so share it with \
                 `target_precompile_headers(<other target> REUSE_FROM {})` (they need the same \
                 compile flags).",
                main.target
            ));
        }
        fixes.push(fix);
    }
    let unity: Vec<&str> = worst
        .iter()
        .filter_map(|s| s.main_target.as_ref())
        .filter(|t| t.count >= 4)
        .map(|t| t.target.as_str())
        .collect();
    if let Some(target) = unity.first() {
        fixes.push(format!(
            "Or build {} as a unity build ({}), so each batch of its files parses them once.",
            code(target),
            code(&format!(
                "set_target_properties({target} PROPERTIES UNITY_BUILD ON)"
            ))
        ));
    }
    if worst.iter().any(|s| s.project) {
        fixes.push("Trim what the project headers include themselves.".to_string());
    }
    if worst.iter().any(|s| !s.project) {
        fixes.push(
            "For the system headers, check whether every file needs them, and include them only where they're used."
                .to_string(),
        );
    }
    Some(Advice {
        subject: first.path.clone(),
        problem,
        fixes,
        cost_ms: worst.iter().map(|s| s.parse_ms.unwrap_or(0.0) as u64).sum(),
        saving_ms: None,
    })
}

fn per_file_ms(s: &HeaderStat) -> f64 {
    s.parse_ms.unwrap_or(0.0) / s.parse_tus.max(1) as f64
}

/// How to name a header in `target_precompile_headers` so that it works
/// from any CMakeLists.txt. `s.path` is relative to the source dir,
/// `<build>/...` for the build dir, or absolute.
fn pch_name(s: &HeaderStat) -> String {
    header_name(&s.path, s.project)
}

/// The same for a header path as the reports show it: relative ones are in
/// the project, absolute ones are system or third-party headers.
pub fn pch_name_for(path: &str) -> String {
    header_name(path, !path.starts_with('/'))
}

fn header_name(path: &str, project: bool) -> String {
    if let Some(rest) = path.strip_prefix("<build>/") {
        return format!("\"${{CMAKE_BINARY_DIR}}/{rest}\"");
    }
    if !path.starts_with('/') && !path.contains(':') {
        return format!("\"${{CMAKE_SOURCE_DIR}}/{path}\"");
    }
    // A system header: use the name it is included by, like <cstdlib> or
    // <boost/any.hpp>, when the path shows it.
    let include_name = match path.find("/include/c++/") {
        Some(i) => path[i + "/include/c++/".len()..]
            .split_once('/')
            .map(|(_, name)| name),
        None => path.rsplit_once("/include/").map(|(_, name)| name),
    };
    match include_name {
        Some(name) if !project => format!("<{name}>"),
        _ => format!("\"{path}\""),
    }
}

/// The source file an object file was compiled from, as far as its name
/// tells: `test/CMakeFiles/t.dir/a.cc.o` -> `test/a.cc`.
fn source_of(output: &str) -> String {
    let Some((dir, rest)) = output.split_once("CMakeFiles/") else {
        return output.to_string();
    };
    let Some((_, file)) = rest.split_once(".dir/") else {
        return output.to_string();
    };
    let file = file
        .strip_suffix(".o")
        .or_else(|| file.strip_suffix(".obj"))
        .unwrap_or(file);
    format!("{dir}{file}")
}

pub fn to_blocks(advice: &[Advice]) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("What to fix first".into())];
    if advice.is_empty() {
        blocks.push(Block::Para("Nothing stands out.".into()));
        return blocks;
    }
    blocks.extend(to_items(advice));
    blocks
}

/// The suggestions as a numbered list, each with its fixes below it.
pub fn to_items(advice: &[Advice]) -> Vec<Block> {
    let items = advice
        .iter()
        .map(|a| {
            let saving = match a.saving_ms {
                Some(ms) => format!(" (saves about {} of wall time)", fmt_ms(ms)),
                None => String::new(),
            };
            let mut item = format!("{}{saving}: {}", code(&a.subject), a.problem);
            for fix in &a.fixes {
                item.push_str(&format!("\n- {fix}"));
            }
            item
        })
        .collect();
    vec![Block::Numbered(items)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rebuild::TargetCount;
    use crate::timing::{GroupTime, StepTime};

    fn time_report() -> TimeReport {
        TimeReport {
            runs_in_log: 1,
            skipped_runs: 0,
            steps: 10,
            wall_ms: 10_000,
            cpu_ms: 20_000,
            parallelism: 2.0,
            slowest: vec![StepTime {
                output: "test/CMakeFiles/big.dir/big.cc.o".into(),
                target: "big".into(),
                kind: StepKind::Compile,
                ms: 6_000,
            }],
            by_target: vec![],
            by_kind: vec![GroupTime {
                name: "link/archive".into(),
                steps: 2,
                cpu_ms: 1_000,
            }],
            findings: vec![],
        }
    }

    fn header(path: &str, project: bool, includers: usize, parse_ms: f64, parse_tus: usize) -> HeaderStat {
        HeaderStat {
            path: path.into(),
            project,
            includers,
            rebuild_ms: includers as u64 * 1000,
            parse_ms: Some(parse_ms),
            parse_tus,
            main_target: Some(TargetCount {
                target: "core".into(),
                count: 8,
            }),
        }
    }

    #[test]
    fn slow_compile_step() {
        let advice = suggest(Some(&time_report()), None, false);
        assert_eq!(advice.len(), 1);
        assert_eq!(advice[0].subject, "test/CMakeFiles/big.dir/big.cc.o");
        assert!(advice[0].problem.contains("60%"));
        assert!(advice[0].fixes[0].contains("`test/big.cc`"));
    }

    #[test]
    fn make_with_one_job() {
        let mut t = time_report();
        t.parallelism = 1.0;
        let advice = suggest(Some(&t), None, true);
        let par = advice.iter().find(|a| a.subject == "parallelism").unwrap();
        assert!(par.fixes[0].contains("make -j"));
    }

    #[test]
    fn headers() {
        let h = HeaderReport {
            objects: 20,
            stale_objects: 0,
            traces: 20,
            has_timing: true,
            costly_to_touch: vec![
                header("include/core.h", true, 12, 0.0, 0),
                header("<build>/version.h", true, 10, 0.0, 0),
                header("include/rare.h", true, 2, 0.0, 0),
            ],
            costly_to_parse: vec![
                header("/usr/include/c++/13/cstdlib", false, 0, 3000.0, 20),
                header("include/tiny.h", true, 0, 50.0, 15),
            ],
            notes: vec![],
        };
        let advice = suggest(None, Some(&h), false);
        assert_eq!(advice.len(), 2);
        assert_eq!(advice[0].subject, "include/core.h");
        assert!(
            advice[0]
                .problem
                .contains("`<build>/version.h` (10 of 20 files, 10.0 s of CPU)")
        );
        assert!(!advice[0].problem.contains("rare.h"));
        assert!(advice[0].fixes[0].contains("Generated headers"));
        assert_eq!(advice[1].subject, "/usr/include/c++/13/cstdlib");
        assert!(advice[1].fixes[0].contains("target_precompile_headers(core PRIVATE <cstdlib>)"));
        assert!(advice[1].fixes[0].contains("REUSE_FROM core"));
        assert!(advice[1].fixes[1].contains("UNITY_BUILD"));
    }

    #[test]
    fn pch_names() {
        let name = |path: &str, project: bool| pch_name(&header(path, project, 0, 0.0, 0));
        assert_eq!(name("/usr/include/c++/13/cstdlib", false), "<cstdlib>");
        assert_eq!(
            name("/usr/include/c++/13/bits/stl_algobase.h", false),
            "<bits/stl_algobase.h>"
        );
        assert_eq!(name("/opt/boost/include/boost/any.hpp", false), "<boost/any.hpp>");
        assert_eq!(name("/opt/odd/x.h", false), "\"/opt/odd/x.h\"");
        assert_eq!(
            name("include/fmt/format.h", true),
            "\"${CMAKE_SOURCE_DIR}/include/fmt/format.h\""
        );
        assert_eq!(
            name("<build>/gen/version.h", true),
            "\"${CMAKE_BINARY_DIR}/gen/version.h\""
        );
    }

    #[test]
    fn source_names() {
        assert_eq!(source_of("CMakeFiles/core.dir/src/a.cpp.o"), "src/a.cpp");
        assert_eq!(source_of("test/CMakeFiles/t.dir/t.cc.obj"), "test/t.cc");
        assert_eq!(source_of("app"), "app");
    }
}
