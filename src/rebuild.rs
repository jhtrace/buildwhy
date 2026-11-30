//! `buildwhy why`: group the reasons for rebuilding into a short list of causes.
//! The reasons come from `ninja -d explain` (see `explain`) or, for Make
//! builds, from comparing file times (see `make`).
//!
//! Ninja prints one reason per step it wants to run. Many of those reasons
//! are the same thing seen from different steps (one header touched, forty
//! objects "older than most recent input"). We group them by what actually
//! changed, and keep steps that only rerun because an input is rebuilt in
//! the same run in a separate "downstream" list.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;

use crate::build_log::BuildLog;
use crate::explain::Explain;
use crate::paths::{self, PathCtx, StepKind};
use crate::render::{Block, code, fmt_ms, plural};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CauseKind {
    FileChanged,
    CommandChanged,
    OutputMissing,
    NoHistory,
    DepsMissing,
    InputMissing,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Header,
    Source,
    Cmake,
    Generated,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct TargetCount {
    pub target: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cause {
    pub kind: CauseKind,
    /// The file the cause is about (or ninja's raw message for `Other`).
    pub subject: Option<String>,
    pub file_kind: Option<FileKind>,
    pub summary: String,
    pub hint: Option<String>,
    pub outputs: Vec<String>,
    pub targets: Vec<TargetCount>,
    /// CPU time the affected steps took last time, from the build log.
    pub est_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RebuildReport {
    pub up_to_date: bool,
    /// Set when build.ninja or the Makefile is out of date, so CMake runs first.
    pub cmake_rerun_because: Option<String>,
    pub causes: Vec<Cause>,
    /// Steps that rerun only because one of their inputs is rebuilt.
    pub downstream: Vec<String>,
    pub total_steps: usize,
    pub est_total_ms: u64,
    pub notes: Vec<String>,
}

/// What we group explain lines by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum GroupKey {
    FileChanged(String),
    CommandChanged,
    OutputMissing,
    NoHistory,
    DepsMissing,
    InputMissing(String),
    Other(String),
}

pub fn analyze(events: &[Explain], ctx: &PathCtx, log: Option<&BuildLog>) -> RebuildReport {
    let durations = log.map(|l| l.latest_durations()).unwrap_or_default();
    let dirty = dirty_nodes(events);

    let mut groups: BTreeMap<GroupKey, Vec<String>> = BTreeMap::new();
    let mut explained: HashSet<&str> = HashSet::new();
    let mut downstream: Vec<String> = Vec::new();
    let mut cmake_rerun_because = None;

    for event in events {
        let (key, output) = match event {
            Explain::InputNewer { output, input } if is_build_file(output) => {
                // CMake regenerates the build files; keep the first trigger.
                if cmake_rerun_because.is_none() {
                    cmake_rerun_because = Some(ctx.display(input));
                }
                explained.insert(output);
                continue;
            }
            Explain::InputNewer { output, input } if dirty.contains(input.as_str()) => {
                // The input is rebuilt in this run, so this is a consequence.
                if explained.insert(output) {
                    downstream.push(output.clone());
                }
                continue;
            }
            Explain::InputNewer { output, input } => (GroupKey::FileChanged(input.clone()), output),
            Explain::CommandChanged { output } => (GroupKey::CommandChanged, output),
            Explain::OutputMissing { output } if is_phony(output) => continue,
            Explain::OutputMissing { output } => (GroupKey::OutputMissing, output),
            Explain::NoLogEntry { output } => (GroupKey::NoHistory, output),
            Explain::DepsMissing { output } => (GroupKey::DepsMissing, output),
            Explain::InputMissing { path } => {
                groups.entry(GroupKey::InputMissing(path.clone())).or_default();
                continue;
            }
            Explain::Other { text } => {
                groups.entry(GroupKey::Other(text.clone())).or_default();
                continue;
            }
            Explain::Dirty { .. } => continue,
        };
        // Ninja prints the first reason it finds for each output; keep that one.
        if explained.insert(output) {
            groups.entry(key).or_default().push(output.clone());
        }
    }

    // "X is dirty" without a reason of its own: a link or archive that
    // reruns because one of its inputs does.
    for event in events {
        if let Explain::Dirty { node } = event
            && !explained.contains(node.as_str())
            && is_real_step(node, &durations)
        {
            explained.insert(node);
            downstream.push(node.clone());
        }
    }
    downstream.sort();

    let mut causes: Vec<Cause> = groups
        .into_iter()
        .map(|(key, outputs)| make_cause(key, outputs, ctx, &durations))
        .collect();
    causes.sort_by(|a, b| {
        b.est_ms
            .cmp(&a.est_ms)
            .then(b.outputs.len().cmp(&a.outputs.len()))
            .then(a.subject.cmp(&b.subject))
    });

    let direct_steps: usize = causes.iter().map(|c| c.outputs.len()).sum();
    let total_steps = direct_steps + downstream.len();
    let est_total_ms = causes.iter().map(|c| c.est_ms).sum::<u64>() + total_ms(&downstream, &durations);

    let mut notes = Vec::new();
    if cmake_rerun_because.is_some() {
        notes.push(
            "The build files are out of date, so CMake runs first, and buildwhy can't see past that. \
             Build once, then run buildwhy again for the full list."
                .to_string(),
        );
    }
    if causes.len() > 1 {
        notes.push(
            "Only the first reason found for each step is shown, so a step listed under one cause \
             can be affected by another one too."
                .to_string(),
        );
    }
    if log.is_none() {
        notes.push("No build times recorded, so there are no time estimates.".to_string());
    } else if est_total_ms > 0 {
        notes.push(
            "Times are the CPU time these steps took last time. Wall time is lower with parallel jobs."
                .to_string(),
        );
    }

    RebuildReport {
        up_to_date: total_steps == 0 && causes.is_empty() && cmake_rerun_because.is_none(),
        cmake_rerun_because,
        causes,
        downstream,
        total_steps,
        est_total_ms,
        notes,
    }
}

/// Every node ninja will rebuild in this run.
fn dirty_nodes(events: &[Explain]) -> HashSet<&str> {
    let mut dirty = HashSet::new();
    for event in events {
        match event {
            Explain::Dirty { node: name }
            | Explain::InputNewer { output: name, .. }
            | Explain::OutputMissing { output: name }
            | Explain::CommandChanged { output: name }
            | Explain::NoLogEntry { output: name }
            | Explain::DepsMissing { output: name } => {
                dirty.insert(name.as_str());
            }
            Explain::InputMissing { .. } | Explain::Other { .. } => {}
        }
    }
    dirty
}

fn is_build_file(path: &str) -> bool {
    path == "build.ninja" || path.ends_with("/build.ninja") || path == "Makefile"
}

/// Phony targets CMake always generates.
fn is_phony(node: &str) -> bool {
    let name = node.rsplit('/').next().unwrap_or(node);
    name == "all" || name.starts_with("cmake_object_order_depends_target_")
}

/// Filters out phony aliases like `core` (for `libcore.a`). They never show
/// up in .ninja_log and usually have no file extension.
fn is_real_step(node: &str, durations: &HashMap<String, u64>) -> bool {
    if is_phony(node) {
        return false;
    }
    if durations.contains_key(node) || node.contains('.') {
        return true;
    }
    // Without a log we can only guess from the name.
    durations.is_empty() && paths::step_kind(node) != StepKind::Other
}

fn total_ms(outputs: &[String], durations: &HashMap<String, u64>) -> u64 {
    outputs.iter().filter_map(|o| durations.get(o)).sum()
}

fn make_cause(key: GroupKey, outputs: Vec<String>, ctx: &PathCtx, durations: &HashMap<String, u64>) -> Cause {
    let mut cause = Cause {
        kind: CauseKind::Other,
        subject: None,
        file_kind: None,
        summary: String::new(),
        hint: None,
        targets: count_targets(&outputs),
        est_ms: total_ms(&outputs, durations),
        outputs,
    };
    let n = cause.outputs.len();
    let targets = targets_suffix(&cause.targets);

    match key {
        GroupKey::FileChanged(input) => describe_file_change(&mut cause, &input, ctx),
        GroupKey::CommandChanged => {
            cause.kind = CauseKind::CommandChanged;
            cause.summary = format!(
                "The build command changed for {}{targets}. Compiler flags, defines, include paths \
                 or the compiler itself are different from last time.",
                plural(n, "step", "steps")
            );
            cause.hint = Some(format!(
                "Usually caused by editing CMAKE_<LANG>_FLAGS or target_compile_options/definitions, \
                 flipping an option(), or changing CMAKE_BUILD_TYPE. With Ninja, \
                 `ninja -t commands {}` prints the current command. With Make, the flags are in the \
                 target's flags.make and the link command in link.txt.",
                cause.outputs.first().map_or("<output>", String::as_str)
            ));
        }
        GroupKey::OutputMissing => {
            cause.kind = CauseKind::OutputMissing;
            let verb = if n == 1 { "doesn't" } else { "don't" };
            cause.summary = format!(
                "{} {verb} exist yet{targets} (never built, deleted, or cleaned).",
                plural(n, "output", "outputs")
            );
        }
        GroupKey::NoHistory => {
            cause.kind = CauseKind::NoHistory;
            let have = if n == 1 { "has" } else { "have" };
            cause.summary = format!(
                "{} {have} no entry in .ninja_log{targets}. Either this is the first build, the log \
                 was deleted, or the last build was interrupted.",
                plural(n, "step", "steps")
            );
        }
        GroupKey::DepsMissing => {
            cause.kind = CauseKind::DepsMissing;
            cause.summary = format!(
                "Header dependency info is missing for {}{targets}, so ninja rebuilds them to be safe.",
                plural(n, "object file", "object files")
            );
            cause.hint = Some(
                "This happens after .ninja_deps is deleted or a build is interrupted, and goes away \
                 after one build."
                    .to_string(),
            );
        }
        GroupKey::InputMissing(path) => {
            let shown = ctx.display(&path);
            cause.kind = CauseKind::InputMissing;
            cause.summary = format!(
                "{} is missing and no rule creates it. The build will fail.",
                code(&shown)
            );
            cause.hint = Some("If the file was renamed or removed, re-run CMake.".to_string());
            cause.subject = Some(shown);
        }
        GroupKey::Other(text) => {
            cause.summary = format!("Ninja says: {}", code(&text));
            cause.subject = Some(text);
        }
    }
    cause
}

fn describe_file_change(cause: &mut Cause, input: &str, ctx: &PathCtx) {
    let shown = ctx.display(input);
    let file = code(&shown);
    let n = cause.outputs.len();
    let targets = targets_suffix(&cause.targets);
    let file_kind = classify_file(input, ctx);

    cause.kind = CauseKind::FileChanged;
    cause.file_kind = Some(file_kind);
    cause.summary = match file_kind {
        FileKind::Header if n == 1 => {
            format!("Header {file} changed. 1 object file includes it, so it recompiles{targets}.")
        }
        FileKind::Header => {
            format!("Header {file} changed. {n} object files include it, so they recompile{targets}.")
        }
        FileKind::Source if n == 1 => {
            format!("Source file {file} changed, so its object file recompiles.")
        }
        FileKind::Generated => format!(
            "Generated file {file} is newer than {} that use it{targets}.",
            plural(n, "output", "outputs")
        ),
        _ => format!(
            "{file} changed, so {} rebuild{targets}.",
            plural(n, "step", "steps")
        ),
    };
    cause.hint = match file_kind {
        FileKind::Header if n >= 5 => Some(format!(
            "A lot of files depend on {file}. If it changes often, splitting it up or using forward \
             declarations would help. `buildwhy headers` ranks headers by rebuild cost."
        )),
        FileKind::Generated => Some(
            "A custom command rewrote this file. If the content didn't change, have the generator \
             leave the file alone (for example with `copy_if_different`)."
                .to_string(),
        ),
        _ => None,
    };
    cause.subject = Some(shown);
}

fn classify_file(path: &str, ctx: &PathCtx) -> FileKind {
    if paths::is_cmake_file(path) {
        FileKind::Cmake
    } else if ctx.abs(path).starts_with(&ctx.build_dir) {
        FileKind::Generated
    } else if paths::is_source_file(path) {
        FileKind::Source
    } else if paths::is_header(path) {
        FileKind::Header
    } else {
        FileKind::Other
    }
}

/// How many outputs belong to each CMake target, biggest first.
fn count_targets(outputs: &[String]) -> Vec<TargetCount> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for output in outputs {
        *counts.entry(paths::cmake_target(output)).or_default() += 1;
    }
    let mut list: Vec<TargetCount> = counts
        .into_iter()
        .map(|(target, count)| TargetCount { target, count })
        .collect();
    list.sort_by(|a, b| b.count.cmp(&a.count).then(a.target.cmp(&b.target)));
    list
}

/// " (target `core`)" or " (targets: `core` 2, `app` 1, +3 more)".
fn targets_suffix(targets: &[TargetCount]) -> String {
    const SHOW: usize = 5;
    match targets {
        [] => String::new(),
        [only] => format!(" (target {})", code(&only.target)),
        _ => {
            let mut parts: Vec<String> = targets
                .iter()
                .take(SHOW)
                .map(|t| format!("{} {}", code(&t.target), t.count))
                .collect();
            if targets.len() > SHOW {
                parts.push(format!("+{} more", targets.len() - SHOW));
            }
            format!(" (targets: {})", parts.join(", "))
        }
    }
}

pub fn to_blocks(r: &RebuildReport, verbose: bool) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("Why will it rebuild?".into())];
    if r.up_to_date {
        blocks.push(Block::Para("Nothing to do, the build is up to date.".into()));
        return blocks;
    }
    if let Some(file) = &r.cmake_rerun_because {
        blocks.push(Block::Para(format!(
            "CMake will run first because {} changed.",
            code(file)
        )));
    }
    if r.total_steps > 0 {
        let mut line = format!(
            "{} will run: {} directly caused, {} as a consequence.",
            plural(r.total_steps, "step", "steps"),
            r.total_steps - r.downstream.len(),
            r.downstream.len()
        );
        if r.est_total_ms > 0 {
            line.push_str(&format!(
                " Last time they took about {} of CPU time.",
                fmt_ms(r.est_total_ms)
            ));
        }
        blocks.push(Block::Para(line));
    }

    let mut items = Vec::new();
    for cause in &r.causes {
        let mut item = cause.summary.clone();
        if cause.est_ms > 0 {
            item.push_str(&format!(" (~{})", fmt_ms(cause.est_ms)));
        }
        if let Some(hint) = &cause.hint {
            item.push_str(&format!("\nTip: {hint}"));
        }
        if verbose && !cause.outputs.is_empty() {
            item.push_str(&format!("\nRebuilds: {}", short_list(&cause.outputs)));
        }
        items.push(item);
    }
    if !items.is_empty() {
        blocks.push(Block::Numbered(items));
    }
    if verbose && !r.downstream.is_empty() {
        blocks.push(Block::Para(format!(
            "Also reruns as a consequence: {}",
            short_list(&r.downstream)
        )));
    }
    if !r.notes.is_empty() {
        blocks.push(Block::List(
            r.notes.iter().map(|n| format!("Note: {n}")).collect(),
        ));
    }
    blocks
}

fn short_list(items: &[String]) -> String {
    const SHOW: usize = 20;
    let mut parts: Vec<String> = items.iter().take(SHOW).map(|o| code(o)).collect();
    if items.len() > SHOW {
        parts.push(format!("and {} more", items.len() - SHOW));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explain;

    fn ctx() -> PathCtx {
        PathCtx::new("/p/build".into(), Some("/p".into()))
    }

    fn log() -> BuildLog {
        crate::ninja_log::parse(
            "# ninja log v5\n\
             0\t300\t1\tCMakeFiles/core.dir/src/a.cpp.o\th1\n\
             0\t310\t1\tCMakeFiles/app.dir/src/main.cpp.o\th3\n\
             0\t320\t1\tCMakeFiles/core.dir/src/b.cpp.o\th2\n\
             320\t400\t1\tlibcore.a\th4\n\
             400\t470\t1\tapp\th5\n",
        )
        .unwrap()
    }

    const HEADER_AND_FLAGS: &str = "\
ninja explain: output CMakeFiles/core.dir/src/a.cpp.o older than most recent input /p/src/common.h (1 vs 2)
ninja explain: CMakeFiles/core.dir/src/a.cpp.o is dirty
ninja explain: output CMakeFiles/core.dir/src/b.cpp.o older than most recent input /p/src/common.h (1 vs 2)
ninja explain: CMakeFiles/core.dir/src/b.cpp.o is dirty
ninja explain: libcore.a is dirty
ninja explain: command line changed for CMakeFiles/app.dir/src/main.cpp.o
ninja explain: CMakeFiles/app.dir/src/main.cpp.o is dirty
ninja explain: libcore.a is dirty
ninja explain: app is dirty
ninja explain: core is dirty
ninja explain: all is dirty
";

    #[test]
    fn groups_by_root_cause() {
        let events = explain::parse(HEADER_AND_FLAGS);
        let log = log();
        let r = analyze(&events, &ctx(), Some(&log));

        assert!(!r.up_to_date);
        assert_eq!(r.causes.len(), 2);

        let header = &r.causes[0];
        assert_eq!(header.kind, CauseKind::FileChanged);
        assert_eq!(header.subject.as_deref(), Some("src/common.h"));
        assert_eq!(header.file_kind, Some(FileKind::Header));
        assert_eq!(header.outputs.len(), 2);
        assert_eq!(header.est_ms, 620);
        assert_eq!(
            header.summary,
            "Header `src/common.h` changed. 2 object files include it, so they recompile (target `core`)."
        );

        assert_eq!(r.causes[1].kind, CauseKind::CommandChanged);
        assert_eq!(r.causes[1].targets[0].target, "app");

        // `core` and `all` are phony and must not be counted.
        assert_eq!(r.downstream, vec!["app", "libcore.a"]);
        assert_eq!(r.total_steps, 5);
        assert_eq!(r.est_total_ms, 620 + 310 + 80 + 70);
    }

    #[test]
    fn cmake_rerun_and_up_to_date() {
        let events = explain::parse(
            "ninja explain: output build.ninja older than most recent input /p/CMakeLists.txt (1 vs 2)\n",
        );
        let r = analyze(&events, &ctx(), None);
        assert_eq!(r.cmake_rerun_because.as_deref(), Some("CMakeLists.txt"));
        assert!(!r.up_to_date);

        assert!(analyze(&[], &ctx(), None).up_to_date);
    }

    #[test]
    fn generated_input_rebuilt_in_same_run_is_downstream() {
        let events = explain::parse(
            "ninja explain: output gen/v.h older than most recent input /p/v.h.in (1 vs 2)\n\
             ninja explain: gen/v.h is dirty\n\
             ninja explain: output a.o older than most recent input gen/v.h (1 vs 2)\n\
             ninja explain: a.o is dirty\n",
        );
        let r = analyze(&events, &ctx(), None);
        assert_eq!(r.causes.len(), 1);
        assert_eq!(r.causes[0].subject.as_deref(), Some("v.h.in"));
        assert_eq!(r.downstream, vec!["a.o"]);
    }

    #[test]
    fn target_suffix_text() {
        let t = |name: &str, count| TargetCount {
            target: name.into(),
            count,
        };
        assert_eq!(targets_suffix(&[]), "");
        assert_eq!(targets_suffix(&[t("core", 2)]), " (target `core`)");
        assert_eq!(
            targets_suffix(&[t("a", 2), t("b", 1)]),
            " (targets: `a` 2, `b` 1)"
        );
    }
}
