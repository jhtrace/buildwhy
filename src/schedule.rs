//! A model of a build as tasks that wait for each other, to answer "what
//! if" questions about a full build: how long it takes with more jobs, with
//! the other generator, or with some compile steps made faster.
//!
//! The model only knows compile and link steps with their measured times,
//! and the order the generator puts them in (see `targets`). It doesn't
//! know about the time make spends on its own work, so a simulated build is
//! usually a little faster than the real one. The full-build report shows
//! both, so it's easy to see how close the model is.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};

use serde::Serialize;

use crate::paths::StepKind;
use crate::targets::Targets;

/// The order a generator imposes between targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    /// A target starts once the targets it depends on are completely built.
    Make,
    /// Objects compile right away; a link waits for the libraries it uses.
    Ninja,
}

/// One measured step of the build.
#[derive(Debug, Clone)]
pub struct Task {
    pub output: String,
    pub target: String,
    pub kind: StepKind,
    /// When it started in the real build. Ready tasks start in this order.
    pub start_ms: u64,
    pub ms: u64,
}

/// A target on the critical path and the time it adds to it.
#[derive(Debug, Clone, Serialize)]
pub struct PathStep {
    pub target: String,
    /// Its slowest compile step (all of them can run at once).
    pub compile_ms: u64,
    /// Linking or archiving it.
    pub link_ms: u64,
    /// The slowest object file, if it compiled anything.
    pub slowest_object: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CriticalPath {
    /// How long the build would take with unlimited jobs.
    pub ms: u64,
    /// The chain of targets, first built first.
    pub steps: Vec<PathStep>,
}

/// Per-target sums of the tasks, used by both the simulation and the
/// critical path.
#[derive(Debug, Default, Clone)]
struct TargetTime {
    compile_ms: u64,
    slowest_object: Option<String>,
    link_ms: u64,
}

/// Dependency chains longer than this are cut off (they only happen with a
/// broken target graph).
const MAX_DEPTH: usize = 500;

/// The longest chain of targets, assuming unlimited jobs.
pub fn critical_path(tasks: &[Task], targets: &Targets, order: Order) -> CriticalPath {
    let times = target_times(tasks);
    let mut finish: HashMap<String, (u64, Option<String>)> = HashMap::new();
    let mut end = (0, None);
    for target in times.keys().chain(targets.deps.keys()) {
        let done = finish_time(target, &times, targets, order, &mut finish, 0);
        if done > end.0 {
            end = (done, Some(target.clone()));
        }
    }
    let mut steps = Vec::new();
    let mut next = end.1;
    while let Some(target) = next {
        let t = times.get(&target).cloned().unwrap_or_default();
        steps.push(PathStep {
            target: target.clone(),
            compile_ms: t.compile_ms,
            link_ms: t.link_ms,
            slowest_object: t.slowest_object,
        });
        next = finish.get(&target).and_then(|(_, before)| before.clone());
        if steps.len() > MAX_DEPTH {
            break;
        }
    }
    steps.reverse();
    CriticalPath { ms: end.0, steps }
}

/// When `target` would be done with unlimited jobs, remembering for each
/// target the dependency it waited for last.
fn finish_time(
    target: &str,
    times: &BTreeMap<String, TargetTime>,
    targets: &Targets,
    order: Order,
    finish: &mut HashMap<String, (u64, Option<String>)>,
    depth: usize,
) -> u64 {
    if let Some((ms, _)) = finish.get(target) {
        return *ms;
    }
    // Mark it first so a cycle can't recurse forever.
    finish.insert(target.to_string(), (0, None));
    let mut wait = (0, None);
    if depth < MAX_DEPTH {
        for dep in targets.deps.get(target).into_iter().flatten() {
            let ms = finish_time(dep, times, targets, order, finish, depth + 1);
            if ms > wait.0 || wait.1.is_none() {
                wait = (ms, Some(dep.clone()));
            }
        }
    }
    let own = times.get(target).cloned().unwrap_or_default();
    let ms = match order {
        Order::Make => wait.0 + own.compile_ms + own.link_ms,
        Order::Ninja => wait.0.max(own.compile_ms) + own.link_ms,
    };
    // Under Ninja the target only waited for a dependency if that took
    // longer than its own compiles.
    let before = match order {
        Order::Ninja if wait.0 <= own.compile_ms => None,
        _ => wait.1,
    };
    finish.insert(target.to_string(), (ms, before));
    ms
}

fn target_times(tasks: &[Task]) -> BTreeMap<String, TargetTime> {
    let mut times: BTreeMap<String, TargetTime> = BTreeMap::new();
    for task in tasks {
        let t = times.entry(task.target.clone()).or_default();
        match task.kind {
            StepKind::Compile => {
                if task.ms >= t.compile_ms {
                    t.compile_ms = task.ms;
                    t.slowest_object = Some(task.output.clone());
                }
            }
            // Custom commands are counted like links: they run in order.
            StepKind::Link | StepKind::Other => t.link_ms += task.ms,
        }
    }
    times
}

/// How long the build would take with `jobs` steps at a time.
///
/// `extra` adds a step that every compile of a target waits for, such as
/// building a precompiled header: target -> its time.
pub fn simulate(
    tasks: &[Task],
    targets: &Targets,
    order: Order,
    jobs: usize,
    extra: &BTreeMap<String, u64>,
) -> u64 {
    let graph = Graph::new(tasks, targets, order, extra);
    graph.run(jobs.max(1))
}

/// A finished build, ready to be replayed with some compile steps made
/// faster. Answers "how much sooner would the build end if these files
/// compiled this much faster?" with the build's own job count and order.
pub struct Replay {
    tasks: Vec<Task>,
    targets: Targets,
    order: Order,
    jobs: usize,
    /// The replay with nothing changed.
    base_ms: u64,
}

impl Replay {
    pub fn new(tasks: Vec<Task>, targets: Targets, order: Order, jobs: usize) -> Replay {
        let base_ms = simulate(&tasks, &targets, order, jobs, &BTreeMap::new());
        Replay {
            tasks,
            targets,
            order,
            jobs,
            base_ms,
        }
    }

    pub fn jobs(&self) -> usize {
        self.jobs
    }

    pub fn order(&self) -> Order {
        self.order
    }

    /// Whether the build has a step for this output.
    pub fn has(&self, output: &str) -> bool {
        self.tasks.iter().any(|t| t.output == output)
    }

    /// Wall time saved if each output in `faster` took that many ms less.
    pub fn saving(&self, faster: &HashMap<String, u64>) -> u64 {
        let tasks: Vec<Task> = self
            .tasks
            .iter()
            .map(|t| {
                let mut t = t.clone();
                if let Some(ms) = faster.get(&t.output) {
                    t.ms = t.ms.saturating_sub(*ms).max(1);
                }
                t
            })
            .collect();
        let then = simulate(&tasks, &self.targets, self.order, self.jobs, &BTreeMap::new());
        self.base_ms.saturating_sub(then)
    }
}

/// Tasks as a graph. Every target also gets a zero-length "start" and
/// "done" node so that dependencies between targets stay cheap to express.
struct Graph {
    ms: Vec<u64>,
    /// Start order for ready tasks.
    key: Vec<u64>,
    /// Zero-length nodes don't need a job slot.
    waiting_for: Vec<usize>,
    then: Vec<Vec<usize>>,
}

impl Graph {
    fn new(tasks: &[Task], targets: &Targets, order: Order, extra: &BTreeMap<String, u64>) -> Graph {
        let mut g = Graph {
            ms: Vec::new(),
            key: Vec::new(),
            waiting_for: Vec::new(),
            then: Vec::new(),
        };
        let mut names: Vec<&String> = targets.deps.keys().collect();
        names.extend(tasks.iter().map(|t| &t.target));
        names.sort();
        names.dedup();

        // start -> [extra step] -> compiles -> objects -> links -> done
        let mut start = HashMap::new();
        let mut compiles = HashMap::new();
        let mut objects = HashMap::new();
        let mut done = HashMap::new();
        for name in &names {
            let s = g.node(0, 0);
            let o = g.node(0, 0);
            let d = g.node(0, 0);
            g.edge(s, o);
            g.edge(o, d);
            start.insert(name.as_str(), s);
            objects.insert(name.as_str(), o);
            done.insert(name.as_str(), d);
            // With both generators, CMake builds a precompiled header
            // before any of the target's objects.
            let gate = match extra.get(name.as_str()) {
                Some(&ms) => {
                    let pch = g.node(ms, 0);
                    g.edge(s, pch);
                    g.edge(pch, o);
                    pch
                }
                None => s,
            };
            compiles.insert(name.as_str(), gate);
        }
        for name in &names {
            for dep in targets.deps.get(name.as_str()).into_iter().flatten() {
                let Some(&dep_done) = done.get(dep.as_str()) else {
                    continue;
                };
                match order {
                    Order::Make => g.edge(dep_done, start[name.as_str()]),
                    Order::Ninja => g.edge(dep_done, objects[name.as_str()]),
                }
            }
        }
        for task in tasks {
            let t = task.target.as_str();
            let n = g.node(task.ms.max(1), task.start_ms);
            match task.kind {
                StepKind::Compile => {
                    g.edge(compiles[t], n);
                    g.edge(n, objects[t]);
                }
                StepKind::Link | StepKind::Other => {
                    g.edge(objects[t], n);
                    g.edge(n, done[t]);
                }
            }
        }
        g
    }

    fn node(&mut self, ms: u64, key: u64) -> usize {
        self.ms.push(ms);
        self.key.push(key);
        self.waiting_for.push(0);
        self.then.push(Vec::new());
        self.ms.len() - 1
    }

    fn edge(&mut self, from: usize, to: usize) {
        self.then[from].push(to);
        self.waiting_for[to] += 1;
    }

    /// List scheduling: whenever a job slot is free, start the ready task
    /// that started first in the real build.
    fn run(mut self, jobs: usize) -> u64 {
        let mut ready: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
        let mut running: BinaryHeap<Reverse<(u64, usize)>> = BinaryHeap::new();
        let mut now = 0;
        let mut end = 0;
        let mut zero: Vec<usize> = (0..self.ms.len()).filter(|&n| self.waiting_for[n] == 0).collect();
        loop {
            // Finish zero-length nodes at once; queue real tasks.
            while let Some(n) = zero.pop() {
                if self.ms[n] == 0 {
                    self.finish(n, &mut zero);
                } else {
                    ready.push(Reverse((self.key[n], n)));
                }
            }
            while running.len() < jobs
                && let Some(Reverse((_, n))) = ready.pop()
            {
                running.push(Reverse((now + self.ms[n], n)));
            }
            let Some(Reverse((t, n))) = running.pop() else {
                break;
            };
            now = t;
            end = end.max(t);
            self.finish(n, &mut zero);
        }
        end
    }

    fn finish(&mut self, n: usize, newly_ready: &mut Vec<usize>) {
        for i in 0..self.then[n].len() {
            let next = self.then[n][i];
            self.waiting_for[next] -= 1;
            if self.waiting_for[next] == 0 {
                newly_ready.push(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn task(output: &str, target: &str, kind: StepKind, start_ms: u64, ms: u64) -> Task {
        Task {
            output: output.into(),
            target: target.into(),
            kind,
            start_ms,
            ms,
        }
    }

    /// `app` links `core`, `core` links `base`. base has one slow object.
    fn example() -> (Vec<Task>, Targets) {
        let tasks = vec![
            task("base.dir/a.o", "base", StepKind::Compile, 0, 1000),
            task("libbase.a", "base", StepKind::Link, 1000, 100),
            task("core.dir/b.o", "core", StepKind::Compile, 1100, 300),
            task("core.dir/c.o", "core", StepKind::Compile, 1100, 400),
            task("libcore.a", "core", StepKind::Link, 1500, 100),
            task("app.dir/m.o", "app", StepKind::Compile, 1600, 200),
            task("app", "app", StepKind::Link, 1800, 500),
        ];
        let mut targets = Targets::default();
        targets.deps.insert("base".into(), BTreeSet::new());
        targets
            .deps
            .insert("core".into(), BTreeSet::from(["base".into()]));
        targets
            .deps
            .insert("app".into(), BTreeSet::from(["core".into(), "base".into()]));
        (tasks, targets)
    }

    #[test]
    fn critical_path_by_generator() {
        let (tasks, targets) = example();
        let make = critical_path(&tasks, &targets, Order::Make);
        assert_eq!(make.ms, 1000 + 100 + 400 + 100 + 200 + 500);
        let names: Vec<&str> = make.steps.iter().map(|s| s.target.as_str()).collect();
        assert_eq!(names, ["base", "core", "app"]);
        assert_eq!(make.steps[1].slowest_object.as_deref(), Some("core.dir/c.o"));

        // With Ninja, core's and app's objects compile while base does.
        let ninja = critical_path(&tasks, &targets, Order::Ninja);
        assert_eq!(ninja.ms, 1000 + 100 + 100 + 500);
    }

    #[test]
    fn simulation() {
        let (tasks, targets) = example();
        let none = BTreeMap::new();
        // One job: everything in a row.
        assert_eq!(simulate(&tasks, &targets, Order::Make, 1, &none), 2600);
        // Make with many jobs is bound by the chain.
        assert_eq!(simulate(&tasks, &targets, Order::Make, 8, &none), 2300);
        assert_eq!(simulate(&tasks, &targets, Order::Ninja, 8, &none), 1700);
        // A precompiled header for core that takes 250 ms.
        let pch = BTreeMap::from([("core".to_string(), 250)]);
        assert_eq!(simulate(&tasks, &targets, Order::Make, 8, &pch), 2550);
    }

    #[test]
    fn replay_with_faster_files() {
        let (tasks, targets) = example();
        let replay = Replay::new(tasks, targets, Order::Make, 8);
        // c.o is on the critical path: 300 ms less there ends the build
        // 100 ms sooner, because b.o (300 ms) then takes longest.
        let faster = HashMap::from([("core.dir/c.o".to_string(), 300)]);
        assert_eq!(replay.saving(&faster), 100);
        // b.o runs next to the slower c.o, so making it faster saves nothing.
        let faster = HashMap::from([("core.dir/b.o".to_string(), 200)]);
        assert_eq!(replay.saving(&faster), 0);
        // base's object holds everything up.
        let faster = HashMap::from([("base.dir/a.o".to_string(), 600)]);
        assert_eq!(replay.saving(&faster), 600);
        assert!(replay.has("libcore.a") && !replay.has("nope.o"));
    }
}
