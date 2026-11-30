//! Which CMake targets wait for which, and which file each target links.
//!
//! The full-build report needs this to work out the critical path. The two
//! generators order targets differently:
//!
//! - Make (`CMakeFiles/Makefile2`) starts a target only once every target
//!   it depends on is completely built, compiles included.
//! - Ninja lets every object file compile right away; only the link (or
//!   archive) step waits for the libraries it needs.

use std::collections::{BTreeMap, BTreeSet};

use crate::paths;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Targets {
    /// The targets each target waits for.
    pub deps: BTreeMap<String, BTreeSet<String>>,
    /// Link or archive output (relative to the build dir) -> its target.
    pub outputs: BTreeMap<String, String>,
}

impl Targets {
    /// The target a log entry belongs to. Object files name their target
    /// in their path; libraries and executables are looked up.
    pub fn target_of(&self, output: &str) -> String {
        match self.outputs.get(output) {
            Some(target) => target.clone(),
            None => paths::cmake_target(output),
        }
    }
}

pub fn read_build_ninja(path: &std::path::Path) -> Result<Targets, String> {
    let text = crate::files::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(from_build_ninja(&text))
}

/// Read the targets out of a `build.ninja` that CMake wrote.
///
/// A link statement looks like this, followed by indented variables:
///
/// ```text
/// build lib/libcore.a: CXX_STATIC_LIBRARY_LINKER__core_Debug a.o b.o || lib/libbase.a
///   OBJECT_DIR = lib/CMakeFiles/core.dir
/// ```
///
/// The target is named by `OBJECT_DIR`. Any input that another target
/// links is a dependency on that target.
pub fn from_build_ninja(text: &str) -> Targets {
    // (outputs, inputs, target) of every link statement.
    let mut links: Vec<(Vec<String>, Vec<String>, String)> = Vec::new();
    let mut current: Option<(Vec<String>, Vec<String>)> = None;
    for line in ninja_lines(text) {
        if let Some(rest) = line.strip_prefix("build ") {
            current = parse_build(rest)
                .filter(|(_, rule, _)| rule.contains("_LINKER__"))
                .map(|(outputs, _, inputs)| (outputs, inputs));
        } else if let Some(var) = line.strip_prefix("  ") {
            if let (Some((name, value)), Some((outputs, inputs))) = (var.split_once(" = "), &current)
                && name.trim() == "OBJECT_DIR"
            {
                let target = paths::cmake_target(&format!("{}/", value.trim()));
                links.push((outputs.clone(), inputs.clone(), target));
            }
        } else {
            current = None;
        }
    }

    let mut targets = Targets::default();
    for (outputs, _, target) in &links {
        for output in outputs {
            targets.outputs.insert(output.clone(), target.clone());
        }
        targets.deps.entry(target.clone()).or_default();
    }
    for (_, inputs, target) in &links {
        for input in inputs {
            // Another target's library, or an object file of another
            // target (an OBJECT library, which has no link step).
            let dep = match targets.outputs.get(input) {
                Some(dep) => dep.clone(),
                None if paths::step_kind(input) == paths::StepKind::Compile => paths::cmake_target(input),
                None => continue,
            };
            if &dep != target {
                targets.deps.entry(dep.clone()).or_default();
                targets.deps.entry(target.clone()).or_default().insert(dep);
            }
        }
    }
    targets
}

/// The lines of a ninja file with `$` line continuations joined.
fn ninja_lines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        // An odd number of `$` at the end means the line continues.
        let dollars = raw.len() - raw.trim_end_matches('$').len();
        if dollars % 2 == 1 {
            current.push_str(&raw[..raw.len() - 1]);
            continue;
        }
        if current.is_empty() {
            lines.push(raw.to_string());
        } else {
            // A continued line's indentation is not part of the value.
            current.push_str(raw.trim_start());
            lines.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Split the part of a build statement after `build ` into its outputs, its
/// rule and all of its inputs (explicit, implicit and order-only).
fn parse_build(rest: &str) -> Option<(Vec<String>, String, Vec<String>)> {
    let words = ninja_words(rest);
    let colon = words.iter().position(|w| w.is_none())?;
    let outputs = words[..colon]
        .iter()
        .flatten()
        .filter(|w| w.as_str() != "|")
        .cloned()
        .collect();
    let mut after = words[colon + 1..].iter().flatten();
    let rule = after.next()?.clone();
    let inputs = after
        .filter(|w| !matches!(w.as_str(), "|" | "||" | "|@"))
        .cloned()
        .collect();
    Some((outputs, rule, inputs))
}

/// Words of a build line with ninja's escapes (`$ `, `$:`, `$$`) undone.
/// The unescaped `:` that ends the outputs is returned as `None`.
fn ninja_words(s: &str) -> Vec<Option<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = s.chars();
    let push = |word: &mut String, words: &mut Vec<Option<String>>| {
        if !word.is_empty() {
            words.push(Some(std::mem::take(word)));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '$' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            ' ' => push(&mut word, &mut words),
            ':' if !words.contains(&None) => {
                push(&mut word, &mut words);
                words.push(None);
            }
            _ => word.push(c),
        }
    }
    push(&mut word, &mut words);
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    const NINJA: &str = "\
include CMakeFiles/rules.ninja

build CMakeFiles/base.dir/b.cc.o: CXX_COMPILER__base_Debug /src/b.cc || cmake_object_order_depends_target_base
  OBJECT_DIR = CMakeFiles/base.dir

build libbase.a: CXX_STATIC_LIBRARY_LINKER__base_Debug CMakeFiles/base.dir/b.cc.o
  OBJECT_DIR = CMakeFiles/base.dir

build lib/libcore.a: CXX_STATIC_LIBRARY_LINKER__core_Debug lib/CMakeFiles/core.dir/a.cc.o $
    lib/CMakeFiles/core.dir/c.cc.o || libbase.a
  OBJECT_DIR = lib/CMakeFiles/core.dir

build my$ app: CXX_EXECUTABLE_LINKER__my_app_Debug CMakeFiles/my_app.dir/m.cc.o CMakeFiles/objs.dir/o.cc.o | lib/libcore.a libbase.a
  OBJECT_DIR = CMakeFiles/my_app.dir
";

    #[test]
    fn reads_link_statements() {
        let t = from_build_ninja(NINJA);
        assert_eq!(t.outputs["libbase.a"], "base");
        assert_eq!(t.outputs["lib/libcore.a"], "core");
        assert_eq!(t.outputs["my app"], "my_app");
        assert!(t.deps["base"].is_empty());
        assert_eq!(t.deps["core"], BTreeSet::from(["base".to_string()]));
        assert_eq!(
            t.deps["my_app"],
            BTreeSet::from(["base".to_string(), "core".to_string(), "objs".to_string()])
        );
        assert!(t.deps["objs"].is_empty());
        assert_eq!(t.target_of("my app"), "my_app");
        assert_eq!(t.target_of("CMakeFiles/base.dir/b.cc.o"), "base");
    }

    #[test]
    fn escapes() {
        assert_eq!(
            ninja_words("a$:b$ c: R x$$y"),
            vec![
                Some("a:b c".to_string()),
                None,
                Some("R".to_string()),
                Some("x$y".to_string())
            ]
        );
    }
}
