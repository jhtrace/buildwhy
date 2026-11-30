//! Reader for `compile_commands.json`, which CMake writes when configured
//! with `-DCMAKE_EXPORT_COMPILE_COMMANDS=ON` (Ninja and Make both).

use std::path::{Path, PathBuf};

use serde_json::Value;

pub const FILE: &str = "compile_commands.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compile {
    /// Where the command runs.
    pub dir: PathBuf,
    pub file: PathBuf,
    /// The object file, relative to the build dir, like the build log
    /// names it.
    pub output: String,
    /// The command, compiler first.
    pub args: Vec<String>,
}

/// Read the compile database in `build_dir`. `Ok(None)` if there is none.
pub fn read(build_dir: &Path) -> Result<Option<Vec<Compile>>, String> {
    let path = build_dir.join(FILE);
    let text = match crate::files::read(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse(&text, build_dir)
        .map(Some)
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub fn parse(text: &str, build_dir: &Path) -> Result<Vec<Compile>, String> {
    let json: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let entries = json.as_array().ok_or("not a list of compile commands")?;
    let mut out = Vec::new();
    for entry in entries {
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        let (Some(dir), Some(file)) = (text("directory"), text("file")) else {
            continue;
        };
        let args = match (entry.get("arguments").and_then(Value::as_array), text("command")) {
            (Some(list), _) => list.iter().filter_map(Value::as_str).map(String::from).collect(),
            (None, Some(command)) => split_command(command),
            (None, None) => continue,
        };
        let dir = PathBuf::from(dir);
        // `-o` is relative to the directory. CMake's `output` field is
        // relative to the top of the build dir with Make, so it comes second.
        let output = match (output_arg(&args), text("output")) {
            // The build dir is a canonical path (on macOS /var is really
            // /private/var), so resolve against the canonical directory.
            (Some(o), _) => {
                let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
                relative_to(build_dir, &crate::paths::resolve(&canonical, o))
            }
            (None, Some(o)) => o.to_string(),
            (None, None) => continue,
        };
        if args.is_empty() {
            continue;
        }
        out.push(Compile {
            file: crate::paths::resolve(&dir, file),
            dir,
            output,
            args,
        });
    }
    Ok(out)
}

fn relative_to(build_dir: &Path, path: &Path) -> String {
    path.strip_prefix(build_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// The value of the last `-o <file>` or `-o<file>`.
pub fn output_arg(args: &[String]) -> Option<&str> {
    let mut found = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-o" {
            found = iter.next().map(String::as_str);
        } else if let Some(value) = arg.strip_prefix("-o")
            && !value.is_empty()
        {
            found = Some(value);
        }
    }
    found
}

/// Split a command line the way a POSIX shell would split words: quotes
/// and backslashes are honoured, nothing is expanded.
pub fn split_command(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    word.push(next);
                }
                in_word = true;
            }
            '\'' => {
                word.extend(chars.by_ref().take_while(|&c| c != '\''));
                in_word = true;
            }
            '"' => {
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => {
                            if let Some(next) = chars.next() {
                                if !matches!(next, '"' | '\\' | '$' | '`') {
                                    word.push('\\');
                                }
                                word.push(next);
                            }
                        }
                        _ => word.push(c),
                    }
                }
                in_word = true;
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            _ => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_a_shell() {
        assert_eq!(
            split_command(r#"c++ -DA="x y" -I'/p q' a\ b.cc  -o "o\"k.o""#),
            ["c++", "-DA=x y", "-I/p q", "a b.cc", "-o", "o\"k.o"]
        );
        assert_eq!(split_command(r#"cc -D"" x"#), ["cc", "-D", "x"]);
    }

    #[cfg(unix)]
    #[test]
    fn build_dir_through_a_symlink() {
        // Like /var -> /private/var on macOS.
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir_all(real.join("build")).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        let link_build = tmp.path().join("link/build");
        let text = format!(
            r#"[{{"directory": "{}", "file": "/s/a.cc", "command": "c++ -o CMakeFiles/a.dir/a.cc.o -c /s/a.cc"}}]"#,
            link_build.display()
        );
        let build = std::fs::canonicalize(real.join("build")).unwrap();
        let list = parse(&text, &build).unwrap();
        assert_eq!(list[0].output, "CMakeFiles/a.dir/a.cc.o");
    }

    #[test]
    fn reads_entries() {
        let text = r#"[
          {"directory": "/b/lib", "file": "/s/a.cc",
           "command": "/usr/bin/c++ -I/s -o CMakeFiles/core.dir/a.cc.o -c /s/a.cc",
           "output": "CMakeFiles/core.dir/a.cc.o"},
          {"directory": "/b", "file": "../s/m.cc",
           "arguments": ["clang++", "-c", "../s/m.cc", "-o", "CMakeFiles/app.dir/m.cc.o"]},
          {"directory": "/b", "file": "x.cc"}
        ]"#;
        let list = parse(text, Path::new("/b")).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].output, "lib/CMakeFiles/core.dir/a.cc.o");
        assert_eq!(list[0].args[0], "/usr/bin/c++");
        assert_eq!(list[1].output, "CMakeFiles/app.dir/m.cc.o");
        assert_eq!(list[1].file, PathBuf::from("/s/m.cc"));
    }
}
