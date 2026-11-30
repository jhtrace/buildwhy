//! Running ninja.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `dir` itself if it has a build.ninja, otherwise `dir/build`.
pub fn find_build_dir(dir: &Path) -> Result<PathBuf, String> {
    for candidate in [dir.to_path_buf(), dir.join("build")] {
        if candidate.join("build.ninja").is_file() {
            return std::fs::canonicalize(&candidate).map_err(|e| format!("{}: {e}", candidate.display()));
        }
    }
    Err(format!(
        "no build.ninja in {}. Point -C at a build directory configured with `cmake -G Ninja`.",
        dir.display()
    ))
}

/// Dry run with `-d explain`. Builds nothing and doesn't touch .ninja_log.
/// Returns ninja's combined output.
pub fn explain(ninja: &str, build_dir: &Path, targets: &[String]) -> Result<String, String> {
    let mut cmd = Command::new(ninja);
    cmd.arg("-C").arg(build_dir).args(["-n", "-d", "explain"]);
    // `--` so a target name starting with `-` can't be read as an option.
    cmd.arg("--").args(targets);
    let output = cmd.output().map_err(|e| cannot_run(ninja, e))?;
    // A dry run can fail (for example on a missing input) and still print
    // useful explain lines, so the exit status is ignored here.
    let mut text = String::from_utf8_lossy(&output.stderr).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&output.stdout));
    Ok(text)
}

/// `ninja -t deps`: the header dependencies stored in .ninja_deps.
pub fn deps(ninja: &str, build_dir: &Path) -> Result<String, String> {
    let output = Command::new(ninja)
        .arg("-C")
        .arg(build_dir)
        .args(["-t", "deps"])
        .output()
        .map_err(|e| cannot_run(ninja, e))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("`ninja -t deps` failed: {}", stderr.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn cannot_run(ninja: &str, err: std::io::Error) -> String {
    format!("couldn't run `{ninja}`: {err}. Install ninja or pass --ninja <path>.")
}
