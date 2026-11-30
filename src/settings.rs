//! The build settings that matter for how long a full build takes: the
//! compiler, the optimisation and debug flags, LTO, the linker and a
//! compiler cache. Read from CMakeCache.txt, CMake's compiler files and
//! compile_commands.json.

use std::path::Path;

use serde::Serialize;

use crate::build_dir::cache_value;
use crate::compdb::Compile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CompilerKind {
    Gcc,
    Clang,
    Other,
}

#[derive(Debug, Clone, Serialize)]
pub struct Compiler {
    pub kind: CompilerKind,
    /// CMake's name for it, like `GNU` or `Clang`.
    pub id: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Settings {
    pub compiler: Option<Compiler>,
    pub build_type: String,
    /// `CMAKE_CXX_COMPILER_LAUNCHER`, if set.
    pub launcher: String,
    pub compiler_cache: bool,
    /// What `-fuse-ld=` or `CMAKE_LINKER_TYPE` asks for, empty for the
    /// default linker.
    pub linker: String,
    pub lto: bool,
    /// Number of compile commands in compile_commands.json, and how many of
    /// them have each flag.
    pub compiles: usize,
    pub with_debug_info: usize,
    pub with_split_dwarf: usize,
    pub with_optimisation: usize,
    pub with_pch: usize,
    pub unity_sources: usize,
}

pub fn read(build_dir: &Path, compiles: Option<&[Compile]>) -> Settings {
    let cache = |key: &str| cache_value(build_dir, key).unwrap_or_default();
    let launcher = cache("CMAKE_CXX_COMPILER_LAUNCHER");
    let link_flags = format!(
        "{} {} {}",
        cache("CMAKE_EXE_LINKER_FLAGS"),
        cache("CMAKE_SHARED_LINKER_FLAGS"),
        cache("CMAKE_CXX_FLAGS")
    );
    let linker = match link_flags
        .split_whitespace()
        .find_map(|f| f.strip_prefix("-fuse-ld="))
    {
        Some(name) => name.to_string(),
        None => cache("CMAKE_LINKER_TYPE").to_lowercase(),
    };
    let mut s = Settings {
        compiler: compiler(build_dir),
        build_type: cache("CMAKE_BUILD_TYPE"),
        compiler_cache: ["ccache", "sccache", "buildcache"]
            .iter()
            .any(|c| launcher.contains(c) || cache("CMAKE_CXX_COMPILER").contains(c)),
        launcher,
        linker,
        lto: is_on(&cache("CMAKE_INTERPROCEDURAL_OPTIMIZATION")),
        ..Settings::default()
    };
    for c in compiles.unwrap_or_default() {
        s.compiles += 1;
        let has = |test: &dyn Fn(&str) -> bool| c.args.iter().any(|a| test(a));
        if has(&|a| a.starts_with("-g") && a != "-g0") {
            s.with_debug_info += 1;
        }
        if has(&|a| a == "-gsplit-dwarf") {
            s.with_split_dwarf += 1;
        }
        if has(&|a| a.starts_with("-O") && a != "-O0" && a != "-Og") {
            s.with_optimisation += 1;
        }
        if has(&|a| a.starts_with("-flto")) {
            s.lto = true;
        }
        if has(&|a| a.contains("cmake_pch")) {
            s.with_pch += 1;
        }
        if c.file.to_string_lossy().contains("/Unity/unity_") {
            s.unity_sources += 1;
        }
    }
    s
}

fn is_on(value: &str) -> bool {
    matches!(value.to_uppercase().as_str(), "ON" | "TRUE" | "1" | "YES" | "Y")
}

/// The C++ compiler (or the C compiler for a C-only project), from the
/// `CMakeFiles/<cmake version>/CMakeCXXCompiler.cmake` file CMake writes.
pub fn compiler(build_dir: &Path) -> Option<Compiler> {
    let entries = std::fs::read_dir(build_dir.join("CMakeFiles")).ok()?;
    let mut dirs: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    for name in ["CMakeCXXCompiler.cmake", "CMakeCCompiler.cmake"] {
        for dir in dirs.iter().rev() {
            let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
                continue;
            };
            let lang = if name.contains("CXX") { "CXX" } else { "C" };
            let id = cmake_set(&text, &format!("CMAKE_{lang}_COMPILER_ID"))?;
            let version = cmake_set(&text, &format!("CMAKE_{lang}_COMPILER_VERSION")).unwrap_or_default();
            let kind = match id.as_str() {
                "GNU" => CompilerKind::Gcc,
                "Clang" | "AppleClang" | "IntelLLVM" => CompilerKind::Clang,
                _ => CompilerKind::Other,
            };
            return Some(Compiler { kind, id, version });
        }
    }
    None
}

/// The value of `set(NAME "value")` in a CMake file.
fn cmake_set(text: &str, name: &str) -> Option<String> {
    let prefix = format!("set({name} \"");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&prefix)?.strip_suffix("\")"))
        .map(String::from)
}

impl Compiler {
    pub fn describe(&self) -> String {
        format!("{} {}", self.id, self.version).trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_compiler_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir_all(d.join("CMakeFiles/3.28.3")).unwrap();
        std::fs::write(
            d.join("CMakeFiles/3.28.3/CMakeCXXCompiler.cmake"),
            "set(CMAKE_CXX_COMPILER \"/usr/bin/c++\")\nset(CMAKE_CXX_COMPILER_ID \"GNU\")\n\
             set(CMAKE_CXX_COMPILER_VERSION \"13.3.0\")\n",
        )
        .unwrap();
        std::fs::write(
            d.join("CMakeCache.txt"),
            "CMAKE_BUILD_TYPE:STRING=RelWithDebInfo\n\
             CMAKE_CXX_COMPILER_LAUNCHER:STRING=ccache\n\
             CMAKE_EXE_LINKER_FLAGS:STRING=-fuse-ld=mold\n",
        )
        .unwrap();
        let compile = |args: &[&str]| Compile {
            dir: d.to_path_buf(),
            file: "/s/a.cc".into(),
            output: "a.o".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
        };
        let list = [
            compile(&["c++", "-O2", "-g", "-c", "a.cc"]),
            compile(&["c++", "-O0", "-g0", "-flto=auto", "-c", "a.cc"]),
        ];
        let s = read(d, Some(&list));
        let c = s.compiler.as_ref().unwrap();
        assert_eq!((c.kind, c.describe().as_str()), (CompilerKind::Gcc, "GNU 13.3.0"));
        assert_eq!(s.build_type, "RelWithDebInfo");
        assert!(s.compiler_cache);
        assert_eq!(s.linker, "mold");
        assert!(s.lto);
        assert_eq!((s.compiles, s.with_debug_info, s.with_optimisation), (2, 1, 1));
    }
}
