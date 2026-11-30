//! `buildwhy time`: where the last build spent its time.

use std::collections::HashMap;

use serde::Serialize;

use crate::build_log::{BuildLog, Step, group_steps};
use crate::paths::{self, StepKind};
use crate::render::{Block, code, fmt_ms, plural, table};

#[derive(Debug, Clone, Serialize)]
pub struct StepTime {
    pub output: String,
    pub target: String,
    pub kind: StepKind,
    pub ms: u64,
}

/// Time summed over a group of steps (one target, or one kind of step).
#[derive(Debug, Clone, Serialize)]
pub struct GroupTime {
    pub name: String,
    pub steps: usize,
    pub cpu_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimeReport {
    pub runs_in_log: usize,
    /// Newer runs we skipped because they only re-ran CMake.
    pub skipped_runs: usize,
    pub steps: usize,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub parallelism: f64,
    pub slowest: Vec<StepTime>,
    pub by_target: Vec<GroupTime>,
    pub by_kind: Vec<GroupTime>,
    pub findings: Vec<String>,
}

/// The steps of the newest build that compiled or linked something, and how
/// many newer runs were skipped. A run that only regenerated the build files
/// isn't interesting.
pub fn last_build(log: &BuildLog) -> (Vec<Step>, usize) {
    let runs = log.runs();
    let chosen = runs
        .iter()
        .rposition(|run| run.iter().any(|e| paths::step_kind(&e.output) != StepKind::Other))
        .unwrap_or(runs.len().saturating_sub(1));
    let skipped_runs = runs.len().saturating_sub(chosen + 1);
    (
        group_steps(runs.get(chosen).copied().unwrap_or_default()),
        skipped_runs,
    )
}

pub fn analyze(log: &BuildLog, top: usize) -> TimeReport {
    let (steps, skipped_runs) = last_build(log);

    let wall_ms = wall_time(&steps);
    let cpu_ms: u64 = steps.iter().map(Step::duration_ms).sum();
    let parallelism = if wall_ms > 0 {
        cpu_ms as f64 / wall_ms as f64
    } else {
        0.0
    };

    let mut times: Vec<StepTime> = steps
        .iter()
        .map(|step| StepTime {
            output: step.outputs[0].clone(),
            target: paths::cmake_target(&step.outputs[0]),
            kind: paths::step_kind(&step.outputs[0]),
            ms: step.duration_ms(),
        })
        .collect();
    times.sort_by(|a, b| b.ms.cmp(&a.ms).then(a.output.cmp(&b.output)));

    let by_target = sum_by(&times, |t| t.target.clone());
    let by_kind = sum_by(&times, |t| t.kind.label().to_string());
    let findings = findings(&times, &by_kind, wall_ms, cpu_ms, parallelism);

    TimeReport {
        runs_in_log: log.runs.len(),
        skipped_runs,
        steps: steps.len(),
        wall_ms,
        cpu_ms,
        parallelism,
        slowest: times.into_iter().take(top).collect(),
        by_target: by_target.into_iter().take(top).collect(),
        by_kind,
        findings,
    }
}

fn wall_time(steps: &[Step]) -> u64 {
    let start = steps.iter().map(|s| s.start_ms).min().unwrap_or(0);
    let end = steps.iter().map(|s| s.end_ms).max().unwrap_or(0);
    end.saturating_sub(start)
}

fn sum_by(times: &[StepTime], key: impl Fn(&StepTime) -> String) -> Vec<GroupTime> {
    let mut groups: HashMap<String, GroupTime> = HashMap::new();
    for t in times {
        let name = key(t);
        let group = groups.entry(name.clone()).or_insert(GroupTime {
            name,
            steps: 0,
            cpu_ms: 0,
        });
        group.steps += 1;
        group.cpu_ms += t.ms;
    }
    let mut list: Vec<GroupTime> = groups.into_values().collect();
    list.sort_by(|a, b| b.cpu_ms.cmp(&a.cpu_ms).then(a.name.cmp(&b.name)));
    list
}

/// Short observations worth acting on. `times` must be sorted slowest first.
fn findings(
    times: &[StepTime],
    by_kind: &[GroupTime],
    wall_ms: u64,
    cpu_ms: u64,
    parallelism: f64,
) -> Vec<String> {
    let mut out = Vec::new();
    let percent = |part: u64, whole: u64| part as f64 * 100.0 / whole as f64;

    if times.len() > 1 && wall_ms > 0 {
        let slowest = &times[0];
        let share = percent(slowest.ms, wall_ms);
        if share >= 30.0 {
            out.push(format!(
                "{} alone took {share:.0}% of the build's wall time. The build can't finish faster \
                 than this one step, so it's the first thing to speed up.",
                code(&slowest.output)
            ));
        }
    }

    let link_ms = by_kind
        .iter()
        .find(|g| g.name == StepKind::Link.label())
        .map_or(0, |g| g.cpu_ms);
    if cpu_ms > 0 && percent(link_ms, cpu_ms) >= 25.0 {
        out.push(format!(
            "Linking and archiving took {:.0}% of CPU time. A faster linker (lld or mold) or shared \
             libraries for development builds could help.",
            percent(link_ms, cpu_ms)
        ));
    }

    let compiles: Vec<u64> = times
        .iter()
        .filter(|t| t.kind == StepKind::Compile)
        .map(|t| t.ms)
        .collect();
    let compile_ms: u64 = compiles.iter().sum();
    if compiles.len() >= 10 && compile_ms > 0 {
        let count = compiles.len().div_ceil(10);
        let top_ms: u64 = compiles.iter().take(count).sum();
        if percent(top_ms, compile_ms) >= 30.0 {
            out.push(format!(
                "The slowest 10% of compile steps ({}) took {:.0}% of all compile time.",
                plural(count, "file", "files"),
                percent(top_ms, compile_ms)
            ));
        }
    }

    if times.len() >= 8 && parallelism < 1.5 {
        out.push(format!(
            "Average parallelism was only {parallelism:.1}x. Something is serialising the build: \
             dependencies between targets, a long custom command, or a low -j value."
        ));
    }
    out
}

pub fn to_blocks(r: &TimeReport) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("Where did the last build's time go?".into())];
    if r.steps == 0 {
        blocks.push(Block::Para("There are no finished steps in the log yet.".into()));
        return blocks;
    }
    blocks.push(Block::Para(format!(
        "{}, {} wall time, {} CPU time, {:.1}x parallelism on average.",
        plural(r.steps, "step", "steps"),
        fmt_ms(r.wall_ms),
        fmt_ms(r.cpu_ms),
        r.parallelism
    )));
    if r.skipped_runs > 0 {
        blocks.push(Block::Para(format!(
            "(This is the last build that compiled or linked anything. {} after it only re-ran CMake.)",
            plural(r.skipped_runs, "run", "runs")
        )));
    }
    if !r.findings.is_empty() {
        blocks.push(Block::List(r.findings.clone()));
    }

    let share = |ms: u64| match r.cpu_ms {
        0 => "-".to_string(),
        total => format!("{:.0}%", ms as f64 * 100.0 / total as f64),
    };
    let slowest_rows = r
        .slowest
        .iter()
        .map(|s| {
            vec![
                code(&s.output),
                code(&s.target),
                s.kind.label().into(),
                fmt_ms(s.ms),
            ]
        })
        .collect();
    blocks.push(table(
        &["Slowest step", "Target", "Kind", "Time"],
        &[3],
        slowest_rows,
    ));

    for (title, groups) in [("Target", &r.by_target), ("Kind", &r.by_kind)] {
        let rows = groups
            .iter()
            .map(|g| {
                vec![
                    code(&g.name),
                    g.steps.to_string(),
                    fmt_ms(g.cpu_ms),
                    share(g.cpu_ms),
                ]
            })
            .collect();
        blocks.push(table(&[title, "Steps", "CPU time", "Share"], &[1, 2, 3], rows));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarises_last_run() {
        let log = crate::ninja_log::parse(
            "# ninja log v5\n\
             0\t300\t1\tCMakeFiles/core.dir/src/a.cpp.o\th1\n\
             0\t310\t1\tCMakeFiles/app.dir/src/main.cpp.o\th3\n\
             0\t320\t1\tCMakeFiles/core.dir/src/b.cpp.o\th2\n\
             320\t400\t1\tlibcore.a\th4\n\
             400\t470\t1\tapp\th5\n",
        )
        .unwrap();
        let r = analyze(&log, 3);
        assert_eq!(r.steps, 5);
        assert_eq!(r.wall_ms, 470);
        assert_eq!(r.cpu_ms, 300 + 310 + 320 + 80 + 70);
        assert_eq!(r.slowest.len(), 3);
        assert_eq!(r.slowest[0].output, "CMakeFiles/core.dir/src/b.cpp.o");
        assert_eq!(r.by_target[0].name, "core");
        assert_eq!(r.by_kind[0].name, "compile");
    }

    #[test]
    fn skips_cmake_only_run() {
        let log = crate::ninja_log::parse(
            "# ninja log v5\n\
             0\t300\t1\ta.o\th1\n\
             0\t40\t2\tbuild.ninja\th2\n",
        )
        .unwrap();
        let r = analyze(&log, 10);
        assert_eq!(r.skipped_runs, 1);
        assert_eq!(r.slowest[0].output, "a.o");
    }

    #[test]
    fn markdown_from_file_names_stays_in_code() {
        let log = crate::ninja_log::parse(
            "# ninja log v5\n\
             0\t100\t1\tb.o\th1\n\
             0\t900\t1\tx`![t](https://e.com/p.png)`.o\th2\n",
        )
        .unwrap();
        let md = crate::render::render(&to_blocks(&analyze(&log, 10)), crate::render::Format::Md);
        assert!(md.contains("`x'![t](https://e.com/p.png)'.o`"), "{md}");
        assert!(!md.contains("`![t]"), "{md}");
    }
}
