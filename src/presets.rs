//! `--preset <name>`: find the build directory the way `cmake --preset` and
//! `cmake --build --preset` do, from CMakePresets.json and
//! CMakeUserPresets.json in the source directory.
//!
//! Only what is needed for that is read: configure presets and their
//! `binaryDir`, `generator`, `environment` and `cacheVariables`, build presets and their
//! `configurePreset`, `inherits`, and `include`. Macros like `${sourceDir}`,
//! `${presetName}` and `$env{NAME}` are expanded in `binaryDir`.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{files, paths};

const FILES: [&str; 2] = ["CMakePresets.json", "CMakeUserPresets.json"];

/// Deeper than this, `include` is taken to be a loop.
const MAX_DEPTH: usize = 32;

/// How many presets and macros one lookup may visit. Only a loop in
/// `inherits` or `$env{}`, or a file made to blow up, gets near this.
const MAX_STEPS: usize = 1_000;

/// One preset and the directory of the file it came from.
#[derive(Debug)]
struct Preset {
    json: Value,
    file_dir: PathBuf,
}

/// All configure and build presets, by name.
#[derive(Debug, Default)]
struct Presets {
    configure: HashMap<String, Preset>,
    build: HashMap<String, Preset>,
    /// Counts lookups, see `MAX_STEPS`.
    steps: Cell<usize>,
}

impl Presets {
    fn step(&self) -> Result<(), String> {
        count_step(&self.steps)
    }
}

fn count_step(steps: &Cell<usize>) -> Result<(), String> {
    steps.set(steps.get() + 1);
    if steps.get() > MAX_STEPS {
        return Err("presets go around in circles (check `inherits` and `$env{}`)".to_string());
    }
    Ok(())
}

/// The build directory of preset `name`, which can be a configure preset or
/// a build preset.
pub fn binary_dir(source_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let source_dir =
        std::fs::canonicalize(source_dir).map_err(|e| format!("{}: {e}", source_dir.display()))?;
    let presets = load(&source_dir)?;
    let configure = configure_preset_name(&presets, name)?;

    let Some(owner) = preset_with(&presets, &presets.configure, &configure, "binaryDir")? else {
        return Err(format!(
            "preset \"{configure}\" has no binaryDir. Pass the build directory with -C instead."
        ));
    };
    let Some(dir) = owner.json["binaryDir"].as_str() else {
        return Err(format!("preset \"{configure}\": binaryDir is not a string"));
    };
    let macros = macros(&presets, &source_dir, &configure)?;
    let dir = expand(dir, &mut |kind, name| macros.value(kind, name))?;
    Ok(paths::clean(&source_dir.join(dir)))
}

/// The environment variables the configure preset behind `name` sets, with
/// their macros expanded. `None` means the preset unsets the variable.
/// CMake only applies them while it configures, so `cmake --build` on its
/// own needs them passed again.
pub fn environment_vars(source_dir: &Path, name: &str) -> Result<Vec<(String, Option<String>)>, String> {
    let source_dir =
        std::fs::canonicalize(source_dir).map_err(|e| format!("{}: {e}", source_dir.display()))?;
    let presets = load(&source_dir)?;
    let configure = configure_preset_name(&presets, name)?;
    let macros = macros(&presets, &source_dir, &configure)?;
    let mut vars = Vec::new();
    for (key, value) in &macros.env {
        let value = match value {
            Some(_) => Some(macros.value("env", key)?),
            None => None,
        };
        vars.push((key.clone(), value));
    }
    Ok(vars)
}

/// The value configure preset `name` gives cache variable `var` in its
/// `cacheVariables` (its own, or the first it inherits that sets it), with
/// macros expanded. `None` if no preset sets it.
pub fn cache_variable(source_dir: &Path, name: &str, var: &str) -> Result<Option<String>, String> {
    let source_dir =
        std::fs::canonicalize(source_dir).map_err(|e| format!("{}: {e}", source_dir.display()))?;
    let presets = load(&source_dir)?;
    let configure = configure_preset_name(&presets, name)?;
    let Some(Some(value)) = cache_value(&presets, &configure, var)? else {
        return Ok(None);
    };
    // A value is a string, a bool, or {"type": ..., "value": ...}.
    let text = match value.get("value").unwrap_or(value) {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "TRUE".to_string(),
        Value::Bool(false) => "FALSE".to_string(),
        _ => return Ok(None),
    };
    let macros = macros(&presets, &source_dir, &configure)?;
    expand(&text, &mut |kind, name| macros.value(kind, name)).map(Some)
}

/// The raw `cacheVariables` entry for `var`, looked up like CMake does: the
/// preset itself, then each preset it inherits, in order. `Some(None)` is
/// an explicit `null`, which unsets the variable even if a later parent
/// sets it.
fn cache_value<'a>(presets: &'a Presets, name: &str, var: &str) -> Result<Option<Option<&'a Value>>, String> {
    presets.step()?;
    let Some(preset) = presets.configure.get(name) else {
        return Err(format!("preset \"{name}\" is inherited but doesn't exist"));
    };
    if let Some(value) = preset.json["cacheVariables"].get(var) {
        return Ok(Some((!value.is_null()).then_some(value)));
    }
    for parent in parents(&preset.json) {
        if let Some(found) = cache_value(presets, &parent, var)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// What the macros of configure preset `configure` expand to.
fn macros<'a>(presets: &'a Presets, source_dir: &'a Path, configure: &'a str) -> Result<Macros<'a>, String> {
    let generator = preset_with(presets, &presets.configure, configure, "generator")?;
    Ok(Macros {
        source_dir,
        // Inherited or not, macros are expanded for the preset being used.
        file_dir: &presets.configure[configure].file_dir,
        preset_name: configure,
        generator: generator.and_then(|p| p.json["generator"].as_str()).unwrap_or(""),
        env: environment(presets, configure)?,
        steps: &presets.steps,
    })
}

/// Read both preset files and everything they include.
fn load(source_dir: &Path) -> Result<Presets, String> {
    let mut presets = Presets::default();
    let mut seen = HashSet::new();
    let mut found = false;
    for name in FILES {
        let path = source_dir.join(name);
        if path.is_file() {
            found = true;
            load_file(&path, &mut presets, &mut seen, 0)?;
        }
    }
    if !found {
        return Err(format!(
            "no CMakePresets.json or CMakeUserPresets.json in {}. Run buildwhy from \
             the source directory when you use --preset.",
            source_dir.display()
        ));
    }
    Ok(presets)
}

fn load_file(
    path: &Path,
    presets: &mut Presets,
    seen: &mut HashSet<PathBuf>,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{}: too many nested includes", path.display()));
    }
    let path = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // CMake allows a file to be included more than once; read it once.
    if !seen.insert(path.clone()) {
        return Ok(());
    }
    let text = files::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let json: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let file_dir = path.parent().unwrap_or(Path::new("/")).to_path_buf();

    for (key, map) in [
        ("configurePresets", &mut presets.configure),
        ("buildPresets", &mut presets.build),
    ] {
        for preset in json[key].as_array().into_iter().flatten() {
            let Some(name) = preset["name"].as_str() else {
                continue;
            };
            let preset = Preset {
                json: preset.clone(),
                file_dir: file_dir.clone(),
            };
            if map.insert(name.to_string(), preset).is_some() {
                return Err(format!("{}: preset \"{name}\" is defined twice", path.display()));
            }
        }
    }

    for include in json["include"].as_array().into_iter().flatten() {
        let Some(include) = include.as_str() else {
            continue;
        };
        // Since version 7 an include can use $penv{}, and no other macro.
        let include = expand(include, &mut |kind, name| match kind {
            "penv" => Ok(std::env::var(name).unwrap_or_default()),
            _ => Err(format!("{}: only $penv{{}} works in include", path.display())),
        })?;
        load_file(&file_dir.join(include), presets, seen, depth + 1)?;
    }
    Ok(())
}

/// The configure preset to use for `name`. A configure preset with that
/// name wins; otherwise it is the `configurePreset` of the build preset.
fn configure_preset_name(presets: &Presets, name: &str) -> Result<String, String> {
    if presets.configure.contains_key(name) {
        return Ok(name.to_string());
    }
    if !presets.build.contains_key(name) {
        return Err(format!(
            "no preset named \"{name}\". Configure presets: {}",
            visible_names(&presets.configure)
        ));
    }
    let Some(owner) = preset_with(presets, &presets.build, name, "configurePreset")? else {
        return Err(format!("build preset \"{name}\" has no configurePreset"));
    };
    let configure = &owner.json["configurePreset"];
    match configure.as_str() {
        Some(c) if presets.configure.contains_key(c) => Ok(c.to_string()),
        _ => Err(format!(
            "build preset \"{name}\" points at configure preset {configure}, which doesn't exist"
        )),
    }
}

fn visible_names(map: &HashMap<String, Preset>) -> String {
    let mut names: Vec<&str> = map
        .iter()
        .filter(|(_, p)| p.json["hidden"] != Value::Bool(true))
        .map(|(name, _)| name.as_str())
        .collect();
    names.sort();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

/// The preset that sets `key` for preset `name`: the preset itself, or
/// if it doesn't set it, the first of the presets it inherits from that
/// does, like CMake does.
fn preset_with<'a>(
    presets: &Presets,
    map: &'a HashMap<String, Preset>,
    name: &str,
    key: &str,
) -> Result<Option<&'a Preset>, String> {
    presets.step()?;
    let Some(preset) = map.get(name) else {
        return Err(format!("preset \"{name}\" is inherited but doesn't exist"));
    };
    if preset.json.get(key).is_some() {
        return Ok(Some(preset));
    }
    for parent in parents(&preset.json) {
        if let Some(found) = preset_with(presets, map, &parent, key)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// `inherits` can be one name or a list of names.
fn parents(preset: &Value) -> Vec<String> {
    match &preset["inherits"] {
        Value::String(name) => vec![name.clone()],
        Value::Array(names) => names
            .iter()
            .filter_map(|n| n.as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

/// The `environment` of a configure preset, merged with the ones it
/// inherits. The preset's own values win, then the first parent's, and so on.
/// `None` is a variable set to `null`: it hides a value from a parent, and
/// `$env{}` then reads the real environment.
fn environment(presets: &Presets, name: &str) -> Result<BTreeMap<String, Option<String>>, String> {
    presets.step()?;
    let Some(preset) = presets.configure.get(name) else {
        return Err(format!("preset \"{name}\" is inherited but doesn't exist"));
    };
    let mut env = BTreeMap::new();
    // Later parents first, so earlier ones overwrite them.
    for parent in parents(&preset.json).iter().rev() {
        env.extend(environment(presets, parent)?);
    }
    for (key, value) in preset.json["environment"].as_object().into_iter().flatten() {
        env.insert(key.clone(), value.as_str().map(String::from));
    }
    Ok(env)
}

/// What the macros in a preset expand to.
struct Macros<'a> {
    source_dir: &'a Path,
    file_dir: &'a Path,
    preset_name: &'a str,
    generator: &'a str,
    /// The preset's `environment`, not yet expanded.
    env: BTreeMap<String, Option<String>>,
    steps: &'a Cell<usize>,
}

impl Macros<'_> {
    fn value(&self, kind: &str, name: &str) -> Result<String, String> {
        let path = |p: &Path| p.to_string_lossy().into_owned();
        Ok(match (kind, name) {
            ("", "sourceDir") => path(self.source_dir),
            ("", "sourceParentDir") => path(self.source_dir.parent().unwrap_or(self.source_dir)),
            ("", "sourceDirName") => self
                .source_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            ("", "presetName") => self.preset_name.to_string(),
            ("", "generator") => self.generator.to_string(),
            ("", "hostSystemName") => host_system_name().to_string(),
            ("", "fileDir") => path(self.file_dir),
            ("", "dollar") => "$".to_string(),
            ("", "pathListSep") => if cfg!(windows) { ";" } else { ":" }.to_string(),
            // A preset's environment can use macros too.
            ("env", _) => match self.env.get(name) {
                Some(Some(value)) => {
                    count_step(self.steps)?;
                    expand(value, &mut |kind, name| self.value(kind, name))?
                }
                _ => std::env::var(name).unwrap_or_default(),
            },
            ("penv", _) => std::env::var(name).unwrap_or_default(),
            _ => return Err(format!("unknown macro ${kind}{{{name}}} in preset")),
        })
    }
}

/// Replace `${name}`, `$env{NAME}` and `$penv{NAME}` in `text` with what
/// `value(kind, name)` returns. `kind` is "", "env" or "penv".
fn expand(text: &str, value: &mut dyn FnMut(&str, &str) -> Result<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let open = rest.find('{');
        let close = rest.find('}');
        match (open, close) {
            (Some(open), Some(close)) if open < close && is_macro_kind(&rest[..open]) => {
                out.push_str(&value(&rest[..open], &rest[open + 1..close])?);
                rest = &rest[close + 1..];
            }
            // Not a macro: keep the `$` as it is.
            _ => out.push('$'),
        }
    }
    out.push_str(rest);
    Ok(out)
}

fn is_macro_kind(kind: &str) -> bool {
    matches!(kind, "" | "env" | "penv")
}

/// `${hostSystemName}`: the same names CMake uses.
fn host_system_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Darwin",
        "windows" => "Windows",
        "freebsd" => "FreeBSD",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, name: &str, text: &str) {
        fs::write(dir.join(name), text).unwrap();
    }

    fn src() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let src = fs::canonicalize(tmp.path()).unwrap();
        (tmp, src)
    }

    #[test]
    fn binary_dir_with_inherits_and_macros() {
        let (_tmp, src) = src();
        write(
            &src,
            "CMakePresets.json",
            r#"{
              "version": 3,
              "configurePresets": [
                { "name": "base", "hidden": true, "generator": "Unix Makefiles",
                  "binaryDir": "${sourceDir}/out/${presetName}" },
                { "name": "dev", "inherits": "base" },
                { "name": "rel", "inherits": ["base"], "binaryDir": "build-rel" }
              ],
              "buildPresets": [
                { "name": "dev-build", "configurePreset": "dev" }
              ]
            }"#,
        );
        assert_eq!(binary_dir(&src, "dev").unwrap(), src.join("out/dev"));
        assert_eq!(binary_dir(&src, "dev-build").unwrap(), src.join("out/dev"));
        // A relative binaryDir is relative to the source dir.
        assert_eq!(binary_dir(&src, "rel").unwrap(), src.join("build-rel"));

        let err = binary_dir(&src, "nope").unwrap_err();
        assert!(err.contains("dev, rel"), "{err}");
        assert!(!err.contains("base"), "{err}");
    }

    #[test]
    fn user_presets_and_includes() {
        let (_tmp, src) = src();
        fs::create_dir(src.join("cmake")).unwrap();
        write(
            &src,
            "CMakePresets.json",
            r#"{ "version": 7, "include": ["$penv{BUILDWHY_TEST_UNSET}cmake/common.json"] }"#,
        );
        write(
            &src.join("cmake"),
            "common.json",
            r#"{ "version": 4, "configurePresets": [
                 { "name": "common", "hidden": true, "binaryDir": "${fileDir}/b/${presetName}" } ] }"#,
        );
        write(
            &src,
            "CMakeUserPresets.json",
            r#"{ "version": 4,
                 "configurePresets": [ { "name": "mine", "inherits": "common" } ],
                 "buildPresets": [ { "name": "mine-fast", "inherits": "mine-base" },
                                   { "name": "mine-base", "hidden": true, "configurePreset": "mine" } ] }"#,
        );
        // ${fileDir} is the file of the preset being used, not of the one
        // binaryDir was inherited from.
        assert_eq!(binary_dir(&src, "mine").unwrap(), src.join("b/mine"));
        assert_eq!(binary_dir(&src, "mine-fast").unwrap(), src.join("b/mine"));
    }

    #[test]
    fn environment_macros() {
        let (_tmp, src) = src();
        write(
            &src,
            "CMakePresets.json",
            r#"{ "version": 3, "configurePresets": [
                 { "name": "base", "hidden": true,
                   "environment": { "ROOT": "${sourceDir}/x", "KEEP": "k" } },
                 { "name": "a", "inherits": "base",
                   "environment": { "ROOT": "${sourceDir}/$env{KEEP}/y" },
                   "binaryDir": "$env{ROOT}/$${dollar}" } ] }"#,
        );
        let dir = binary_dir(&src, "a").unwrap();
        assert_eq!(dir, src.join("k/y/$$"));

        // The first parent's null wins over a later parent's value.
        write(
            &src,
            "CMakePresets.json",
            r#"{ "version": 3, "configurePresets": [
                 { "name": "p1", "hidden": true, "environment": { "BUILDWHY_TEST_UNSET": null } },
                 { "name": "p2", "hidden": true, "environment": { "BUILDWHY_TEST_UNSET": "x" } },
                 { "name": "c", "inherits": ["p1", "p2"], "binaryDir": "b$env{BUILDWHY_TEST_UNSET}" } ] }"#,
        );
        assert_eq!(binary_dir(&src, "c").unwrap(), src.join("b"));
        assert_eq!(
            environment_vars(&src, "c").unwrap(),
            [("BUILDWHY_TEST_UNSET".to_string(), None)]
        );

        // The environment for the build step, with macros expanded.
        write(
            &src,
            "CMakePresets.json",
            r#"{ "version": 3, "configurePresets": [
                 { "name": "e", "binaryDir": "b",
                   "environment": { "TOOLS": "${sourceDir}/tools", "PATH": "$env{TOOLS}:$penv{PATH}" } } ] }"#,
        );
        let vars = environment_vars(&src, "e").unwrap();
        let tools = src.join("tools").to_string_lossy().into_owned();
        let path = format!("{tools}:{}", std::env::var("PATH").unwrap_or_default());
        assert_eq!(
            vars,
            [
                ("PATH".to_string(), Some(path)),
                ("TOOLS".to_string(), Some(tools))
            ]
        );
    }

    #[test]
    fn cache_variables() {
        let (_tmp, src) = src();
        write(
            &src,
            "CMakePresets.json",
            r#"{"version": 3, "configurePresets": [
                {"name": "base", "hidden": true, "cacheVariables": {
                    "CMAKE_CXX_COMPILER_LAUNCHER": "${sourceDir}/tools/run-in-docker",
                    "OPT": {"type": "BOOL", "value": "ON"},
                    "GONE": "x"}},
                {"name": "dev", "inherits": "base", "cacheVariables": {"GONE": null, "FLAG": true}},
                {"name": "off", "hidden": true, "cacheVariables": {"CMAKE_CXX_COMPILER_LAUNCHER": null}},
                {"name": "both", "inherits": ["off", "base"]}
            ]}"#,
        );
        let get = |var: &str| cache_variable(&src, "dev", var).unwrap();
        assert_eq!(
            get("CMAKE_CXX_COMPILER_LAUNCHER"),
            Some(format!("{}/tools/run-in-docker", src.display()))
        );
        assert_eq!(get("OPT").as_deref(), Some("ON"));
        assert_eq!(get("FLAG").as_deref(), Some("TRUE"));
        assert_eq!(get("GONE"), None);
        assert_eq!(get("MISSING"), None);
        // The first parent's null wins over the second parent's value.
        assert_eq!(
            cache_variable(&src, "both", "CMAKE_CXX_COMPILER_LAUNCHER").unwrap(),
            None
        );
    }

    #[test]
    fn errors() {
        let (_tmp, src) = src();
        assert!(
            binary_dir(&src, "x")
                .unwrap_err()
                .contains("no CMakePresets.json")
        );

        write(
            &src,
            "CMakePresets.json",
            r#"{ "version": 3, "configurePresets": [
                 { "name": "loop", "inherits": "loop" },
                 { "name": "nodir" },
                 { "name": "odd", "binaryDir": "${what}" },
                 { "name": "self", "environment": { "A": "$env{A}" }, "binaryDir": "$env{A}" } ],
               "buildPresets": [ { "name": "b", "configurePreset": "gone" } ] }"#,
        );
        assert!(binary_dir(&src, "loop").unwrap_err().contains("circles"));
        assert!(binary_dir(&src, "nodir").unwrap_err().contains("no binaryDir"));
        assert!(binary_dir(&src, "odd").unwrap_err().contains("unknown macro"));
        assert!(binary_dir(&src, "self").unwrap_err().contains("circles"));
        assert!(binary_dir(&src, "b").unwrap_err().contains("doesn't exist"));

        write(&src, "CMakePresets.json", "{ not json");
        assert!(binary_dir(&src, "x").is_err());
    }
}
