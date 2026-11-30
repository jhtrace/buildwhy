//! Path helpers: lexical normalisation and classification of build outputs.

use std::path::{Component, Path, PathBuf};

/// Lexically normalise a path (resolve `.` and `..` without touching the filesystem).
pub fn clean(path: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(comp),
            },
            c => out.push(c),
        }
    }
    let mut p = PathBuf::new();
    for c in out {
        p.push(c.as_os_str());
    }
    if p.as_os_str().is_empty() {
        p.push(".");
    }
    p
}

/// Resolve `p` (absolute or relative to `base`) and normalise it.
pub fn resolve(base: &Path, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        clean(path)
    } else {
        clean(&base.join(path))
    }
}

/// Context used to show paths relative to the project and to tell project
/// files apart from system/third-party files.
#[derive(Debug, Clone)]
pub struct PathCtx {
    pub build_dir: PathBuf,
    pub source_dir: Option<PathBuf>,
}

impl PathCtx {
    pub fn new(build_dir: PathBuf, source_dir: Option<PathBuf>) -> Self {
        PathCtx {
            build_dir,
            source_dir,
        }
    }

    /// Absolute, normalised version of a path as ninja printed it.
    pub fn abs(&self, p: &str) -> PathBuf {
        resolve(&self.build_dir, p)
    }

    /// Short form for output: relative to the source dir, `<build>/...` for
    /// files in the build dir, absolute otherwise. Backticks are replaced so
    /// a file name can't break out of Markdown code spans.
    pub fn display(&self, p: &str) -> String {
        self.display_raw(p).replace('`', "'")
    }

    fn display_raw(&self, p: &str) -> String {
        let abs = self.abs(p);
        // Build dir first: it is often nested inside the source dir.
        if let Ok(rel) = abs.strip_prefix(&self.build_dir) {
            return format!("<build>/{}", rel.display());
        }
        if let Some(src) = &self.source_dir
            && let Ok(rel) = abs.strip_prefix(src)
        {
            return rel.display().to_string();
        }
        abs.display().to_string()
    }

    /// Whether a file belongs to the project (source tree or build tree).
    pub fn is_project(&self, p: &str) -> bool {
        let abs = self.abs(p);
        if abs.starts_with(&self.build_dir) {
            return true;
        }
        match &self.source_dir {
            Some(src) => abs.starts_with(src),
            // Without a known source dir fall back to "not a system prefix".
            None => !is_system_prefix(&abs),
        }
    }
}

fn is_system_prefix(p: &Path) -> bool {
    const PREFIXES: &[&str] = &[
        "/usr/",
        "/opt/",
        "/Library/",
        "/Applications/",
        "/System/",
        "/nix/store/",
    ];
    let s = p.to_string_lossy();
    PREFIXES.iter().any(|pre| s.starts_with(pre)) || s.contains("Program Files")
}

/// Read `CMAKE_HOME_DIRECTORY` from `CMakeCache.txt` in the build dir.
pub fn cmake_source_dir(build_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(build_dir.join("CMakeCache.txt")).ok()?;
    text.lines().find_map(|l| {
        l.strip_prefix("CMAKE_HOME_DIRECTORY:INTERNAL=")
            .map(|v| clean(Path::new(v.trim())))
    })
}

/// What kind of step produced an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StepKind {
    Compile,
    Link,
    Other,
}

impl StepKind {
    pub fn label(self) -> &'static str {
        match self {
            StepKind::Compile => "compile",
            StepKind::Link => "link/archive",
            StepKind::Other => "other",
        }
    }
}

fn ext(p: &str) -> String {
    Path::new(p)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Guess the kind of step from its output's name.
pub fn step_kind(output: &str) -> StepKind {
    let name = file_name(output);
    if name == "build.ninja" || name.starts_with("cmake_") {
        return StepKind::Other;
    }
    match ext(output).as_str() {
        "o" | "obj" | "pch" | "gch" => StepKind::Compile,
        "a" | "lib" | "so" | "dylib" | "dll" | "exe" => StepKind::Link,
        _ if name.contains(".so.") => StepKind::Link, // libfoo.so.1.2
        "" => StepKind::Link,                         // most likely an executable
        _ => StepKind::Other,
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The CMake target an output belongs to: `CMakeFiles/<target>.dir/...`,
/// otherwise the output's file name (libraries/executables).
pub fn cmake_target(output: &str) -> String {
    let norm = output.replace('\\', "/");
    if let Some(idx) = norm.find("CMakeFiles/") {
        let rest = &norm[idx + "CMakeFiles/".len()..];
        if let Some(end) = rest.find(".dir/") {
            return rest[..end].to_string();
        }
    }
    Path::new(&norm)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or(norm)
}

const SOURCE_EXTS: &[&str] = &[
    "c", "cc", "cpp", "cxx", "c++", "cp", "m", "mm", "cu", "s", "asm", "ixx", "cppm",
];

pub fn is_source_file(p: &str) -> bool {
    SOURCE_EXTS.contains(&ext(p).as_str())
}

/// Headers include extension-less standard library headers like `<vector>`.
pub fn is_header(p: &str) -> bool {
    matches!(
        ext(p).as_str(),
        "h" | "hh" | "hpp" | "hxx" | "h++" | "inl" | "ipp" | "tcc" | "tpp" | "inc" | "def" | ""
    )
}

pub fn is_cmake_file(p: &str) -> bool {
    let name = file_name(p);
    name == "CMakeLists.txt" || name.ends_with(".cmake") || name == "CMakeCache.txt"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_resolves_dots() {
        assert_eq!(clean(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(
            clean(Path::new("/usr/bin/../lib/x.h")),
            PathBuf::from("/usr/lib/x.h")
        );
        assert_eq!(clean(Path::new("/..")), PathBuf::from("/"));
    }

    #[test]
    fn target_from_object_path() {
        assert_eq!(cmake_target("CMakeFiles/core.dir/src/a.cpp.o"), "core");
        assert_eq!(cmake_target("lib/CMakeFiles/foo_bar.dir/x/y.cc.o"), "foo_bar");
        assert_eq!(cmake_target("bin/app"), "app");
    }

    #[test]
    fn kinds() {
        assert_eq!(step_kind("CMakeFiles/core.dir/src/a.cpp.o"), StepKind::Compile);
        assert_eq!(step_kind("libcore.a"), StepKind::Link);
        assert_eq!(step_kind("libcore.so.1.2"), StepKind::Link);
        assert_eq!(step_kind("app"), StepKind::Link);
        assert_eq!(step_kind("build.ninja"), StepKind::Other);
        assert_eq!(step_kind("gen/version.h"), StepKind::Other);
    }

    #[test]
    fn display_relative() {
        let ctx = PathCtx::new("/src/proj/build".into(), Some("/src/proj".into()));
        assert_eq!(ctx.display("/src/proj/include/a.h"), "include/a.h");
        assert_eq!(ctx.display("gen/v.h"), "<build>/gen/v.h");
        assert_eq!(ctx.display("../src/x.cpp"), "src/x.cpp");
        assert_eq!(ctx.display("/usr/include/stdio.h"), "/usr/include/stdio.h");
        assert_eq!(ctx.display("/src/proj/we`ird.h"), "we'ird.h");
        assert!(ctx.is_project("../src/x.cpp"));
        assert!(!ctx.is_project("/usr/include/stdio.h"));
    }
}
