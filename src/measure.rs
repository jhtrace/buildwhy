//! `buildwhy measure`: a clean build with build times recorded, without
//! changing anything in the project.
//!
//! It configures a separate build directory with the same settings (the
//! preset, if one is given), adds `buildwhy record` as the compiler and
//! linker launcher and turns on compile_commands.json, all as `-D` options
//! on the command line, then builds it from scratch. The project's source
//! tree, its presets and its usual build directory stay as they are.
//!
//! With a preset, the build directory goes next to the preset's own
//! (`build/dev` -> `build/dev-buildwhy`). Builds that run their compilers
//! in a container usually mount only the source tree, so a directory
//! elsewhere wouldn't be visible inside it.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::presets;

/// Marks a directory as made by `buildwhy measure`, so that a later run
/// may empty it. Nothing else is ever deleted.
const MARKER: &str = ".buildwhy-measure";

pub struct Options<'a> {
    pub source: &'a Path,
    pub preset: Option<&'a str>,
    /// Build directory. A default next to the preset's, or under the
    /// user's cache dir, if None.
    pub out: Option<&'a Path>,
    pub jobs: usize,
    /// More arguments for the configure step.
    pub cmake_args: &'a [String],
}

/// What `run` built.
pub struct Measured {
    pub dir: PathBuf,
    /// Why the build failed, if it did. What was built before that is
    /// still in the log, so a report can be made from it.
    pub build_error: Option<String>,
}

/// Configure and build. An error if the build couldn't be set up; a build
/// that fails part way still returns its directory.
pub fn run(o: &Options) -> Result<Measured, String> {
    let source = std::fs::canonicalize(o.source).map_err(|e| format!("{}: {e}", o.source.display()))?;
    if !source.join("CMakeLists.txt").is_file() {
        return Err(format!(
            "no CMakeLists.txt in {}. Run this from the project's source directory or pass --source.",
            source.display()
        ));
    }
    let out = match o.out {
        Some(out) => std::path::absolute(out).map_err(|e| e.to_string())?,
        None => default_dir(&source, o.preset)?,
    };
    // `absolute` keeps `..`, so compare the real path when there is one.
    let real_out = std::fs::canonicalize(&out).unwrap_or_else(|_| out.clone());
    if source.starts_with(&real_out) {
        return Err(format!(
            "{} contains the source directory; pick another --out.",
            out.display()
        ));
    }
    prepare(&out)?;

    let exe = std::env::current_exe().map_err(|e| format!("can't find buildwhy itself: {e}"))?;
    let exe = exe.to_str().ok_or("buildwhy's own path isn't valid UTF-8")?;
    if exe.contains(';') {
        // CMake would split the launcher at the `;`.
        return Err(format!(
            "buildwhy's path has a `;` in it ({exe}); move it somewhere else."
        ));
    }

    eprintln!("buildwhy: configuring {}", out.display());
    let mut configure = Command::new("cmake");
    configure.current_dir(&source);
    match o.preset {
        // One argument, so a name can't be read as another option.
        Some(name) => configure.arg(format!("--preset={name}")),
        None => configure.arg("-S").arg(&source),
    };
    configure.arg("-B").arg(&out);
    let env = match o.preset {
        Some(name) => presets::environment_vars(&source, name)?,
        None => Vec::new(),
    };
    let mut args = vec!["-DCMAKE_EXPORT_COMPILE_COMMANDS=ON".to_string()];
    for var in LAUNCHERS {
        let theirs = launcher_in_use(&source, o.preset, &env, var)?;
        let launcher = chain(exe, theirs.as_deref());
        if let Some(theirs) = &theirs
            && !launcher.ends_with(theirs.as_str())
        {
            // A compiler cache or a second recorder was dropped.
            eprintln!(
                "buildwhy: {var} is {launcher} here, not {theirs}, so every file is compiled and logged once"
            );
        }
        args.push(format!("-D{var}={launcher}"));
    }
    configure.args(args);
    configure.args(o.cmake_args);
    run_step(&mut configure, "cmake (configure)")?;

    eprintln!("buildwhy: building from scratch with {} jobs", o.jobs);
    let start = Instant::now();
    let mut build = Command::new("cmake");
    build
        .arg("--build")
        .arg(&out)
        .arg("--parallel")
        .arg(o.jobs.max(1).to_string());
    // Keep going past a failed step, so that one broken target late in the
    // build doesn't cut the measurement short.
    let generator = crate::build_dir::cache_value(&out, "CMAKE_GENERATOR").unwrap_or_default();
    if generator.contains("Ninja") {
        build.args(["--", "-k", "0"]);
    } else if generator.contains("Makefiles") {
        build.args(["--", "-k"]);
    }
    // CMake applies a preset's environment only while configuring; tools
    // and custom commands that run during the build need it too.
    for (key, value) in &env {
        match value {
            Some(value) => build.env(key, value),
            None => build.env_remove(key),
        };
    }
    let build_error = run_step(&mut build, "cmake --build").err().map(|e| {
        // A build that runs its compilers in a container (`docker exec`)
        // fails with "chdir to cwd ... no such file or directory" when the
        // container can't see the build directory.
        format!(
            "{e} If the compiler was \"Killed\", it ran out of memory: try fewer jobs, \
             like -j {}. If the build runs its compilers in a container, it may not see {}: \
             pass --out with a directory the container sees, like one next to your usual \
             build directory.",
            (o.jobs / 2).max(1),
            out.display()
        )
    });
    let verb = if build_error.is_some() {
        "failed after"
    } else {
        "took"
    };
    eprintln!(
        "buildwhy: the build {verb} {:.1} s",
        start.elapsed().as_secs_f64()
    );
    Ok(Measured {
        dir: out,
        build_error,
    })
}

/// Memory to allow for each compile job. Big C++ files can take more
/// than this with GCC, but most take less.
const MEMORY_PER_JOB: u64 = 2 << 30;

/// How many jobs to build with when `-j` isn't given: one per core, but no
/// more than the free memory allows, so the compiler isn't killed for
/// running out of it.
pub fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    match available_memory() {
        Some(bytes) => cores.min((bytes / MEMORY_PER_JOB) as usize).max(1),
        None => cores,
    }
}

/// `MemAvailable` from /proc/meminfo, in bytes. None elsewhere.
fn available_memory() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// The cache variables `buildwhy record` goes into.
const LAUNCHERS: [&str; 4] = [
    "CMAKE_C_COMPILER_LAUNCHER",
    "CMAKE_CXX_COMPILER_LAUNCHER",
    "CMAKE_C_LINKER_LAUNCHER",
    "CMAKE_CXX_LINKER_LAUNCHER",
];

/// The launcher the project's own build would use for `var`: from the
/// preset's cacheVariables, else from the environment (the preset's, then
/// the real one), which CMake also reads.
fn launcher_in_use(
    source: &Path,
    preset: Option<&str>,
    env: &[(String, Option<String>)],
    var: &str,
) -> Result<Option<String>, String> {
    if let Some(name) = preset
        && let Some(value) = presets::cache_variable(source, name, var)?
    {
        return Ok(Some(value).filter(|v| !v.is_empty()));
    }
    let value = match env.iter().find(|(key, _)| key == var) {
        Some((_, value)) => value.clone(),
        None => std::env::var(var).ok(),
    };
    Ok(value.filter(|v| !v.is_empty()))
}

/// `buildwhy record` followed by the launcher the build already has, so
/// that a wrapper (one that runs the compiler in a container, say) still
/// runs. A `buildwhy record` already in front is dropped, or every step
/// would be logged twice, and so is a compiler cache: a first build
/// compiles everything.
fn chain(exe: &str, theirs: Option<&str>) -> String {
    let mine = format!("{exe};record");
    let mut rest: Vec<&str> = theirs.map(|t| t.split(';').collect()).unwrap_or_default();
    loop {
        let name = |i: usize| {
            rest.get(i)
                .and_then(|p| Path::new(p).file_stem())
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        if name(0) == "buildwhy" && rest.get(1) == Some(&"record") {
            rest.drain(..2);
        } else if matches!(name(0).as_str(), "ccache" | "sccache" | "buildcache") {
            rest.remove(0);
        } else {
            break;
        }
    }
    if rest.is_empty() {
        mine
    } else {
        format!("{mine};{}", rest.join(";"))
    }
}

fn run_step(cmd: &mut Command, name: &str) -> Result<(), String> {
    // CMake's output goes to stderr, so that stdout holds only the report.
    let status = cmd
        .stdout(std::io::stderr())
        .status()
        .map_err(|e| format!("couldn't run cmake: {e}. Is it installed and on PATH?"))?;
    if !status.success() {
        return Err(format!("{name} failed ({status})."));
    }
    Ok(())
}

/// Next to the preset's build directory (`<binaryDir>-buildwhy`), or
/// `~/.cache/buildwhy/<source dir name>` (or the platform's equivalent)
/// without a preset or when the preset has no binaryDir.
fn default_dir(source: &Path, preset: Option<&str>) -> Result<PathBuf, String> {
    if let Some(name) = preset
        && let Ok(theirs) = presets::binary_dir(source, name)
        && let (Some(parent), Some(dir_name)) = (theirs.parent(), theirs.file_name())
    {
        return Ok(parent.join(format!("{}-buildwhy", dir_name.to_string_lossy())));
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or("no home directory to put the build in; pass --out")?;
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_string());
    Ok(cache.join("buildwhy").join(format!("measure-{name}")))
}

/// Make `out` an empty directory: create it, or empty it if an earlier run
/// made it. Anything else is left alone.
fn prepare(out: &Path) -> Result<(), String> {
    let shown = out.display();
    match std::fs::symlink_metadata(out) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{shown}: {e}")),
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(format!(
                "{shown} exists and isn't a directory; pick another --out."
            ));
        }
        Ok(_) if out.join(MARKER).is_file() => {
            std::fs::remove_dir_all(out).map_err(|e| format!("couldn't empty {shown}: {e}"))?;
        }
        Ok(_) => {
            let empty = std::fs::read_dir(out)
                .map_err(|e| format!("{shown}: {e}"))?
                .next()
                .is_none();
            if !empty {
                return Err(format!(
                    "{shown} already has files that buildwhy didn't put there; pick another --out."
                ));
            }
        }
    }
    std::fs::create_dir_all(out).map_err(|e| format!("{shown}: {e}"))?;
    std::fs::write(out.join(MARKER), "Made by `buildwhy measure`. Safe to delete.\n")
        .map_err(|e| format!("{shown}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_wrappers_and_drops_compiler_caches() {
        let exe = "/opt/bin/buildwhy";
        assert_eq!(chain(exe, None), "/opt/bin/buildwhy;record");
        assert_eq!(
            chain(exe, Some("/src/tools/in-docker.sh;--quiet")),
            "/opt/bin/buildwhy;record;/src/tools/in-docker.sh;--quiet"
        );
        assert_eq!(chain(exe, Some("/usr/bin/ccache")), "/opt/bin/buildwhy;record");
        assert_eq!(chain(exe, Some("sccache.exe")), "/opt/bin/buildwhy;record");
        // Already set up for buildwhy: not logged twice.
        assert_eq!(
            chain(exe, Some("buildwhy;record;ccache")),
            "/opt/bin/buildwhy;record"
        );
        assert_eq!(
            chain(exe, Some("/usr/bin/buildwhy;record;wrap.sh")),
            "/opt/bin/buildwhy;record;wrap.sh"
        );
    }

    #[test]
    fn launcher_from_preset_then_environment() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("CMakePresets.json"),
            r#"{"version": 3, "configurePresets": [{"name": "dev",
                "binaryDir": "${sourceDir}/build/dev",
                "cacheVariables": {"CMAKE_CXX_COMPILER_LAUNCHER": "wrap"}}]}"#,
        )
        .unwrap();
        let env = vec![("CMAKE_C_COMPILER_LAUNCHER".to_string(), Some("cwrap".to_string()))];
        let get = |var| launcher_in_use(tmp.path(), Some("dev"), &env, var).unwrap();
        assert_eq!(get("CMAKE_CXX_COMPILER_LAUNCHER").as_deref(), Some("wrap"));
        assert_eq!(get("CMAKE_C_COMPILER_LAUNCHER").as_deref(), Some("cwrap"));

        let source = std::fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(
            default_dir(&source, Some("dev")).unwrap(),
            source.join("build/dev-buildwhy")
        );
    }

    #[test]
    fn only_empties_its_own_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("b");
        prepare(&out).unwrap();
        std::fs::write(out.join("old.o"), "").unwrap();
        // Made by us: emptied.
        prepare(&out).unwrap();
        assert!(!out.join("old.o").exists());
        assert!(out.join(MARKER).is_file());

        // Someone else's directory with files in it: left alone.
        let theirs = tmp.path().join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("keep.txt"), "").unwrap();
        assert!(prepare(&theirs).unwrap_err().contains("didn't put there"));
        assert!(theirs.join("keep.txt").exists());

        // An empty one is fine.
        let empty = tmp.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        prepare(&empty).unwrap();

        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&out, &link).unwrap();
            assert!(prepare(&link).unwrap_err().contains("isn't a directory"));
        }
    }
}
