//! Works out what `make` would rebuild in a CMake "Unix Makefiles" build
//! directory, without running make.
//!
//! `make -n` is no help here: CMake's makefiles only learn about header
//! dependencies in a "depend" step that runs during the real build, so a
//! dry run misses every changed header. Instead we read the same files
//! make would read and compare modification times ourselves:
//!
//! - `CMakeFiles/Makefile2`: which targets `all` (or a named target) builds;
//! - `<target>.dir/build.make`: the rules for objects, libraries and
//!   executables;
//! - `<target>.dir/*.d`, `compiler_depend.make` and `depend.make`: the
//!   headers each object file includes.
//!
//! The result is a list of the same `Explain` records ninja's explain
//! output gives, so `rebuild` can group them the same way.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::deps::DepsEntry;
use crate::explain::Explain;
use crate::makefile::Rules;
use crate::paths;
use crate::targets::Targets;

/// Generated makefiles bigger than this are skipped.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Dependency chains longer than this are cut off. Real ones are a handful
/// of steps long; this keeps a broken makefile from overflowing the stack.
const MAX_DEPTH: usize = 200;

/// What `make` would rebuild for `goals` (all targets if empty).
pub fn explain(build_dir: &Path, goals: &[String]) -> Result<Vec<Explain>, String> {
    let mut events = Vec::new();
    if let Some(input) = cmake_rerun_cause(build_dir) {
        events.push(Explain::InputNewer {
            output: "Makefile".to_string(),
            input,
        });
    }

    let top = read_rules(&[build_dir.join("CMakeFiles/Makefile2")])?;
    let mut build = Rules::default();
    let mut depfiles = Rules::default();
    let names = build_dir_names(build_dir);
    for dir in target_dirs(build_dir, &names)? {
        build.add(&read(&build_dir.join(&dir).join("build.make"))?);
        read_depfiles(build_dir, &dir, &mut depfiles)?;
    }
    let build = relative_to(&names, build);
    let depfiles = relative_to(&names, depfiles);

    let goals = if goals.is_empty() {
        vec!["all".to_string()]
    } else {
        goals.to_vec()
    };
    let mut roots = Vec::new();
    for goal in &goals {
        if top.prereqs.contains_key(goal) {
            roots.extend(targets_for_goal(&top, goal));
        } else if build.prereqs.contains_key(goal) {
            roots.push(goal.clone());
        } else {
            return Err(format!("no target named `{goal}` in {}", build_dir.display()));
        }
    }

    let mut checker = Checker {
        build_dir,
        build: &build,
        depfiles: &depfiles,
        mtimes: HashMap::new(),
        dirty: HashMap::new(),
        events,
    };
    for root in &roots {
        checker.is_dirty(root, 0);
    }
    Ok(checker.events)
}

/// Header dependencies of every object file, from the compiler's `.d` files
/// and CMake's `depend.make` / `compiler_depend.make`.
pub fn deps(build_dir: &Path) -> Result<Vec<DepsEntry>, String> {
    let mut rules = Rules::default();
    let names = build_dir_names(build_dir);
    for dir in target_dirs(build_dir, &names)? {
        read_depfiles(build_dir, &dir, &mut rules)?;
    }
    Ok(relative_to(&names, rules)
        .prereqs
        .into_iter()
        .filter(|(_, deps)| !deps.is_empty())
        .map(|(output, deps)| DepsEntry {
            output,
            deps: deps.into_iter().collect(),
            stale: false,
        })
        .collect())
}

/// Which targets wait for which (from `CMakeFiles/Makefile2`, where
/// `<dir>/all: <other dir>/all` means one target waits for another), and
/// which library or executable each target links (the rule in its
/// build.make that depends on `<dir>/link.txt`).
pub fn targets(build_dir: &Path) -> Result<Targets, String> {
    let names = build_dir_names(build_dir);
    let top = relative_to(&names, read_rules(&[build_dir.join("CMakeFiles/Makefile2")])?);
    let mut targets = Targets::default();
    for (rule, prereqs) in &top.prereqs {
        let Some(dir) = rule.strip_suffix("/all") else {
            continue;
        };
        if !dir.ends_with(".dir") {
            continue;
        }
        let deps = prereqs
            .iter()
            .filter_map(|p| p.strip_suffix("/all"))
            .filter(|p| p.ends_with(".dir"))
            .map(|p| paths::cmake_target(&format!("{p}/")))
            .collect();
        targets.deps.insert(paths::cmake_target(&format!("{dir}/")), deps);
    }

    for dir in target_dirs(build_dir, &names)? {
        let link_txt = format!("{}/link.txt", dir.to_string_lossy());
        let build = relative_to(&names, read_rules(&[build_dir.join(&dir).join("build.make")])?);
        let target = paths::cmake_target(&format!("{}/", dir.to_string_lossy()));
        for (output, prereqs) in build.prereqs {
            if prereqs.contains(&link_txt) {
                targets.outputs.insert(output, target.clone());
            }
        }
    }
    Ok(targets)
}

/// Decides, file by file, whether make would rebuild it, and records why.
struct Checker<'a> {
    build_dir: &'a Path,
    build: &'a Rules,
    depfiles: &'a Rules,
    mtimes: HashMap<String, Option<SystemTime>>,
    dirty: HashMap<String, bool>,
    events: Vec<Explain>,
}

impl Checker<'_> {
    fn is_dirty(&mut self, target: &str, depth: usize) -> bool {
        if let Some(&dirty) = self.dirty.get(target) {
            return dirty;
        }
        if depth > MAX_DEPTH {
            return false;
        }
        // Mark it first so a dependency cycle can't recurse forever.
        self.dirty.insert(target.to_string(), false);

        let prereqs = self.prereqs_of(target);
        let mut rebuilt_input = None;
        let mut newest: Option<(SystemTime, String)> = None;
        for p in &prereqs {
            let has_rule = self.build.prereqs.contains_key(p);
            if has_rule && self.is_dirty(p, depth + 1) && rebuilt_input.is_none() {
                rebuilt_input = Some(p.clone());
            }
            match self.mtime(p) {
                Some(t) => {
                    if newest.as_ref().is_none_or(|(n, _)| t > *n) {
                        newest = Some((t, p.clone()));
                    }
                }
                None if has_rule => {}
                // A header that was deleted: CMake's depend files have an
                // empty rule for each header, so make just recompiles.
                None if !self.listed_in_build_make(target, p) => {
                    rebuilt_input.get_or_insert(p.clone());
                }
                None => self.events.push(Explain::InputMissing { path: p.clone() }),
            }
        }

        if self.build.phony.contains(target) {
            let dirty = rebuilt_input.is_some();
            self.dirty.insert(target.to_string(), dirty);
            return dirty;
        }

        let output = target.to_string();
        let event = match (self.mtime(target), rebuilt_input, newest) {
            (None, _, _) => Some(Explain::OutputMissing { output }),
            (Some(_), Some(input), _) => Some(Explain::InputNewer { output, input }),
            (Some(own), None, Some((t, input))) if t > own => Some(if is_command_file(&input) {
                Explain::CommandChanged { output }
            } else {
                Explain::InputNewer { output, input }
            }),
            _ => None,
        };
        let dirty = event.is_some();
        if let Some(event) = event {
            self.events.push(event);
            self.events.push(Explain::Dirty {
                node: target.to_string(),
            });
        }
        self.dirty.insert(target.to_string(), dirty);
        dirty
    }

    /// Prerequisites from build.make plus the headers from depend files.
    fn prereqs_of(&self, target: &str) -> BTreeSet<String> {
        let mut all = BTreeSet::new();
        for rules in [self.build, self.depfiles] {
            if let Some(p) = rules.prereqs.get(target) {
                all.extend(p.iter().cloned());
            }
        }
        all
    }

    fn listed_in_build_make(&self, target: &str, prereq: &str) -> bool {
        self.build.prereqs.get(target).is_some_and(|p| p.contains(prereq))
    }

    fn mtime(&mut self, path: &str) -> Option<SystemTime> {
        if let Some(t) = self.mtimes.get(path) {
            return *t;
        }
        let t = fs::metadata(self.build_dir.join(path))
            .and_then(|m| m.modified())
            .ok();
        self.mtimes.insert(path.to_string(), t);
        t
    }
}

/// CMake writes compile flags to `flags.make` and the link command to
/// `link.txt`, and only rewrites them when they change. So one of them
/// being newer than an output means the command changed.
fn is_command_file(path: &str) -> bool {
    path.ends_with("/flags.make") || path.ends_with("/link.txt")
}

/// The build.make targets that `make <goal>` ends up running. Follows the
/// phony rules in Makefile2, adding the steps CMake runs from recipes:
/// `<dir>/rule` runs `<dir>/all`, which runs `<dir>/depend` (custom
/// commands like generated headers) and then `<dir>/build`.
fn targets_for_goal(top: &Rules, goal: &str) -> Vec<String> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut todo = vec![goal.to_string()];
    while let Some(name) = todo.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some(dir) = name.strip_suffix("/rule") {
            todo.push(format!("{dir}/all"));
        }
        if let Some(dir) = name.strip_suffix("/all")
            && dir.ends_with(".dir")
        {
            roots.push(format!("{dir}/depend"));
            roots.push(format!("{dir}/build"));
        }
        if let Some(prereqs) = top.prereqs.get(&name) {
            todo.extend(prereqs.iter().cloned());
        }
    }
    roots.sort();
    roots
}

/// Target directories relative to the build dir, like `CMakeFiles/core.dir`
/// and `lib/CMakeFiles/sub.dir`.
fn target_dirs(build_dir: &Path, names: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let text = read(&build_dir.join("CMakeFiles/TargetDirectories.txt"))?;
    Ok(text
        .lines()
        .filter_map(|line| strip_build_dir(names, Path::new(line.trim())))
        // Stay inside the build dir.
        .filter(|dir| dir.components().all(|c| matches!(c, Component::Normal(_))))
        .filter(|dir| build_dir.join(dir).join("build.make").is_file())
        .collect())
}

/// Adds the header dependencies from the target directory. The compiler's
/// `.d` files are the newest: CMake only copies them into
/// `compiler_depend.make` on the next build. So an object's `.d` file wins,
/// and `compiler_depend.make` / `depend.make` (older CMake) fill in objects
/// that don't have one.
fn read_depfiles(build_dir: &Path, target_dir: &Path, rules: &mut Rules) -> Result<(), String> {
    let dir = build_dir.join(target_dir);
    let mut fresh = Rules::default();
    let mut d_files = Vec::new();
    find_d_files(&dir, &mut d_files);
    for file in &d_files {
        fresh.add(&read(file)?);
    }
    let mut cached = Rules::default();
    for file in [dir.join("depend.make"), dir.join("compiler_depend.make")] {
        if file.is_file() {
            cached.add(&read(&file)?);
        }
    }
    for (target, prereqs) in cached.prereqs {
        fresh.prereqs.entry(target).or_insert(prereqs);
    }
    for (target, prereqs) in fresh.prereqs {
        rules.prereqs.entry(target).or_default().extend(prereqs);
    }
    Ok(())
}

/// `.d` files below `dir`. Symlinks are not followed.
fn find_d_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            find_d_files(&path, out);
        } else if kind.is_file() && path.extension().is_some_and(|e| e == "d") {
            out.push(path);
        }
    }
}

/// Why CMake would re-run before building, if it would. CMake does this
/// when one of the files in `CMAKE_MAKEFILE_DEPENDS` (in
/// `CMakeFiles/Makefile.cmake`) is newer than one of the
/// `CMAKE_MAKEFILE_OUTPUTS`, or when an output or one of the
/// `CMAKE_MAKEFILE_PRODUCTS` is missing.
fn cmake_rerun_cause(build_dir: &Path) -> Option<String> {
    let text = read(&build_dir.join("CMakeFiles/Makefile.cmake")).ok()?;
    let mtime = |p: &String| fs::metadata(build_dir.join(p)).and_then(|m| m.modified()).ok();

    let missing_product = cmake_list(&text, "CMAKE_MAKEFILE_PRODUCTS")
        .iter()
        .any(|p| mtime(p).is_none());
    let oldest_output = cmake_list(&text, "CMAKE_MAKEFILE_OUTPUTS")
        .iter()
        .map(|p| match missing_product {
            true => SystemTime::UNIX_EPOCH,
            false => mtime(p).unwrap_or(SystemTime::UNIX_EPOCH),
        })
        .min()?;
    let depends = cmake_list(&text, "CMAKE_MAKEFILE_DEPENDS");
    // A deleted CMake file also makes CMake re-run (and usually fail).
    if let Some(missing) = depends.iter().find(|p| mtime(p).is_none()) {
        return Some(missing.clone());
    }
    depends
        .into_iter()
        .filter_map(|p| Some((mtime(&p)?, p)))
        .filter(|(t, _)| *t > oldest_output)
        .max()
        .map(|(_, p)| p)
}

/// The quoted items of `set(NAME "a" "b" ...)`.
fn cmake_list(text: &str, name: &str) -> Vec<String> {
    let Some(start) = text.find(&format!("set({name}\n")) else {
        return Vec::new();
    };
    let body = &text[start..];
    let body = &body[..body.find(')').unwrap_or(body.len())];
    body.lines()
        .skip(1)
        .filter_map(|line| line.trim().strip_prefix('"')?.strip_suffix('"'))
        .map(str::to_string)
        .collect()
}

/// The ways the build dir is spelled: our canonical path, and the path
/// CMake was given, which can differ when it goes through a symlink (on
/// macOS, /var is a symlink to /private/var).
fn build_dir_names(build_dir: &Path) -> Vec<PathBuf> {
    let mut names = vec![build_dir.to_path_buf()];
    let makefile2 = read(&build_dir.join("CMakeFiles/Makefile2")).unwrap_or_default();
    let cmake_name = makefile2
        .lines()
        .find_map(|line| line.strip_prefix("CMAKE_BINARY_DIR = "))
        .map(|dir| PathBuf::from(dir.trim().replace("\\ ", " ")));
    if let Some(dir) = cmake_name
        && dir != build_dir
    {
        names.push(dir);
    }
    names
}

/// `path` relative to the build dir, if it is inside it.
fn strip_build_dir(names: &[PathBuf], path: &Path) -> Option<PathBuf> {
    names
        .iter()
        .find_map(|dir| path.strip_prefix(dir).ok())
        .map(paths::clean)
}

/// The same rules with paths inside the build dir written relative to it.
/// The makefiles name a generated header `gen/v.h`, the compiler's `.d`
/// files name it `/full/path/build/gen/v.h`; this makes them match.
fn relative_to(names: &[PathBuf], rules: Rules) -> Rules {
    let name = |p: String| match strip_build_dir(names, Path::new(&p)) {
        Some(rel) => rel.to_string_lossy().into_owned(),
        None => p,
    };
    Rules {
        prereqs: rules
            .prereqs
            .into_iter()
            .map(|(target, prereqs)| (name(target), prereqs.into_iter().map(name).collect()))
            .collect(),
        phony: rules.phony.into_iter().map(name).collect(),
    }
}

fn read(path: &Path) -> Result<String, String> {
    let size = fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!("{} is too big ({size} bytes)", path.display()));
    }
    // Lossy so a stray non-UTF-8 byte in a file name doesn't stop everything.
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_rules(files: &[PathBuf]) -> Result<Rules, String> {
    let mut rules = Rules::default();
    for file in files {
        rules.add(&read(file)?);
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_cmake_goals() {
        let mut top = Rules::default();
        top.add(
            "all: CMakeFiles/app.dir/all\nall: lib/all\n.PHONY : all\n\
             lib/all: lib/CMakeFiles/sub.dir/all\n\
             CMakeFiles/app.dir/all: CMakeFiles/core.dir/all\n\
             CMakeFiles/core.dir/all:\n\
             lib/CMakeFiles/sub.dir/all:\n\
             CMakeFiles/core.dir/rule: cmake_check_build_system\n\
             core: CMakeFiles/core.dir/rule\n",
        );
        assert_eq!(
            targets_for_goal(&top, "all"),
            vec![
                "CMakeFiles/app.dir/build",
                "CMakeFiles/app.dir/depend",
                "CMakeFiles/core.dir/build",
                "CMakeFiles/core.dir/depend",
                "lib/CMakeFiles/sub.dir/build",
                "lib/CMakeFiles/sub.dir/depend"
            ]
        );
        assert_eq!(
            targets_for_goal(&top, "core"),
            vec!["CMakeFiles/core.dir/build", "CMakeFiles/core.dir/depend"]
        );
    }

    #[test]
    fn build_dir_paths_become_relative() {
        let mut rules = Rules::default();
        rules.add("/b/CMakeFiles/v.dir/v.cpp.o: /b/gen/../gen/v.h /src/v.cpp\n.PHONY : /b/x\n");
        let rules = relative_to(&[PathBuf::from("/x"), PathBuf::from("/b")], rules);
        assert_eq!(
            rules.prereqs["CMakeFiles/v.dir/v.cpp.o"],
            BTreeSet::from(["gen/v.h".to_string(), "/src/v.cpp".to_string()])
        );
        assert!(rules.phony.contains("x"));
    }

    #[test]
    fn reads_cmake_lists() {
        let text = "set(CMAKE_MAKEFILE_DEPENDS\n  \"CMakeCache.txt\"\n  \"/src/CMakeLists.txt\"\n  )\n\
                    set(CMAKE_MAKEFILE_OUTPUTS\n  \"Makefile\"\n  )\n";
        assert_eq!(
            cmake_list(text, "CMAKE_MAKEFILE_DEPENDS"),
            vec!["CMakeCache.txt", "/src/CMakeLists.txt"]
        );
        assert_eq!(cmake_list(text, "CMAKE_MAKEFILE_OUTPUTS"), vec!["Makefile"]);
        assert!(cmake_list(text, "NOPE").is_empty());
    }
}
