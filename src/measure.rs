//! `buildwhy measure`: a clean build with build times recorded, without
//! changing anything in the project.
//!
//! It configures a separate build directory with the same settings (the
//! preset, if one is given), adds `buildwhy record` as the compiler and
//! linker launcher and turns on compile_commands.json, all as `-D` options
//! on the command line, then builds it from scratch. The project's source
//! tree, its presets and its usual build directory stay as they are.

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
    /// Build directory. A default under the user's cache dir if None.
    pub out: Option<&'a Path>,
    pub jobs: usize,
    /// More arguments for the configure step.
    pub cmake_args: &'a [String],
}

/// Configure and build. Returns the build directory.
pub fn run(o: &Options) -> Result<PathBuf, String> {
    let source = std::fs::canonicalize(o.source).map_err(|e| format!("{}: {e}", o.source.display()))?;
    if !source.join("CMakeLists.txt").is_file() {
        return Err(format!(
            "no CMakeLists.txt in {}. Run this from the project's source directory or pass --source.",
            source.display()
        ));
    }
    let out = match o.out {
        Some(out) => std::path::absolute(out).map_err(|e| e.to_string())?,
        None => default_dir(&source)?,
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
    configure.args(configure_args(exe));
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
    // CMake applies a preset's environment only while configuring; tools
    // and custom commands that run during the build need it too.
    if let Some(name) = o.preset {
        for (key, value) in presets::environment_vars(&source, name)? {
            match value {
                Some(value) => build.env(key, value),
                None => build.env_remove(key),
            };
        }
    }
    run_step(&mut build, "cmake --build")?;
    eprintln!("buildwhy: the build took {:.1} s", start.elapsed().as_secs_f64());
    Ok(out)
}

/// The `-D` options that make the build record its times and write
/// compile_commands.json. They replace a launcher the preset sets (like
/// ccache), which is what a first build should look like anyway.
fn configure_args(exe: &str) -> Vec<String> {
    let mut args = vec!["-DCMAKE_EXPORT_COMPILE_COMMANDS=ON".to_string()];
    for lang in ["C", "CXX"] {
        for kind in ["COMPILER", "LINKER"] {
            args.push(format!("-DCMAKE_{lang}_{kind}_LAUNCHER={exe};record"));
        }
    }
    args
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

/// `~/.cache/buildwhy/<source dir name>` (or the platform's equivalent).
fn default_dir(source: &Path) -> Result<PathBuf, String> {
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
    fn launcher_options() {
        let args = configure_args("/opt/bin/buildwhy");
        assert_eq!(args.len(), 5);
        assert!(args.contains(&"-DCMAKE_CXX_COMPILER_LAUNCHER=/opt/bin/buildwhy;record".to_string()));
        assert!(args.contains(&"-DCMAKE_C_LINKER_LAUNCHER=/opt/bin/buildwhy;record".to_string()));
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
