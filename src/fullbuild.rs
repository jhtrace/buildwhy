//! `buildwhy full`: what bounds a full (from scratch) build and what would
//! make it faster.
//!
//! From the build log alone: how many jobs ran over time, when the build
//! ran nearly serial, and the critical path through the targets. With
//! `--probe`, also measured header and compile costs (see `probe`). Each
//! suggestion comes with the wall time it would save, estimated by
//! replaying the build with the change (see `schedule`).

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;

use crate::advice::Advice;
use crate::build_log::{BuildLog, Step};
use crate::paths::StepKind;
use crate::probe::{ProbeReport, TargetProbe, UNITY_BATCH};
use crate::render::{Block, fmt_ms, fmt_ms_f64, plural, table};
use crate::schedule::{self, CriticalPath, Order, Replay, Task};
use crate::settings::{CompilerKind, Settings};
use crate::targets::Targets;
use crate::timing;

/// Time spent with a given number of steps running.
#[derive(Debug, Clone, Serialize)]
pub struct Running {
    pub steps: usize,
    pub ms: u64,
}

/// A stretch of the build where at most one step ran.
#[derive(Debug, Clone, Serialize)]
pub struct Stretch {
    pub start_ms: u64,
    pub ms: u64,
    /// The step that ran then, if any.
    pub step: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FullReport {
    pub generator: Order,
    pub settings: Settings,
    pub steps: usize,
    /// Object files the build has, from compile_commands.json or the
    /// dependency info. Tells whether the log holds a full build.
    pub objects_in_build: usize,
    pub compiles_in_log: usize,
    pub wall_ms: u64,
    pub cpu_ms: u64,
    pub parallelism: f64,
    /// The most steps that ran at once.
    pub jobs: usize,
    /// CPU cores of this machine.
    pub cores: usize,
    pub running: Vec<Running>,
    pub serial: Vec<Stretch>,
    pub critical_path: Option<CriticalPath>,
    /// The log replayed with the same number of jobs, to show how close
    /// the model is to the real build.
    pub replayed_ms: Option<u64>,
    pub probe: Option<ProbeReport>,
    pub advice: Vec<Advice>,
    pub notes: Vec<String>,
}

pub struct Input<'a> {
    pub log: &'a BuildLog,
    pub targets: Option<&'a Targets>,
    pub order: Order,
    pub settings: Settings,
    pub objects_in_build: usize,
    pub probe: Option<ProbeReport>,
}

pub fn analyze(input: Input) -> FullReport {
    let (steps, _) = timing::last_build(input.log);
    let empty = Targets::default();
    let targets = input.targets.unwrap_or(&empty);
    let tasks = to_tasks(&steps, targets);

    let start = steps.iter().map(|s| s.start_ms).min().unwrap_or(0);
    let wall_ms = steps
        .iter()
        .map(|s| s.end_ms)
        .max()
        .unwrap_or(0)
        .saturating_sub(start);
    let cpu_ms: u64 = steps.iter().map(Step::duration_ms).sum();
    let running = running_profile(&steps);
    let jobs = most_at_once(&running);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());

    let mut report = FullReport {
        generator: input.order,
        settings: input.settings,
        steps: steps.len(),
        objects_in_build: input.objects_in_build,
        compiles_in_log: tasks.iter().filter(|t| t.kind == StepKind::Compile).count(),
        wall_ms,
        cpu_ms,
        parallelism: if wall_ms > 0 {
            cpu_ms as f64 / wall_ms as f64
        } else {
            0.0
        },
        jobs,
        cores,
        running,
        serial: serial_stretches(&steps, wall_ms),
        critical_path: None,
        replayed_ms: None,
        probe: input.probe,
        advice: Vec::new(),
        notes: Vec::new(),
    };
    if steps.is_empty() {
        return report;
    }
    if report.objects_in_build > 0 && report.compiles_in_log * 10 < report.objects_in_build * 9 {
        report.notes.push(format!(
            "The last build in the log compiled {} of the {} object files, so it wasn't a full \
             build. Delete the build directory (or run `cmake --build <dir> --target clean`), build \
             again, and run this report then.",
            report.compiles_in_log, report.objects_in_build
        ));
    }
    if input.targets.is_some() {
        let model = Model {
            tasks: &tasks,
            targets,
            order: input.order,
            jobs,
        };
        report.critical_path = Some(schedule::critical_path(&tasks, targets, input.order));
        report.replayed_ms = Some(model.wall(&tasks, &BTreeMap::new()));
        report.advice = levers(&report, &model);
    } else {
        report
            .notes
            .push("Couldn't read the target graph, so there is no critical path.".to_string());
    }
    report.advice.extend(settings_advice(&report));
    report
        .advice
        .sort_by_key(|a| std::cmp::Reverse((a.saving_ms.is_some(), a.cost_ms)));
    report
}

/// The last build in the log as a replay, with as many jobs as it ran.
pub fn replay(log: &BuildLog, targets: Targets, order: Order) -> Replay {
    let (steps, _) = timing::last_build(log);
    let tasks = to_tasks(&steps, &targets);
    let jobs = most_at_once(&running_profile(&steps));
    Replay::new(tasks, targets, order, jobs)
}

fn to_tasks(steps: &[Step], targets: &Targets) -> Vec<Task> {
    steps
        .iter()
        .map(|s| Task {
            output: s.outputs[0].clone(),
            target: targets.target_of(&s.outputs[0]),
            kind: crate::paths::step_kind(&s.outputs[0]),
            start_ms: s.start_ms,
            ms: s.duration_ms(),
        })
        .collect()
}

fn most_at_once(running: &[Running]) -> usize {
    running.iter().map(|r| r.steps).max().unwrap_or(0)
}

/// Wall time per number of steps running at once.
fn running_profile(steps: &[Step]) -> Vec<Running> {
    let mut events: Vec<(u64, i64)> = Vec::new();
    for s in steps {
        events.push((s.start_ms, 1));
        events.push((s.end_ms, -1));
    }
    // Ends before starts at the same time.
    events.sort();
    let mut by_count: BTreeMap<usize, u64> = BTreeMap::new();
    let mut count: i64 = 0;
    let mut last = events.first().map_or(0, |e| e.0);
    for (time, change) in events {
        if time > last {
            *by_count.entry(count.max(0) as usize).or_default() += time - last;
            last = time;
        }
        count += change;
    }
    by_count
        .into_iter()
        .map(|(steps, ms)| Running { steps, ms })
        .collect()
}

/// Stretches of at least a second (and 3% of the build) where no more than
/// one step ran. Longest first, at most five.
fn serial_stretches(steps: &[Step], wall_ms: u64) -> Vec<Stretch> {
    let min_ms = (wall_ms * 3 / 100).max(1000);
    let mut events: Vec<(u64, i64)> = Vec::new();
    for s in steps {
        events.push((s.start_ms, 1));
        events.push((s.end_ms, -1));
    }
    events.sort();
    let mut out = Vec::new();
    let mut running: i64 = 0;
    let mut since: Option<u64> = events.first().map(|e| e.0);
    for (time, change) in events {
        running += change;
        if running <= 1 {
            since.get_or_insert(time);
        } else if let Some(begin) = since.take()
            && time - begin >= min_ms
        {
            out.push(Stretch {
                start_ms: begin,
                ms: time - begin,
                step: longest_in(steps, begin, time),
            });
        }
    }
    // The build usually ends with a stretch like that.
    let end = steps.iter().map(|s| s.end_ms).max().unwrap_or(0);
    if let Some(begin) = since
        && end.saturating_sub(begin) >= min_ms
    {
        out.push(Stretch {
            start_ms: begin,
            ms: end - begin,
            step: longest_in(steps, begin, end),
        });
    }
    out.sort_by_key(|s| std::cmp::Reverse(s.ms));
    out.truncate(5);
    out
}

/// The step that ran for most of the time between `from` and `to`.
fn longest_in(steps: &[Step], from: u64, to: u64) -> Option<String> {
    steps
        .iter()
        .map(|s| (s.end_ms.min(to).saturating_sub(s.start_ms.max(from)), s))
        .filter(|(overlap, _)| *overlap > 0)
        .max_by_key(|(overlap, _)| *overlap)
        .map(|(_, s)| s.outputs[0].clone())
}

/// The build log as a schedule, to try changes on.
struct Model<'a> {
    tasks: &'a [Task],
    targets: &'a Targets,
    order: Order,
    jobs: usize,
}

impl Model<'_> {
    fn wall(&self, tasks: &[Task], extra: &BTreeMap<String, u64>) -> u64 {
        schedule::simulate(tasks, self.targets, self.order, self.jobs, extra)
    }

    /// Wall time saved by a change, compared with replaying the log as is.
    fn saving(&self, tasks: &[Task], extra: &BTreeMap<String, u64>, order: Order, jobs: usize) -> u64 {
        let now = self.wall(self.tasks, &BTreeMap::new());
        let then = schedule::simulate(tasks, self.targets, order, jobs, extra);
        now.saturating_sub(then)
    }
}

fn levers(r: &FullReport, model: &Model) -> Vec<Advice> {
    let mut out = Vec::new();
    let none = BTreeMap::new();
    let worth = |ms: u64| ms >= 1000 && ms * 100 >= r.wall_ms * 2;

    if r.jobs < r.cores {
        let saved = model.saving(model.tasks, &none, model.order, r.cores);
        if worth(saved) {
            out.push(Advice {
                subject: "jobs".into(),
                problem: format!(
                    "At most {} ran at once, and this machine has {} cores. With {} jobs the build \
                     would take about {} less.",
                    plural(r.jobs, "step", "steps"),
                    r.cores,
                    r.cores,
                    fmt_ms(saved)
                ),
                fixes: vec![
                    "Build with `cmake --build <dir> -j` (or `make -j$(nproc)`), or set \
                     `\"jobs\"` in the build preset."
                        .into(),
                ],
                cost_ms: saved,
                saving_ms: Some(saved),
            });
        }
    }

    if model.order == Order::Make {
        // A Make replay misses what make does between targets and the custom
        // commands buildwhy can't time. Ninja does away with the first but
        // not the second, so the saving is somewhere between comparing the
        // two replays and comparing the Ninja replay with the real build.
        let ninja = schedule::simulate(model.tasks, model.targets, Order::Ninja, r.jobs, &none);
        let low = r.replayed_ms.unwrap_or(r.wall_ms).saturating_sub(ninja);
        let high = r.wall_ms.saturating_sub(ninja).max(low);
        if worth(low) {
            out.push(Advice {
                subject: "generator".into(),
                problem: format!(
                    "Make builds a target only after the targets it depends on are completely done, \
                     and spends time of its own between targets. Ninja compiles every object file \
                     right away and only makes the link wait. Replaying this build that way with {} \
                     jobs saves {}, depending on how much of the gap between the replay and the real \
                     build is make's own work.",
                    r.jobs,
                    fmt_range(low, high)
                ),
                fixes: vec![
                    "Configure with `-G Ninja`, or set `\"generator\": \"Ninja\"` in the configure \
                     preset (needs a new build directory)."
                        .into(),
                ],
                cost_ms: low,
                saving_ms: Some(low),
            });
        }
    }

    if let Some(probe) = &r.probe {
        for t in &probe.targets {
            out.extend(pch_advice(t, probe.load_factor, model));
            out.extend(unity_advice(t, probe.load_factor, model));
        }
        out.extend(debug_advice(r, probe, model));
    }

    if let Some(path) = &r.critical_path
        && r.wall_ms > 0
        && path.ms * 100 >= r.wall_ms * 60
        && path.steps.len() > 1
    {
        let chain: Vec<String> = path.steps.iter().map(|s| s.target.clone()).collect();
        let slowest = path
            .steps
            .iter()
            .filter_map(|s| s.slowest_object.as_ref().map(|o| (s.compile_ms, o)))
            .max();
        let mut fixes = vec![
            "Targets on this chain wait for each other. Look for `target_link_libraries` or \
             `add_dependencies` a target doesn't really need."
                .to_string(),
        ];
        if let Some((ms, object)) = slowest {
            fixes.push(format!(
                "Its slowest file is `{}` ({}). Splitting it, or making it compile faster, shortens \
                 the chain.",
                object.replace('`', "'"),
                fmt_ms(ms)
            ));
        }
        out.push(Advice {
            subject: "critical path".into(),
            problem: format!(
                "Even with unlimited jobs the build can't take less than {} ({}% of this build), \
                 because of this chain of targets: {}.",
                fmt_ms(path.ms),
                path.ms * 100 / r.wall_ms,
                chain.join(" → ")
            ),
            fixes,
            cost_ms: path.ms,
            saving_ms: None,
        });
    }
    out
}

/// Tasks with the compile steps of one target made faster by
/// `saved(output)` milliseconds (never below a tenth of their time).
fn faster(tasks: &[Task], target: &str, saved: impl Fn(&str) -> f64) -> Vec<Task> {
    tasks
        .iter()
        .map(|t| {
            let mut t = t.clone();
            if t.target == target && t.kind == StepKind::Compile {
                let ms = (t.ms as f64 - saved(&t.output)).max(t.ms as f64 / 10.0);
                t.ms = ms.round() as u64;
            }
            t
        })
        .collect()
}

fn pch_advice(t: &TargetProbe, factor: f64, model: &Model) -> Option<Advice> {
    let load = t.pch_load_ms?;
    if t.pch_saved_ms <= 0.0 {
        return None;
    }
    let tasks = faster(model.tasks, &t.target, |output| {
        (t.parse_saved_ms.get(output).copied().unwrap_or(0.0) - load) * factor
    });
    let build = BTreeMap::from([(t.target.clone(), (t.pch_build_ms * factor).round() as u64)]);
    let saved = model.saving(&tasks, &build, model.order, model.jobs);
    if saved < 500 {
        return None;
    }
    let names: Vec<String> = t
        .headers
        .iter()
        .map(|h| crate::advice::pch_name_for(&h.path))
        .collect();
    Some(Advice {
        subject: t.target.clone(),
        problem: format!(
            "Its {} parse the same {} again and again: {} each time, measured. A precompiled header \
             takes {} to build and {} to load, so it would save about {} of CPU and {} of wall time.",
            plural(t.sources, "files", "files"),
            plural(t.headers.len(), "header", "headers"),
            fmt_ms_f64(t.together_ms),
            fmt_ms_f64(t.pch_build_ms),
            fmt_ms_f64(load),
            fmt_ms(t.pch_saved_ms.max(0.0) as u64),
            fmt_ms(saved)
        ),
        fixes: vec![
            format!(
                "`target_precompile_headers({} PRIVATE {})`",
                t.target,
                names.join(" ")
            ),
            "Editing a header in that list rebuilds the whole target, so keep project headers that \
             change often out of it."
                .into(),
        ],
        cost_ms: saved,
        saving_ms: Some(saved),
    })
}

fn unity_advice(t: &TargetProbe, factor: f64, model: &Model) -> Option<Advice> {
    if t.sources < 4 || t.unity_saved_ms <= 0.0 {
        return None;
    }
    // Replace the target's compile steps with batches.
    let mut batches: Vec<Task> = Vec::new();
    let mut tasks: Vec<Task> = Vec::new();
    let mut own: Vec<&Task> = Vec::new();
    for task in model.tasks {
        if task.target == t.target && task.kind == StepKind::Compile {
            own.push(task);
        } else {
            tasks.push(task.clone());
        }
    }
    own.sort_by(|a, b| a.output.cmp(&b.output));
    for chunk in own.chunks(UNITY_BATCH) {
        let k = chunk.len() as f64;
        let ms: f64 = chunk
            .iter()
            .map(|task| {
                let saved = t.parse_saved_ms.get(&task.output).copied().unwrap_or(0.0) * factor;
                task.ms as f64 - saved * (k - 1.0) / k
            })
            .sum();
        batches.push(Task {
            ms: ms.max(1.0).round() as u64,
            ..chunk[0].clone()
        });
    }
    tasks.extend(batches);
    let saved = model.saving(&tasks, &BTreeMap::new(), model.order, model.jobs);
    if saved < 500 {
        return None;
    }
    Some(Advice {
        subject: t.target.clone(),
        problem: format!(
            "A unity build compiles its {} in batches of {UNITY_BATCH}, so each batch parses the \
             shared headers once. Estimated: {} less CPU, {} less wall time (batches also mean fewer \
             steps to run in parallel, which is included).",
            plural(t.sources, "file", "files"),
            fmt_ms(t.unity_saved_ms as u64),
            fmt_ms(saved)
        ),
        fixes: vec![
            format!("`set_target_properties({} PROPERTIES UNITY_BUILD ON)`", t.target),
            "Files in a batch share one translation unit, so `static` functions or anonymous \
             namespaces with the same name in two files clash. Fix those, or leave such files out \
             with the `SKIP_UNITY_BUILD_INCLUSION` source property."
                .into(),
        ],
        cost_ms: saved,
        saving_ms: Some(saved),
    })
}

fn debug_advice(r: &FullReport, probe: &ProbeReport, model: &Model) -> Option<Advice> {
    // Share of its time each probed file spent on debug info.
    let measured: HashMap<&str, f64> = probe
        .files
        .iter()
        .filter_map(|f| Some((f.output.as_str(), f.debug_ms? as f64 / f.ms.max(1) as f64)))
        .collect();
    if measured.is_empty() {
        return None;
    }
    let share = spread_by_rank(model.tasks, &measured);
    let compile_ms: u64 = model
        .tasks
        .iter()
        .filter(|t| t.kind == StepKind::Compile)
        .map(|t| t.ms)
        .sum();
    let mut debug_ms = 0.0;
    let tasks: Vec<Task> = model
        .tasks
        .iter()
        .map(|t| {
            let mut t = t.clone();
            if let Some(share) = share.get(&t.output) {
                debug_ms += t.ms as f64 * share;
                t.ms = (t.ms as f64 * (1.0 - share)).round() as u64;
            }
            t
        })
        .collect();
    if compile_ms == 0 || debug_ms * 10.0 < compile_ms as f64 {
        return None;
    }
    let saved = model.saving(&tasks, &BTreeMap::new(), model.order, model.jobs);
    let mut fixes = vec![
        "For builds nobody debugs (CI, packaging), leave out `-g`: use the `Release` build type, or \
         `-DCMAKE_CXX_FLAGS_RELWITHDEBINFO=\"-O2 -DNDEBUG\"`."
            .to_string(),
        "Where you need it, `-g1` (line tables only) is much cheaper than full debug info.".to_string(),
    ];
    if r.settings.compiler.as_ref().map(|c| c.kind) == Some(CompilerKind::Gcc) {
        fixes.push(
            "With GCC and optimisation on, much of this is variable tracking. \
             `-fno-var-tracking-assignments` keeps the debug info but makes it cheaper (the debugger \
             shows some variables less often)."
                .into(),
        );
    }
    Some(Advice {
        subject: "debug info".into(),
        problem: format!(
            "Compiling {} with `-g0` instead of `-g` was {:.0}% to {:.0}% faster. Across the build \
             that is about {} of {} compile CPU time, and {} of wall time.",
            plural(measured.len(), "sample file", "sample files"),
            measured.values().copied().fold(f64::MAX, f64::min) * 100.0,
            measured.values().copied().fold(0.0, f64::max) * 100.0,
            fmt_ms(debug_ms as u64),
            fmt_ms(compile_ms),
            fmt_ms(saved)
        ),
        fixes,
        cost_ms: saved,
        saving_ms: Some(saved),
    })
}

/// Give every compile step the value measured for the sampled file
/// closest to it when the steps are sorted by time.
fn spread_by_rank(tasks: &[Task], measured: &HashMap<&str, f64>) -> HashMap<String, f64> {
    let mut compiles: Vec<&Task> = tasks.iter().filter(|t| t.kind == StepKind::Compile).collect();
    compiles.sort_by(|a, b| b.ms.cmp(&a.ms).then(a.output.cmp(&b.output)));
    let ranks: Vec<(usize, f64)> = compiles
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, *measured.get(t.output.as_str())?)))
        .collect();
    let mut out = HashMap::new();
    for (i, t) in compiles.iter().enumerate() {
        if let Some((_, value)) = ranks.iter().min_by_key(|(rank, _)| rank.abs_diff(i)) {
            out.insert(t.output.clone(), *value);
        }
    }
    out
}

/// Suggestions from the settings alone. They have no measured saving.
fn settings_advice(r: &FullReport) -> Vec<Advice> {
    let s = &r.settings;
    let mut out = Vec::new();
    let link_ms: u64 = r
        .critical_path
        .as_ref()
        .map(|p| p.steps.iter().map(|s| s.link_ms).sum())
        .unwrap_or(0);
    if s.lto {
        out.push(Advice {
            subject: "LTO".into(),
            problem: "Link-time optimisation is on. It moves most of the optimising into the link \
                      steps, which run late and often one at a time."
                .into(),
            fixes: vec![
                "Keep LTO for release builds only: turn off `CMAKE_INTERPROCEDURAL_OPTIMIZATION` (or \
                 drop `-flto`) in development presets."
                    .into(),
            ],
            cost_ms: link_ms,
            saving_ms: None,
        });
    }
    if link_ms * 100 >= r.wall_ms.max(1) * 10 && !matches!(s.linker.as_str(), "mold" | "lld") {
        out.push(Advice {
            subject: "linker".into(),
            problem: format!(
                "Linking on the critical path takes {}, with the default linker.",
                fmt_ms(link_ms)
            ),
            fixes: vec![
                "Try mold or lld: `-DCMAKE_LINKER_TYPE=MOLD` (CMake 3.29+), or add `-fuse-ld=mold` \
                 to `CMAKE_EXE_LINKER_FLAGS` and `CMAKE_SHARED_LINKER_FLAGS`. Not measured here; \
                 they are usually several times faster than GNU ld on big links."
                    .into(),
            ],
            cost_ms: link_ms,
            saving_ms: None,
        });
    }
    if !s.compiler_cache {
        out.push(Advice {
            subject: "compiler cache".into(),
            problem: "No compiler cache is set up. It won't speed up the very first build, but every \
                      full build after it (CI, a fresh checkout, switching branches back, a cleaned \
                      build directory) reuses the objects that didn't change."
                .into(),
            fixes: vec![
                "Install ccache and configure with `-DCMAKE_CXX_COMPILER_LAUNCHER=ccache` (with \
                 `buildwhy record`: `\"buildwhy;record;ccache\"`)."
                    .into(),
            ],
            cost_ms: 0,
            saving_ms: None,
        });
    }
    out
}

/// Turn a probe's notes and the report into blocks.
pub fn to_blocks(r: &FullReport) -> Vec<Block> {
    let mut blocks = vec![Block::Heading("What bounds a full build?".into())];
    if r.steps == 0 {
        blocks.push(Block::Para("There are no finished steps in the log yet.".into()));
        return blocks;
    }
    let generator = match r.generator {
        Order::Make => "Make",
        Order::Ninja => "Ninja",
    };
    let mut setup = vec![format!("generator {generator}")];
    if let Some(c) = &r.settings.compiler {
        setup.push(format!("compiler {}", c.describe()));
    }
    if !r.settings.build_type.is_empty() {
        setup.push(format!("build type {}", r.settings.build_type));
    }
    blocks.push(Block::Para(format!(
        "{}, {} wall time, {} CPU time. At most {} at once ({} cores here), {:.1} on average. {}.",
        plural(r.steps, "step", "steps"),
        fmt_ms(r.wall_ms),
        fmt_ms(r.cpu_ms),
        plural(r.jobs, "step", "steps"),
        r.cores,
        r.parallelism,
        capitalise(&setup.join(", "))
    )));
    if let Some(ms) = r.replayed_ms {
        blocks.push(Block::Para(format!(
            "Replaying the log with {} jobs and {generator}'s ordering takes {} (the real build took \
             {}). The savings below come from replaying the build with each change.",
            r.jobs,
            fmt_ms(ms),
            fmt_ms(r.wall_ms)
        )));
    }
    if !r.notes.is_empty() {
        blocks.push(Block::List(r.notes.clone()));
    }

    let rows = r
        .running
        .iter()
        .map(|run| {
            vec![
                if run.steps == 0 {
                    "none (nothing compiled or linked)".to_string()
                } else {
                    run.steps.to_string()
                },
                fmt_ms(run.ms),
                format!("{:.0}%", run.ms as f64 * 100.0 / r.wall_ms.max(1) as f64),
            ]
        })
        .collect();
    blocks.push(table(&["Steps running", "Wall time", "Share"], &[1, 2], rows));

    if !r.serial.is_empty() {
        let items = r
            .serial
            .iter()
            .map(|s| match &s.step {
                Some(step) => format!(
                    "{} from {}: only `{step}` was running.",
                    fmt_ms(s.ms),
                    fmt_ms(s.start_ms)
                ),
                None => format!(
                    "{} from {}: nothing was compiling or linking (code generation, custom commands \
                     or make's own work).",
                    fmt_ms(s.ms),
                    fmt_ms(s.start_ms)
                ),
            })
            .collect();
        blocks.push(Block::Para("Where the build ran one step at a time:".into()));
        blocks.push(Block::List(items));
    }

    if let Some(path) = &r.critical_path {
        blocks.push(Block::Para(format!(
            "Critical path: with unlimited jobs the build would still take {}, for this chain of \
             targets.",
            fmt_ms(path.ms)
        )));
        let rows = path
            .steps
            .iter()
            .map(|s| {
                vec![
                    s.target.clone(),
                    fmt_ms(s.compile_ms),
                    fmt_ms(s.link_ms),
                    s.slowest_object
                        .as_ref()
                        .map(|o| format!("`{o}`"))
                        .unwrap_or_default(),
                ]
            })
            .collect();
        blocks.push(table(
            &["Target", "Slowest compile", "Link", "Slowest file"],
            &[1, 2],
            rows,
        ));
    }

    match &r.probe {
        Some(p) => blocks.extend(probe_blocks(p)),
        None => blocks.push(Block::Para(
            "Run with `--probe` to also measure header parse times, precompiled headers, unity \
             builds and debug info cost. It compiles a few files again (needs \
             `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`)."
                .into(),
        )),
    }

    blocks.push(Block::Heading("What would make a full build faster".into()));
    if r.advice.is_empty() {
        blocks.push(Block::Para("Nothing stands out.".into()));
    } else {
        blocks.extend(crate::advice::to_items(&r.advice));
    }
    blocks
}

fn probe_blocks(p: &ProbeReport) -> Vec<Block> {
    let mut blocks = Vec::new();
    if !p.files.is_empty() {
        let rows = p
            .files
            .iter()
            .map(|f| {
                let (front, back, templ) = match &f.breakdown {
                    Some(b) => (
                        fmt_ms_f64(b.frontend_ms),
                        fmt_ms_f64(b.backend_ms),
                        fmt_ms_f64(b.templates_ms),
                    ),
                    None => ("-".into(), "-".into(), "-".into()),
                };
                vec![
                    format!("`{}`", f.output),
                    fmt_ms(f.ms),
                    front,
                    templ,
                    back,
                    f.debug_ms.map(fmt_ms).unwrap_or_else(|| "-".into()),
                ]
            })
            .collect();
        blocks.push(Block::Para(
            "Sample files (the slowest, and some spread over the rest) compiled again on their own. Front end is parsing and templates, back \
             end is optimising and code generation, debug info is what `-g0` saved."
                .into(),
        ));
        blocks.push(table(
            &["File", "Time", "Front end", "Templates", "Back end", "Debug info"],
            &[1, 2, 3, 4, 5],
            rows,
        ));
        let total = p.total.frontend_ms + p.total.backend_ms;
        if total > 0.0 {
            blocks.push(Block::Para(format!(
                "Together: {:.0}% front end ({:.0}% templates), {:.0}% back end.",
                p.total.frontend_ms * 100.0 / total,
                p.total.templates_ms * 100.0 / total,
                p.total.backend_ms * 100.0 / total
            )));
        }
    }
    if !p.headers.is_empty() {
        let rows = p
            .headers
            .iter()
            .take(15)
            .map(|h| {
                vec![
                    format!("`{}`", h.path),
                    fmt_ms_f64(h.ms),
                    h.includers.to_string(),
                    fmt_ms((h.ms * h.includers as f64) as u64),
                ]
            })
            .collect();
        blocks.push(Block::Para(
            "Headers most files include, timed on their own. The total is the parse time over the \
             whole build if every file parses them; it overlaps between headers that include each \
             other."
                .into(),
        ));
        blocks.push(table(&["Header", "Parse", "Files", "Total"], &[1, 2, 3], rows));
    }
    if !p.notes.is_empty() {
        blocks.push(Block::List(p.notes.clone()));
    }
    blocks
}

/// "about 5.0 s", or "3.0 s to 5.0 s" when the two are far apart.
fn fmt_range(low: u64, high: u64) -> String {
    if high - low <= high / 10 {
        format!("about {}", fmt_ms(high))
    } else {
        format!("{} to {}", fmt_ms(low), fmt_ms(high))
    }
}

fn capitalise(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_log::LogEntry;
    use std::collections::BTreeSet;

    fn entry(start_ms: u64, end_ms: u64, output: &str) -> LogEntry {
        LogEntry {
            start_ms,
            end_ms,
            output: output.into(),
            hash: output.into(),
        }
    }

    fn log() -> BuildLog {
        BuildLog {
            runs: vec![vec![
                entry(0, 3000, "CMakeFiles/base.dir/a.cc.o"),
                entry(0, 1000, "CMakeFiles/base.dir/b.cc.o"),
                entry(3000, 3200, "libbase.a"),
                entry(3200, 4200, "CMakeFiles/app.dir/m.cc.o"),
                entry(3200, 4000, "CMakeFiles/app.dir/n.cc.o"),
                entry(4200, 6000, "app"),
            ]],
        }
    }

    fn targets() -> Targets {
        let mut t = Targets::default();
        t.deps.insert("base".into(), BTreeSet::new());
        t.deps.insert("app".into(), BTreeSet::from(["base".into()]));
        t.outputs.insert("libbase.a".into(), "base".into());
        t.outputs.insert("app".into(), "app".into());
        t
    }

    #[test]
    fn full_build_summary() {
        let t = targets();
        let log = log();
        let r = analyze(Input {
            log: &log,
            targets: Some(&t),
            order: Order::Make,
            settings: Settings::default(),
            objects_in_build: 4,
            probe: None,
        });
        assert_eq!(r.wall_ms, 6000);
        assert_eq!(r.jobs, 2);
        assert!(r.notes.is_empty());
        // 1-2 s and 3-3.2 s and 4-6 s ran one step at a time.
        let one = r.running.iter().find(|x| x.steps == 1).unwrap();
        assert_eq!(one.ms, 2000 + 200 + 200 + 1800);
        assert_eq!(r.serial[0].ms, 2200);
        assert_eq!(r.serial[0].step.as_deref(), Some("CMakeFiles/base.dir/a.cc.o"));
        let path = r.critical_path.as_ref().unwrap();
        assert_eq!(path.ms, 3000 + 200 + 1000 + 1800);
        assert_eq!(r.replayed_ms, Some(6000));
        // With Ninja, app's objects compile while base's slow file does,
        // and app links right after libbase.a: 1 s less.
        let ninja = r.advice.iter().find(|a| a.subject == "generator").unwrap();
        assert_eq!(ninja.saving_ms, Some(1000));
        assert!(ninja.problem.contains("saves about 1.0 s,"), "{}", ninja.problem);
        let text = crate::render::render(&to_blocks(&r), crate::render::Format::Text);
        assert!(text.contains("Critical path"), "{text}");
    }

    #[test]
    fn notices_partial_build() {
        let t = targets();
        let log = log();
        let r = analyze(Input {
            log: &log,
            targets: Some(&t),
            order: Order::Ninja,
            settings: Settings::default(),
            objects_in_build: 40,
            probe: None,
        });
        assert!(r.notes[0].contains("wasn't a full build"));
    }
}
