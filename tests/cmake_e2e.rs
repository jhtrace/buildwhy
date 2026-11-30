//! End-to-end tests against a real CMake + Ninja build.
//! Skipped (with a message) when cmake or ninja is not installed.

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
}

impl Project {
    fn new(extra_flags: &str) -> Option<Project> {
        if !have("cmake") || !have("ninja") {
            eprintln!("skipping: cmake and ninja are required");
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
        c.args(["-G", "Ninja", "-S"]).arg(&src).arg("-B").arg(&build);
        if !extra_flags.is_empty() {
            c.arg(format!("-DCMAKE_CXX_FLAGS={extra_flags}"));
            c.env("CXX", "clang++");
        }
        sh(&mut c);
        let p = Project {
            _tmp: tmp,
            src,
            build,
        };
        p.ninja();
        Some(p)
    }

    fn ninja(&self) {
        sh(Command::new("ninja").arg("-C").arg(&self.build));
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

    p.ninja();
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
            "1. Header `src/only_b.h` changed. 1 object file includes it, so it recompiles (target core)."
        ),
        "{md}"
    );
    assert!(md.contains("## Where did the last build's time go?"));
    assert!(md.contains("## Which headers cost the most?"));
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
