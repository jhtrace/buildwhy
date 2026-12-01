//! End-to-end tests against real CMake builds, with Ninja and with Make.
//! Skipped (with a message) when cmake, ninja or make is not installed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn have(tool: &str) -> bool {
    Command::new(tool)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn sh(cmd: &mut Command) {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "{:?} failed:\n{}{}",
        cmd,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn buildwhy(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(args)
        .output()
        .expect("run buildwhy");
    assert!(
        out.status.success(),
        "buildwhy {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

struct Project {
    _tmp: tempfile::TempDir,
    src: PathBuf,
    build: PathBuf,
    make: bool,
}

impl Project {
    /// A Ninja build, with extra compile flags (which also switch to clang).
    fn new(extra_flags: &str) -> Option<Project> {
        Project::create(false, extra_flags)
    }

    /// A Make build that records build times with `buildwhy record`.
    fn with_make() -> Option<Project> {
        Project::create(true, "")
    }

    fn create(make: bool, extra_flags: &str) -> Option<Project> {
        let tool = if make { "make" } else { "ninja" };
        if !have("cmake") || !have(tool) {
            eprintln!("skipping: cmake and {tool} are required");
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("proj");
        fs::create_dir_all(src.join("src")).unwrap();
        fs::write(
            src.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.16)\nproject(demo CXX)\n\
             option(DEMO_FLAG \"\" OFF)\n\
             add_library(core src/a.cpp src/b.cpp)\n\
             target_include_directories(core PUBLIC src)\n\
             if(DEMO_FLAG)\n  target_compile_definitions(core PRIVATE DEMO_FLAG=1)\nendif()\n\
             add_executable(app src/main.cpp)\ntarget_link_libraries(app core)\n",
        )
        .unwrap();
        fs::write(
            src.join("src/common.h"),
            "#pragma once\n#include <string>\ninline int common() { return 1; }\n",
        )
        .unwrap();
        fs::write(
            src.join("src/only_b.h"),
            "#pragma once\ninline int only_b() { return 2; }\n",
        )
        .unwrap();
        fs::write(
            src.join("src/a.cpp"),
            "#include \"common.h\"\nint a() { return common(); }\n",
        )
        .unwrap();
        fs::write(
            src.join("src/b.cpp"),
            "#include \"common.h\"\n#include \"only_b.h\"\nint b() { return only_b(); }\n",
        )
        .unwrap();
        fs::write(
            src.join("src/main.cpp"),
            "#include \"common.h\"\nint a(); int b();\nint main() { return a() + b(); }\n",
        )
        .unwrap();
        let build = src.join("build");
        let mut c = Command::new("cmake");
        c.arg("-S").arg(&src).arg("-B").arg(&build);
        c.arg("-DCMAKE_EXPORT_COMPILE_COMMANDS=ON");
        if make {
            let launcher = format!(
                "-DCMAKE_CXX_COMPILER_LAUNCHER={};record",
                env!("CARGO_BIN_EXE_buildwhy")
            );
            let linker = launcher.replace("COMPILER", "LINKER");
            c.args(["-G", "Unix Makefiles", &launcher, &linker]);
        } else {
            c.args(["-G", "Ninja"]);
        }
        if !extra_flags.is_empty() {
            c.arg(format!("-DCMAKE_CXX_FLAGS={extra_flags}"));
            c.env("CXX", "clang++");
        }
        sh(&mut c);
        let p = Project {
            _tmp: tmp,
            src,
            build,
            make,
        };
        p.build();
        Some(p)
    }

    fn build(&self) {
        let tool = if self.make { "make" } else { "ninja" };
        sh(Command::new(tool).arg("-C").arg(&self.build));
    }

    fn b(&self) -> String {
        self.build.to_string_lossy().into_owned()
    }

    fn touch(&self, rel: &str) {
        // Bump mtime well past the outputs' mtimes.
        let p = self.src.join(rel);
        let f = fs::File::options().write(true).open(&p).unwrap();
        let t = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        f.set_modified(t).unwrap();
    }
}

fn json(args: &[&str]) -> serde_json::Value {
    serde_json::from_str(&buildwhy(args)).unwrap()
}

#[test]
fn up_to_date_build() {
    let Some(p) = Project::new("") else { return };
    let out = buildwhy(&["why", "-C", &p.b()]);
    assert!(out.contains("up to date"), "{out}");
}

#[test]
fn header_change_is_grouped_into_one_cause() {
    let Some(p) = Project::new("") else { return };
    p.touch("src/common.h");
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    let causes = r["causes"].as_array().unwrap();
    assert_eq!(causes.len(), 1, "{r:#}");
    assert_eq!(causes[0]["kind"], "file_changed");
    assert_eq!(causes[0]["subject"], "src/common.h");
    assert_eq!(causes[0]["file_kind"], "header");
    assert_eq!(causes[0]["outputs"].as_array().unwrap().len(), 3);
    assert!(
        r["downstream"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d == "libcore.a")
    );

    let text = buildwhy(&["why", "-C", &p.b()]);
    assert!(
        text.contains("Header src/common.h changed. 3 object files include it"),
        "{text}"
    );
}

#[test]
fn option_change_reports_command_change() {
    let Some(p) = Project::new("") else { return };
    sh(Command::new("cmake").arg("-DDEMO_FLAG=ON").arg(&p.build));
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    let causes = r["causes"].as_array().unwrap();
    assert_eq!(causes.len(), 1, "{r:#}");
    assert_eq!(causes[0]["kind"], "command_changed");
    assert_eq!(causes[0]["targets"][0]["target"], "core");
    assert_eq!(causes[0]["outputs"].as_array().unwrap().len(), 2);
}

#[test]
fn deleted_object_and_cmake_rerun() {
    let Some(p) = Project::new("") else { return };
    fs::remove_file(p.build.join("CMakeFiles/core.dir/src/b.cpp.o")).unwrap();
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["causes"][0]["kind"], "output_missing", "{r:#}");

    p.build();
    p.touch("CMakeLists.txt");
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["cmake_rerun_because"], "CMakeLists.txt", "{r:#}");
}

#[test]
fn time_and_headers() {
    let Some(p) = Project::new("") else { return };
    let t = json(&["time", "-C", &p.b(), "--format", "json"]);
    assert_eq!(t["steps"], 5, "{t:#}");
    assert!(t["cpu_ms"].as_u64().unwrap() > 0);

    let h = json(&["headers", "-C", &p.b(), "--format", "json"]);
    let touch = h["costly_to_touch"].as_array().unwrap();
    assert_eq!(touch[0]["path"], "src/common.h", "{h:#}");
    assert_eq!(touch[0]["includers"], 3);
    assert!(
        touch
            .iter()
            .any(|x| x["path"] == "src/only_b.h" && x["includers"] == 1)
    );
    // System headers are hidden by default.
    assert!(touch.iter().all(|x| x["project"] == true));
}

#[test]
fn full_report_markdown() {
    let Some(p) = Project::new("") else { return };
    p.touch("src/only_b.h");
    let md = buildwhy(&["-C", &p.b(), "--format", "md"]);
    assert!(md.starts_with("# buildwhy report"), "{md}");
    assert!(md.contains("## Why will it rebuild?"));
    assert!(
        md.contains(
            "1. Header `src/only_b.h` changed. 1 object file includes it, so it recompiles (target `core`)."
        ),
        "{md}"
    );
    assert!(md.contains("## Where did the last build's time go?"));
    assert!(md.contains("## Which headers cost the most?"));
    assert!(md.contains("## What to fix first"));
}

#[test]
fn full_build_report() {
    let Some(p) = Project::new("") else { return };
    let r = json(&["full", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["generator"], "ninja");
    assert_eq!(r["compiles_in_log"], 3, "{r:#}");
    let path: Vec<&str> = r["critical_path"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["target"].as_str().unwrap())
        .collect();
    assert_eq!(path.last(), Some(&"app"), "{r:#}");
    assert!(r["settings"]["compiler"]["id"].is_string(), "{r:#}");
}

#[test]
fn make_full_build_report_with_probe() {
    let Some(p) = Project::with_make() else { return };
    let r = json(&["full", "-C", &p.b(), "--probe", "--format", "json"]);
    assert_eq!(r["generator"], "make");
    let path: Vec<&str> = r["critical_path"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["target"].as_str().unwrap())
        .collect();
    // Make builds core before app starts.
    assert_eq!(path, ["core", "app"], "{r:#}");
    let files = r["probe"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3, "{r:#}");
    // The probe must not touch the build dir's dependency files.
    let text = buildwhy(&["why", "-C", &p.b()]);
    assert!(text.contains("up to date"), "{text}");
}

#[test]
fn html_report() {
    let Some(p) = Project::new("") else { return };
    p.touch("src/common.h");
    let out = p.build.join("report.html");
    buildwhy(&["html", "-C", &p.b(), "-o", out.to_str().unwrap()]);
    let html = fs::read_to_string(&out).unwrap();
    let start = html
        .find(r#"<script type="application/json" id="data">"#)
        .unwrap();
    let rest = &html[start..];
    let data: serde_json::Value =
        serde_json::from_str(&rest[rest.find('>').unwrap() + 1..rest.find("</script>").unwrap()]).unwrap();

    assert_eq!(data["rebuild"]["causes"][0]["subject"], "src/common.h");
    assert_eq!(data["timeline"].as_array().unwrap().len(), 5);
    let nodes = data["graph"]["nodes"].as_array().unwrap();
    let header = nodes.iter().find(|n| n["name"] == "src/common.h").unwrap();
    assert_eq!(header["kind"], "header");
    assert_eq!(header["rebuild"], true);
    assert!(nodes.iter().any(|n| n["kind"] == "target" && n["name"] == "core"));
}

#[test]
fn clang_time_trace() {
    if !have("clang++") {
        eprintln!("skipping: clang++ not installed");
        return;
    }
    let Some(p) = Project::new("-ftime-trace") else {
        return;
    };
    let h = json(&["headers", "-C", &p.b(), "--format", "json"]);
    assert_eq!(h["traces"], 3, "{h:#}");
    let parse = h["costly_to_parse"].as_array().unwrap();
    assert!(
        parse
            .iter()
            .any(|x| x["path"] == "src/common.h" && x["parse_tus"] == 3),
        "{h:#}"
    );
}

#[test]
fn explain_log_from_file_and_bad_dir() {
    let Some(p) = Project::new("") else { return };
    let log = Path::new(&p.b()).join("saved.txt");
    fs::write(
        &log,
        "[1/2] Building\nninja explain: command line changed for CMakeFiles/app.dir/src/main.cpp.o\n",
    )
    .unwrap();
    let r = json(&[
        "why",
        "-C",
        &p.b(),
        "--format",
        "json",
        "--explain-log",
        &log.to_string_lossy(),
    ]);
    assert_eq!(r["causes"][0]["kind"], "command_changed");

    let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["-C", "/nonexistent"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no build.ninja"));
}

#[test]
fn make_header_change_is_grouped_into_one_cause() {
    let Some(p) = Project::with_make() else { return };
    assert!(buildwhy(&["why", "-C", &p.b()]).contains("up to date"));

    p.touch("src/common.h");
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    let causes = r["causes"].as_array().unwrap();
    assert_eq!(causes.len(), 1, "{r:#}");
    assert_eq!(causes[0]["subject"], "src/common.h");
    assert_eq!(causes[0]["file_kind"], "header");
    assert_eq!(causes[0]["outputs"].as_array().unwrap().len(), 3);
    assert!(causes[0]["est_ms"].as_u64().unwrap() > 0, "{r:#}");
    let downstream = r["downstream"].as_array().unwrap();
    assert!(downstream.iter().any(|d| d == "libcore.a"), "{r:#}");
    assert!(downstream.iter().any(|d| d == "app"), "{r:#}");

    // Only what `make core` would build.
    let r = json(&["why", "core", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["total_steps"], 3, "{r:#}");
}

#[test]
fn make_option_change_and_missing_output() {
    let Some(p) = Project::with_make() else { return };
    // make 3.81 (macOS) compares whole seconds. If the new flags.make lands
    // in the same second as the objects, make won't rebuild them below.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    sh(Command::new("cmake").arg("-DDEMO_FLAG=ON").arg(&p.build));
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    let causes = r["causes"].as_array().unwrap();
    assert_eq!(causes.len(), 1, "{r:#}");
    assert_eq!(causes[0]["kind"], "command_changed");
    assert_eq!(causes[0]["targets"][0]["target"], "core");
    assert_eq!(causes[0]["outputs"].as_array().unwrap().len(), 2);

    p.build();
    fs::remove_file(p.build.join("CMakeFiles/app.dir/src/main.cpp.o")).unwrap();
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["causes"][0]["kind"], "output_missing", "{r:#}");

    p.build();
    p.touch("CMakeLists.txt");
    let r = json(&["why", "-C", &p.b(), "--format", "json"]);
    assert_eq!(r["cmake_rerun_because"], "CMakeLists.txt", "{r:#}");
}

#[test]
fn make_time_and_headers() {
    let Some(p) = Project::with_make() else { return };
    let t = json(&["time", "-C", &p.b(), "--format", "json"]);
    // Three compiles and the link of app. Archives aren't recorded.
    assert_eq!(t["steps"], 4, "{t:#}");
    assert!(
        t["slowest"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["output"] == "app")
    );

    let h = json(&["headers", "-C", &p.b(), "--format", "json"]);
    let touch = h["costly_to_touch"].as_array().unwrap();
    assert_eq!(touch[0]["path"], "src/common.h", "{h:#}");
    assert_eq!(touch[0]["includers"], 3);
    assert_eq!(h["has_timing"], true);

    // A second build adds a second run; `time` looks at the newest one.
    p.touch("src/only_b.h");
    p.build();
    let t = json(&["time", "-C", &p.b(), "--format", "json"]);
    assert_eq!(t["runs_in_log"], 2, "{t:#}");
    // b.cpp.o, and usually the link of app. Make 3.81 on macOS compares
    // whole seconds, so it can skip the relink in a fast test.
    let slowest = t["slowest"].as_array().unwrap();
    assert!(
        slowest
            .iter()
            .any(|s| s["output"] == "CMakeFiles/core.dir/src/b.cpp.o"),
        "{t:#}"
    );
    assert!(t["steps"].as_u64().unwrap() <= 2, "{t:#}");
}

#[test]
fn header_with_spaces_in_its_path() {
    for project in [Project::new(""), Project::with_make()] {
        let Some(p) = project else { continue };
        // make 3.81 (macOS) compares whole seconds; make sure the edited
        // a.cpp is newer than its object.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        fs::create_dir_all(p.src.join("src/my dir")).unwrap();
        fs::write(p.src.join("src/my dir/a b.h"), "#pragma once\n").unwrap();
        fs::write(
            p.src.join("src/a.cpp"),
            "#include \"common.h\"\n#include \"my dir/a b.h\"\nint a() { return common(); }\n",
        )
        .unwrap();
        p.build();
        p.touch("src/my dir/a b.h");

        let r = json(&["why", "-C", &p.b(), "--format", "json"]);
        let causes = r["causes"].as_array().unwrap();
        assert_eq!(causes.len(), 1, "{r:#}");
        assert_eq!(causes[0]["subject"], "src/my dir/a b.h");
        assert_eq!(causes[0]["outputs"][0], "CMakeFiles/core.dir/src/a.cpp.o");

        let h = json(&["headers", "-C", &p.b(), "--format", "json"]);
        let touch = h["costly_to_touch"].as_array().unwrap();
        assert!(touch.iter().any(|x| x["path"] == "src/my dir/a b.h"), "{h:#}");
    }
}

#[test]
fn record_passes_exit_code_through() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_buildwhy"))
            .arg("record")
            .args(args)
            .status()
            .unwrap()
            .code()
    };
    assert_eq!(run(&["sh", "-c", "exit 3"]), Some(3));
    assert_eq!(run(&["true", "-o", "x"]), Some(0));
    assert_eq!(run(&["/nonexistent/compiler"]), Some(127));
}

#[test]
fn preset_build_with_launcher_in_cache_variables() {
    // A Make project set up the way `cmake --preset` users do it: the build
    // dir and the launchers come from CMakePresets.json.
    let Some(p) = Project::with_make() else { return };
    let launcher = format!("{};record", env!("CARGO_BIN_EXE_buildwhy"));
    let presets = serde_json::json!({
        "version": 3,
        "configurePresets": [
            {
                "name": "base",
                "hidden": true,
                "generator": "Unix Makefiles",
                "binaryDir": "${sourceDir}/out/${presetName}",
                "cacheVariables": {
                    "CMAKE_CXX_COMPILER_LAUNCHER": launcher,
                    "CMAKE_CXX_LINKER_LAUNCHER": launcher
                }
            },
            { "name": "dev", "inherits": "base" }
        ],
        "buildPresets": [{ "name": "dev-build", "configurePreset": "dev" }]
    });
    fs::write(p.src.join("CMakePresets.json"), presets.to_string()).unwrap();
    sh(Command::new("cmake")
        .args(["--preset", "dev"])
        .current_dir(&p.src));
    sh(Command::new("cmake")
        .args(["--build", "--preset", "dev-build"])
        .current_dir(&p.src));

    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
            .args(args)
            .current_dir(&p.src)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let t = run(&["--preset", "dev", "time", "--format", "json"]);
    assert_eq!(t["steps"], 4, "{t:#}");

    p.touch("src/only_b.h");
    let r = run(&["--preset", "dev-build", "why", "--format", "json"]);
    assert_eq!(r["causes"][0]["subject"], "src/only_b.h", "{r:#}");
}

#[test]
fn errors_have_no_escape_sequences() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(
        tmp.path().join("CMakePresets.json"),
        r#"{"version": 3, "configurePresets": [{"name": "a", "inherits": "\u001b]0;title\u0007"}]}"#,
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["--preset", "a"])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("]0;title"), "{stderr}");
    assert!(!stderr.contains(['\x1b', '\x07']), "{stderr}");
}

#[cfg(unix)]
#[test]
fn log_that_never_ends_is_not_read() {
    let tmp = tempfile::tempdir().unwrap();
    fs::write(tmp.path().join("build.ninja"), "").unwrap();
    std::os::unix::fs::symlink("/dev/zero", tmp.path().join(".ninja_log")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["time", "-C"])
        .arg(tmp.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a regular file"));
}

#[test]
fn measure_builds_elsewhere_and_leaves_the_project_alone() {
    if !have("cmake") || !have("make") {
        eprintln!("skipping: cmake and make are required");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("proj");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(demo CXX)\n\
         add_library(core a.cpp)\nadd_executable(app main.cpp)\ntarget_link_libraries(app core)\n",
    )
    .unwrap();
    fs::write(src.join("a.cpp"), "int a() { return 1; }\n").unwrap();
    fs::write(src.join("main.cpp"), "int a();\nint main() { return a() - 1; }\n").unwrap();
    let presets = serde_json::json!({
        "version": 3,
        "configurePresets": [{
            "name": "dev",
            "generator": "Unix Makefiles",
            "binaryDir": "${sourceDir}/build/dev"
        }]
    });
    fs::write(src.join("CMakePresets.json"), presets.to_string()).unwrap();
    let out = tmp.path().join("measure");

    let measure = || {
        Command::new(env!("CARGO_BIN_EXE_buildwhy"))
            .args([
                "--preset", "dev", "measure", "--format", "json", "-j", "2", "--out",
            ])
            .arg(&out)
            .current_dir(&src)
            .output()
            .unwrap()
    };
    let run = measure();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["steps"], 3, "{report:#}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("rm -rf"));
    assert!(out.join("compile_commands.json").is_file());
    // Nothing new in the project.
    let mut names: Vec<_> = fs::read_dir(&src)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["CMakeLists.txt", "CMakePresets.json", "a.cpp", "main.cpp"]
    );

    // With --includes, JSON output is still one document.
    let both = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args([
            "--preset",
            "dev",
            "measure",
            "--format",
            "json",
            "-j",
            "2",
            "--includes",
            "--out",
        ])
        .arg(&out)
        .current_dir(&src)
        .output()
        .unwrap();
    assert!(both.status.success(), "{}", String::from_utf8_lossy(&both.stderr));
    let both: serde_json::Value = serde_json::from_slice(&both.stdout).unwrap();
    assert_eq!(both["full"]["steps"], 3, "{both:#}");
    assert_eq!(both["includes"]["files"], 2, "{both:#}");

    // A second run starts from scratch in the same place.
    assert!(measure().status.success());

    // A directory buildwhy didn't make is never emptied.
    fs::remove_file(out.join(".buildwhy-measure")).unwrap();
    let refused = measure();
    assert!(!refused.status.success());
    assert!(out.join("CMakeCache.txt").is_file());
}

#[test]
fn include_costs_with_gcc_clang_and_make() {
    let projects = [Project::new(""), Project::new("-O0"), Project::with_make()];
    for p in projects.into_iter().flatten() {
        let r = json(&["includes", "-C", &p.b(), "--format", "json", "--timed-files", "2"]);
        assert_eq!(r["files"], 3, "{r:#}");
        assert_eq!(r["failed"], 0, "{r:#}");
        assert!(r["total_bytes"].as_u64().unwrap() > r["source_bytes"].as_u64().unwrap());
        assert!(r["ms_per_mb"].as_f64().unwrap() > 0.0, "{r:#}");
        let lines = r["lines"].as_array().unwrap();
        // The <string> include in common.h comes in once per file.
        let string = lines
            .iter()
            .find(|l| l["file"] == "src/common.h")
            .expect("a line in common.h");
        assert_eq!(string["line"], 2, "{r:#}");
        assert_eq!(string["text"], "#include <string>");
        assert_eq!(string["files"], 3);
        // The same include in the three source files is one row.
        let common = lines
            .iter()
            .find(|l| l["text"] == "#include \"common.h\"")
            .expect("common.h from the sources");
        assert!(common["file"].is_null());
        assert_eq!(common["files"], 3);
        let headers = r["headers"].as_array().unwrap();
        assert_eq!(headers[0]["header"], "src/common.h", "{r:#}");
    }
}

#[test]
fn include_costs_need_compile_commands() {
    let Some(p) = Project::new("") else { return };
    fs::remove_file(p.build.join("compile_commands.json")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["includes", "-C", &p.b()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("CMAKE_EXPORT_COMPILE_COMMANDS"));
}

#[test]
fn duplicate_code_in_object_files() {
    let Some(p) = Project::with_make() else { return };
    if !have("nm") {
        return;
    }
    // main.cpp now calls the inline common() too, after a clean rebuild so
    // the log holds a full build.
    fs::write(
        p.src.join("src/main.cpp"),
        "#include \"common.h\"\nint a(); int b();\nint main() { return a() + b() + common(); }\n",
    )
    .unwrap();
    sh(Command::new("make").arg("-C").arg(&p.build).arg("clean"));
    fs::remove_file(p.build.join(".buildwhy_log")).unwrap();
    p.build();
    let r = json(&[
        "duplicates",
        "-C",
        &p.b(),
        "--format",
        "json",
        "--timed-files",
        "1",
    ]);
    // Only ELF object files are read; macOS builds Mach-O.
    if !cfg!(target_os = "linux") {
        assert_eq!(r["objects"], 0, "{r:#}");
        assert!(r["notes"][0].as_str().unwrap().contains("ELF"), "{r:#}");
        return;
    }
    assert_eq!(r["objects"], 3, "{r:#}");
    assert_eq!(r["failed"], 0, "{r:#}");
    // common() is inline and not inlined at -O0, so a.cpp and main.cpp
    // both compile it.
    let groups = r["groups"].as_array().unwrap();
    let common = groups
        .iter()
        .find(|g| g["name"] == "common")
        .expect("common() copied");
    assert_eq!(common["kind"], "inline", "{r:#}");
    assert_eq!(common["objects"], 2, "{r:#}");
    assert!(common["duplicate_bytes"].as_u64().unwrap() > 0);
    // The build log holds a full build, so there is a wall time.
    assert!(r["replay_jobs"].as_u64().is_some(), "{r:#}");
}

#[test]
fn include_lines_get_git_blame_and_owners() {
    let Some(p) = Project::new("") else { return };
    if !have("git") {
        return;
    }
    let git = |args: &[&str]| {
        sh(Command::new("git")
            .arg("-C")
            .arg(&p.src)
            .args(["-c", "user.name=Ann Example", "-c", "user.email=ann@example.com"])
            .args(args));
    };
    fs::write(p.src.join("CODEOWNERS"), "* @everyone\n/src/common.h @core\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "CMakeLists.txt", "CODEOWNERS", "src"]);
    git(&["commit", "-q", "-m", "First"]);
    let r = json(&["includes", "-C", &p.b(), "--format", "json", "--timed-files", "1"]);
    assert_eq!(r["has_owners"], true, "{r:#}");
    let lines = r["lines"].as_array().unwrap();
    let string = lines
        .iter()
        .find(|l| l["file"] == "src/common.h")
        .expect("a line in common.h");
    assert_eq!(string["added"]["author"], "Ann Example", "{r:#}");
    assert_eq!(string["added"]["summary"], "First");
    assert_eq!(string["owners"], serde_json::json!(["@core"]));
    let common = lines
        .iter()
        .find(|l| l["text"] == "#include \"common.h\"")
        .expect("common.h from the sources");
    assert_eq!(common["owners"], serde_json::json!(["@everyone"]), "{r:#}");
}

#[cfg(unix)]
#[test]
fn measure_next_to_the_preset_build_dir_and_keeps_its_wrapper() {
    // Like a build that runs its compiler in a container through a
    // launcher script: the script must still run, and the measuring build
    // goes where the usual one goes (the container only sees that tree).
    use std::os::unix::fs::PermissionsExt;
    if !have("cmake") || !have("make") {
        eprintln!("skipping: cmake and make are required");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("proj");
    fs::create_dir_all(src.join("tools")).unwrap();
    fs::write(
        src.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(demo CXX)\nadd_executable(app main.cpp)\n",
    )
    .unwrap();
    fs::write(src.join("main.cpp"), "int main() { return 0; }\n").unwrap();
    let wrapper = src.join("tools/wrap.sh");
    let seen = tmp.path().join("wrapped");
    fs::write(
        &wrapper,
        format!("#!/bin/sh\necho \"$PWD\" >> '{}'\nexec \"$@\"\n", seen.display()),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let presets = serde_json::json!({
        "version": 3,
        "configurePresets": [{
            "name": "dev",
            "generator": "Unix Makefiles",
            "binaryDir": "${sourceDir}/build/dev",
            "cacheVariables": { "CMAKE_CXX_COMPILER_LAUNCHER": "${sourceDir}/tools/wrap.sh" }
        }]
    });
    fs::write(src.join("CMakePresets.json"), presets.to_string()).unwrap();

    let run = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["--preset", "dev", "measure", "--format", "json", "-j", "2"])
        .current_dir(&src)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["steps"], 2, "{report:#}");
    let out = fs::canonicalize(&src).unwrap().join("build/dev-buildwhy");
    assert!(out.join(".buildwhy_log").is_file());
    assert!(!src.join("build/dev").exists());
    let wrapped = fs::read_to_string(&seen).unwrap();
    assert!(wrapped.contains("dev-buildwhy"), "{wrapped}");
}

#[test]
fn measure_reports_what_was_built_when_the_build_fails() {
    if !have("cmake") || !have("make") {
        eprintln!("skipping: cmake and make are required");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("proj");
    fs::create_dir_all(&src).unwrap();
    fs::write(
        src.join("CMakeLists.txt"),
        "cmake_minimum_required(VERSION 3.16)\nproject(demo CXX)\n\
         add_executable(good good.cpp)\nadd_executable(bad bad.cpp)\n",
    )
    .unwrap();
    fs::write(src.join("good.cpp"), "int main() { return 0; }\n").unwrap();
    fs::write(src.join("bad.cpp"), "int main() { return nope; }\n").unwrap();
    let out = tmp.path().join("measure");
    let run = Command::new(env!("CARGO_BIN_EXE_buildwhy"))
        .args(["measure", "--format", "json", "-j", "1", "--html", "--out"])
        .arg(&out)
        .args(["--", "-G", "Unix Makefiles"])
        .current_dir(&src)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success(), "{stderr}");
    assert!(stderr.contains("covers only the steps that finished"), "{stderr}");
    // `good` was still built and timed, and the page was written.
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["steps"], 2, "{report:#}");
    let note = report["notes"][0].as_str().unwrap();
    assert!(note.starts_with("The build failed"), "{note}");
    let page = fs::read_to_string(out.join("buildwhy-report.html")).unwrap();
    assert!(page.contains("The build failed"));
}
