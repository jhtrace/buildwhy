//! `buildwhy html`: all three reports as one HTML page with pictures: a
//! graph of headers, object files and targets, a timeline of the last
//! build, and bar charts of the costliest headers.
//!
//! The page is a single file with the script and styles inlined, so it
//! opens offline and can be attached to a CI run. The data goes into the
//! page as JSON and the script only ever puts it into the page as text.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::build_log::BuildLog;
use crate::deps::DepsEntry;
use crate::paths::{self, PathCtx, StepKind};
use crate::rebuild::RebuildReport;
use crate::timing;

const TEMPLATE: &str = include_str!("report.html");
const DATA_MARKER: &str = "__BUILDWHY_DATA__";

/// The page's name when no `-o` is given.
pub const DEFAULT_NAME: &str = "buildwhy-report.html";

/// Limits that keep the graph readable (and the page fast) on big projects.
pub struct Limits {
    pub objects: usize,
    pub headers: usize,
    pub include_system: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Header,
    Object,
    Target,
}

#[derive(Debug, Serialize)]
pub struct Node {
    pub name: String,
    pub kind: NodeKind,
    /// Compile time for objects, the sum over its objects for targets, and
    /// the cost of recompiling everything that includes it for headers.
    pub ms: u64,
    /// Rebuilt by the next build (from the `why` report).
    pub rebuild: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct Graph {
    pub nodes: Vec<Node>,
    /// Pairs of indexes into `nodes`: header -> object, object -> target.
    pub links: Vec<[usize; 2]>,
    /// Objects and headers left out because of the limits.
    pub hidden_objects: usize,
    pub hidden_headers: usize,
}

/// One step of the last build, for the timeline.
#[derive(Debug, Serialize)]
pub struct Bar {
    pub start_ms: u64,
    pub end_ms: u64,
    pub output: String,
    pub target: String,
    pub kind: StepKind,
}

pub fn graph(
    deps: &[DepsEntry],
    log: Option<&BuildLog>,
    rebuild: Option<&RebuildReport>,
    ctx: &PathCtx,
    limits: &Limits,
) -> Graph {
    let durations = log.map(|l| l.latest_durations()).unwrap_or_default();
    let (rebuilt_outputs, changed_files) = rebuild.map(rebuild_sets).unwrap_or_default();

    let ms_of = |output: &str| durations.get(output).copied().unwrap_or(0);

    // The slowest objects first, so the limit drops the cheap ones.
    let mut objects: Vec<&DepsEntry> = deps
        .iter()
        .filter(|d| paths::step_kind(&d.output) == StepKind::Compile)
        .collect();
    objects.sort_by_key(|d| std::cmp::Reverse(ms_of(&d.output)));

    // Costs are summed over all objects, shown or not, so they match the
    // headers report.
    let mut target_ms: HashMap<String, u64> = HashMap::new();
    // Header path -> (shown name, cost, objects that include it, by index
    // into `objects`).
    let mut headers: HashMap<PathBuf, (String, u64, Vec<usize>)> = HashMap::new();
    for (i, entry) in objects.iter().enumerate() {
        let ms = ms_of(&entry.output);
        *target_ms.entry(paths::cmake_target(&entry.output)).or_default() += ms;
        for dep in &entry.deps {
            if paths::is_source_file(dep) || !(limits.include_system || ctx.is_project(dep)) {
                continue;
            }
            let (_, cost, includers) = headers
                .entry(ctx.abs(dep))
                .or_insert_with(|| (ctx.display(dep), 0, Vec::new()));
            // The same header can be listed twice under different spellings.
            if includers.last() != Some(&i) {
                includers.push(i);
                *cost += ms;
            }
        }
    }

    let mut g = Graph {
        hidden_objects: objects.len().saturating_sub(limits.objects),
        ..Graph::default()
    };
    let mut targets: HashMap<String, usize> = HashMap::new();
    // Node index of each shown object, in the order of `objects`.
    let mut object_nodes: Vec<usize> = Vec::new();
    for entry in objects.iter().take(limits.objects) {
        let rebuild = rebuilt_outputs.contains(entry.output.as_str());
        let object = g.nodes.len();
        object_nodes.push(object);
        g.nodes.push(Node {
            name: entry.output.clone(),
            kind: NodeKind::Object,
            ms: ms_of(&entry.output),
            rebuild,
        });

        let name = paths::cmake_target(&entry.output);
        let target = *targets.entry(name.clone()).or_insert_with(|| {
            g.nodes.push(Node {
                ms: target_ms[&name],
                rebuild: rebuilt_outputs.iter().any(|out| is_link_output_of(out, &name)),
                kind: NodeKind::Target,
                name,
            });
            g.nodes.len() - 1
        });
        g.nodes[target].rebuild |= rebuild;
        g.links.push([object, target]);
    }

    let mut headers: Vec<(String, u64, Vec<usize>)> = headers.into_values().collect();
    headers.sort_by(|a, b| b.1.cmp(&a.1).then(b.2.len().cmp(&a.2.len())).then(a.0.cmp(&b.0)));
    g.hidden_headers = headers.len().saturating_sub(limits.headers);
    headers.truncate(limits.headers);

    for (name, ms, includers) in headers {
        let header = g.nodes.len();
        g.nodes.push(Node {
            rebuild: changed_files.contains(&name),
            name,
            kind: NodeKind::Header,
            ms,
        });
        for i in includers {
            if let Some(&object) = object_nodes.get(i) {
                g.links.push([header, object]);
            }
        }
    }
    g
}

/// Whether a library or executable is the output of a CMake target:
/// `libcore.a`, `libcore.so.1`, `core.dll` or `bin/app` for `core` or `app`.
fn is_link_output_of(output: &str, target: &str) -> bool {
    if paths::step_kind(output) != StepKind::Link {
        return false;
    }
    let file = output.rsplit(['/', '\\']).next().unwrap_or(output);
    let file = file
        .strip_prefix("lib")
        .filter(|f| f.starts_with(target))
        .unwrap_or(file);
    file == target
        || file
            .strip_prefix(target)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// Outputs the next build reruns, and the changed files that cause it (as
/// shown by `PathCtx::display`).
fn rebuild_sets(r: &RebuildReport) -> (HashSet<&str>, HashSet<String>) {
    let mut outputs: HashSet<&str> = r.downstream.iter().map(String::as_str).collect();
    let mut changed = HashSet::new();
    for cause in &r.causes {
        outputs.extend(cause.outputs.iter().map(String::as_str));
        changed.extend(cause.subject.clone());
    }
    (outputs, changed)
}

pub fn timeline(log: &BuildLog) -> Vec<Bar> {
    let (steps, _) = timing::last_build(log);
    let start = steps.iter().map(|s| s.start_ms).min().unwrap_or(0);
    steps
        .iter()
        .map(|step| Bar {
            start_ms: step.start_ms.saturating_sub(start),
            end_ms: step.end_ms.saturating_sub(start),
            output: step.outputs[0].clone(),
            target: paths::cmake_target(&step.outputs[0]),
            kind: paths::step_kind(&step.outputs[0]),
        })
        .collect()
}

/// The finished page, with `data` (all reports, the graph and the timeline)
/// built in.
pub fn page(data: &Value) -> String {
    TEMPLATE.replacen(DATA_MARKER, &json_for_script(data), 1)
}

/// Where the page goes when no `-o` is given, in order: the current
/// directory, the build directory, then the home directory. Not /tmp or a
/// hidden directory, because browsers installed as snaps can't read those.
pub fn default_places(build_dir: &Path) -> Vec<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let mut dirs = vec![PathBuf::from("."), build_dir.to_path_buf()];
    dirs.extend(home.map(PathBuf::from));
    let mut places: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        // The same directory can come up twice, e.g. when run from the build dir.
        let dir = fs::canonicalize(&dir).unwrap_or(dir);
        let place = dir.join(DEFAULT_NAME);
        if !places.contains(&place) {
            places.push(place);
        }
    }
    places
}

/// Writes the page to `path`. The page goes into a new file next to it
/// first and is then renamed over `path`, so a symlink at `path` is
/// replaced rather than followed, and a failed write leaves the old file.
///
/// With `only_replace_reports`, an existing file at `path` is only replaced
/// if it is an earlier report, so a default location never clobbers a file
/// the user put there.
pub fn save(page: &str, path: &Path, only_replace_reports: bool) -> io::Result<()> {
    if only_replace_reports && fs::symlink_metadata(path).is_ok() && !is_report(path) {
        return Err(io::Error::new(
            ErrorKind::AlreadyExists,
            "a file that isn't a buildwhy report is already there",
        ));
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    // `create_new` fails on anything already there, a symlink included, so
    // `temp` is only ours (and only ours to clean up) once this succeeds.
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let written = file
        .write_all(page.as_bytes())
        .and_then(|()| keep_permissions(path, &file))
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// Gives the new file the permissions of the regular file it replaces, so
/// a report someone made private stays private.
fn keep_permissions(old: &Path, new: &fs::File) -> io::Result<()> {
    match fs::symlink_metadata(old) {
        Ok(meta) if meta.is_file() => new.set_permissions(meta.permissions()),
        _ => Ok(()),
    }
}

/// Whether `path` is a regular file that starts like one of our pages.
fn is_report(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let mut start = Vec::new();
    meta.is_file()
        && fs::File::open(path)
            .and_then(|f| f.take(1024).read_to_end(&mut start))
            .is_ok()
        && String::from_utf8_lossy(&start).contains("<title>buildwhy report</title>")
}

/// Opens `path` in the default browser. Doesn't wait for the browser.
pub fn open_in_browser(path: &Path) -> io::Result<()> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        // Not `cmd /c start`, which would read `&` and `^` in the path.
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| io::Error::new(e.kind(), format!("{program}: {e}")))
}

/// JSON that is safe inside a `<script>` element. File names can contain
/// anything, and a `</script>` in one would end the element early. In JSON
/// these characters only show up inside strings, where `\u` escapes mean
/// the same thing.
fn json_for_script(data: &Value) -> String {
    data.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(output: &str, deps: &[&str]) -> DepsEntry {
        DepsEntry {
            output: output.into(),
            deps: deps.iter().map(|d| d.to_string()).collect(),
            stale: false,
        }
    }

    #[test]
    fn graph_links_headers_objects_and_targets() {
        let ctx = PathCtx::new("/p/build".into(), Some("/p".into()));
        let deps = vec![
            entry(
                "CMakeFiles/core.dir/a.cpp.o",
                &["../a.cpp", "../common.h", "/usr/include/stdio.h"],
            ),
            entry("CMakeFiles/core.dir/b.cpp.o", &["../b.cpp", "../common.h"]),
            entry("libcore.a", &["CMakeFiles/core.dir/a.cpp.o"]),
        ];
        let log = crate::ninja_log::parse(
            "# ninja log v5\n0\t300\t1\tCMakeFiles/core.dir/a.cpp.o\th1\n0\t200\t1\tCMakeFiles/core.dir/b.cpp.o\th2\n",
        )
        .unwrap();
        let limits = Limits {
            objects: 10,
            headers: 10,
            include_system: false,
        };
        let g = graph(&deps, Some(&log), None, &ctx, &limits);

        let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "CMakeFiles/core.dir/a.cpp.o",
                "core",
                "CMakeFiles/core.dir/b.cpp.o",
                "common.h"
            ]
        );
        assert_eq!(g.nodes[1].ms, 500);
        assert_eq!(g.nodes[3].ms, 500);
        assert_eq!(g.links, [[0, 1], [2, 1], [3, 0], [3, 2]]);

        // Hidden objects still count towards the costs.
        let small = Limits { objects: 1, ..limits };
        let g = graph(&deps, Some(&log), None, &ctx, &small);
        assert_eq!(g.hidden_objects, 1);
        assert_eq!(g.nodes.len(), 3);
        assert_eq!(g.nodes[1].ms, 500);
        assert_eq!(g.nodes[2].ms, 500);
        assert_eq!(g.links, [[0, 1], [2, 0]]);
    }

    #[test]
    fn link_outputs() {
        assert!(is_link_output_of("libcore.a", "core"));
        assert!(is_link_output_of("lib/libcore.so.1.2", "core"));
        assert!(is_link_output_of("bin/app", "app"));
        assert!(is_link_output_of("libfoo.dylib", "libfoo"));
        assert!(!is_link_output_of("libcore_extra.a", "core"));
        assert!(!is_link_output_of("CMakeFiles/core.dir/a.cpp.o", "core"));
    }

    #[test]
    fn file_names_cannot_close_the_script() {
        let html = page(&json!({ "name": "</script><img src=x onerror=alert(1)>&" }));
        assert!(!html.contains("</script><img"));
        assert!(html.contains("\\u003c/script\\u003e\\u003cimg src=x onerror=alert(1)\\u003e\\u0026"));
        assert!(!html.contains(DATA_MARKER));
    }
    #[test]
    fn saving_never_clobbers_or_follows_links() {
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join(DEFAULT_NAME);
        let page = page(&json!({}));

        // A new file, then an earlier report, are both fine.
        save(&page, &report, true).unwrap();
        save(&page, &report, true).unwrap();
        assert!(is_report(&report));

        // Someone else's file is left alone at a default place, but `-o`
        // still replaces it.
        let mine = dir.path().join("notes.html");
        fs::write(&mine, "my notes").unwrap();
        assert!(save(&page, &mine, true).is_err());
        assert_eq!(fs::read_to_string(&mine).unwrap(), "my notes");
        save(&page, &mine, false).unwrap();
        assert!(is_report(&mine));

        // A symlink is replaced, not written through.
        #[cfg(unix)]
        {
            let target = dir.path().join("target.txt");
            fs::write(&target, "keep").unwrap();
            let link = dir.path().join("link.html");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(save(&page, &link, true).is_err());
            save(&page, &link, false).unwrap();
            assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
            assert!(is_report(&link));
        }

        // A private report stays private.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&report, fs::Permissions::from_mode(0o600)).unwrap();
            save(&page, &report, true).unwrap();
            assert_eq!(fs::metadata(&report).unwrap().permissions().mode() & 0o777, 0o600);
        }

        // A file in the way of the temporary name isn't touched.
        let temp = dir
            .path()
            .join(format!(".{DEFAULT_NAME}.{}.tmp", std::process::id()));
        fs::write(&temp, "not ours").unwrap();
        assert!(save(&page, &report, true).is_err());
        assert_eq!(fs::read_to_string(&temp).unwrap(), "not ours");
        fs::remove_file(&temp).unwrap();

        // No temporary files are left behind.
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(
            names.iter().all(|n| !n.to_string_lossy().ends_with(".tmp")),
            "{names:?}"
        );
    }

    #[test]
    fn default_places_are_tried_in_order_without_repeats() {
        let dir = tempfile::tempdir().unwrap();
        let places = default_places(Path::new("."));
        assert_eq!(places[0], fs::canonicalize(".").unwrap().join(DEFAULT_NAME));
        assert_ne!(places.get(1), Some(&places[0]));
        let places = default_places(dir.path());
        assert_eq!(
            places[1],
            fs::canonicalize(dir.path()).unwrap().join(DEFAULT_NAME)
        );
    }
}
