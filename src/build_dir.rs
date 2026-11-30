//! Finding the build directory and telling which CMake generator made it.

use std::path::{Path, PathBuf};

use crate::paths;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generator {
    Ninja,
    /// GNU make with CMake's "Unix Makefiles" (or MinGW/MSYS Makefiles).
    Make,
}

#[derive(Debug, Clone)]
pub struct BuildDir {
    pub path: PathBuf,
    pub generator: Generator,
    /// The project's source directory, from CMakeCache.txt.
    pub source_dir: Option<PathBuf>,
}

/// `dir` itself if it is a build directory, otherwise `dir/build`.
pub fn find(dir: &Path) -> Result<BuildDir, String> {
    for candidate in [dir.to_path_buf(), dir.join("build")] {
        if let Some(generator) = detect(&candidate)? {
            let path =
                std::fs::canonicalize(&candidate).map_err(|e| format!("{}: {e}", candidate.display()))?;
            let source_dir = cache_value(&path, "CMAKE_HOME_DIRECTORY").map(|v| paths::clean(Path::new(&v)));
            return Ok(BuildDir {
                path,
                generator,
                source_dir,
            });
        }
    }
    Err(format!(
        "no build.ninja or Makefile in {}. Point -C at a CMake build directory \
         (configured with `-G Ninja` or `-G \"Unix Makefiles\"`).",
        dir.display()
    ))
}

/// The generator used for `dir`, or None if it isn't a build directory.
fn detect(dir: &Path) -> Result<Option<Generator>, String> {
    let has_ninja = dir.join("build.ninja").is_file();
    let has_make = dir.join("Makefile").is_file() && dir.join("CMakeFiles/Makefile2").is_file();
    match cache_value(dir, "CMAKE_GENERATOR") {
        Some(name) if name.starts_with("Ninja") && has_ninja => Ok(Some(Generator::Ninja)),
        Some(name) if name.ends_with("Makefiles") && has_make => Ok(Some(Generator::Make)),
        Some(name)
            if !has_ninja && !has_make && !name.starts_with("Ninja") && !name.ends_with("Makefiles") =>
        {
            Err(format!(
                "{} was configured with the \"{name}\" generator. buildwhy supports Ninja and Unix Makefiles.",
                dir.display()
            ))
        }
        // No CMakeCache.txt: a plain ninja project still works.
        _ if has_ninja => Ok(Some(Generator::Ninja)),
        _ => Ok(None),
    }
}

/// A value from CMakeCache.txt, for example `CMAKE_GENERATOR`.
pub fn cache_value(build_dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(build_dir.join("CMakeCache.txt")).ok()?;
    text.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        let name = name.split(':').next()?;
        (name == key).then(|| value.trim().to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn detects_generator_from_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write(
            dir,
            "CMakeCache.txt",
            "CMAKE_GENERATOR:INTERNAL=Unix Makefiles\nCMAKE_HOME_DIRECTORY:INTERNAL=/src/p\n",
        );
        write(dir, "Makefile", "");
        write(dir, "CMakeFiles/Makefile2", "");
        let found = find(dir).unwrap();
        assert_eq!(found.generator, Generator::Make);
        assert_eq!(found.source_dir, Some(PathBuf::from("/src/p")));

        write(dir, "CMakeCache.txt", "CMAKE_GENERATOR:INTERNAL=Ninja\n");
        write(dir, "build.ninja", "");
        assert_eq!(find(dir).unwrap().generator, Generator::Ninja);
    }

    #[test]
    fn looks_in_build_subdir_and_rejects_others() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "build/build.ninja", "");
        assert_eq!(find(tmp.path()).unwrap().generator, Generator::Ninja);

        let other = tempfile::tempdir().unwrap();
        write(other.path(), "CMakeCache.txt", "CMAKE_GENERATOR:INTERNAL=Xcode\n");
        assert!(find(other.path()).unwrap_err().contains("Xcode"));
        assert!(
            find(Path::new("/nonexistent"))
                .unwrap_err()
                .contains("no build.ninja or Makefile")
        );
    }
}
