use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use serde_json::{Map, Value, json};

use buildwhy::headers::{self, HeaderReport};
use buildwhy::ninja_log::NinjaLog;
use buildwhy::paths::{self, PathCtx};
use buildwhy::rebuild::{self, RebuildReport};
use buildwhy::render::{self, Block, Format};
use buildwhy::timing::{self, TimeReport};
use buildwhy::{deps, explain, ninja, trace};

/// Explains why a CMake + Ninja build rebuilds, where the time goes, and
/// which headers cost the most. Point it at an existing build directory.
#[derive(Parser)]
#[command(name = "buildwhy", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    #[command(flatten)]
    options: Options,
}

#[derive(Args)]
struct Options {
    /// Build directory with build.ninja in it. Tries `.` and then `./build`.
    #[arg(short = 'C', long = "build-dir", global = true, default_value = ".")]
    build_dir: PathBuf,
    /// Output format.
    #[arg(long, global = true, value_enum, default_value_t = Format::Text)]
    format: Format,
    /// Number of rows in each table.
    #[arg(long, global = true, default_value_t = 10)]
    top: usize,
    /// The ninja program to run.
    #[arg(long, global = true, default_value = "ninja")]
    ninja: String,
}

#[derive(Subcommand)]
enum Command {
    /// Why the next build will rebuild things (dry run, builds nothing).
    Why(WhyArgs),
    /// Where the last build's time went.
    Time,
    /// Which headers are the most expensive to change and to parse.
    Headers(HeaderArgs),
    /// All three reports (the default).
    Report(ReportArgs),
}

#[derive(Args, Default)]
struct WhyArgs {
    /// Only look at these targets.
    targets: Vec<String>,
    /// Read saved `ninja -d explain` output instead of running ninja.
    /// Use `-` for stdin.
    #[arg(long)]
    explain_log: Option<PathBuf>,
    /// List every affected output.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Args, Default)]
struct HeaderArgs {
    /// Also rank system and third-party headers by recompile cost.
    #[arg(long)]
    system: bool,
    /// Where to look for clang -ftime-trace files (default: the build dir).
    #[arg(long)]
    traces: Option<PathBuf>,
    /// Don't look for -ftime-trace files.
    #[arg(long)]
    no_traces: bool,
}

#[derive(Args, Default)]
struct ReportArgs {
    #[command(flatten)]
    why: WhyArgs,
    #[command(flatten)]
    headers: HeaderArgs,
}

/// Everything the reports need about the build directory.
struct Build {
    dir: PathBuf,
    paths: PathCtx,
    log: Option<NinjaLog>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("buildwhy: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let cli = Cli::parse();
    let opts = cli.options;
    let dir = ninja::find_build_dir(&opts.build_dir)?;
    let build = Build {
        paths: PathCtx::new(dir.clone(), paths::cmake_source_dir(&dir)),
        log: read_log(&dir)?,
        dir,
    };

    match cli.command.unwrap_or(Command::Report(ReportArgs::default())) {
        Command::Why(args) => {
            let report = why(&build, &opts, &args)?;
            print_report(opts.format, &report, rebuild::to_blocks(&report, args.verbose));
        }
        Command::Time => {
            let report = time(&build, &opts)?;
            print_report(opts.format, &report, timing::to_blocks(&report));
        }
        Command::Headers(args) => {
            let report = header_costs(&build, &opts, &args)?;
            print_report(opts.format, &report, headers::to_blocks(&report));
        }
        Command::Report(args) => full_report(&build, &opts, &args),
    }
    Ok(())
}

fn read_log(build_dir: &Path) -> Result<Option<NinjaLog>, String> {
    let path = build_dir.join(".ninja_log");
    match std::fs::read_to_string(&path) {
        Ok(text) => NinjaLog::parse(&text).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn why(build: &Build, opts: &Options, args: &WhyArgs) -> Result<RebuildReport, String> {
    let text = match &args.explain_log {
        Some(path) if path.as_os_str() == "-" => {
            std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?
        }
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?,
        None => ninja::explain(&opts.ninja, &build.dir, &args.targets)?,
    };
    let events = explain::parse(&text);
    Ok(rebuild::analyze(&events, &build.paths, build.log.as_ref()))
}

fn time(build: &Build, opts: &Options) -> Result<TimeReport, String> {
    match &build.log {
        Some(log) => Ok(timing::analyze(log, opts.top)),
        None => Err(format!(
            "no .ninja_log in {}. Build once with ninja first.",
            build.dir.display()
        )),
    }
}

fn header_costs(build: &Build, opts: &Options, args: &HeaderArgs) -> Result<HeaderReport, String> {
    let deps = deps::parse(&ninja::deps(&opts.ninja, &build.dir)?);
    let traces = if args.no_traces {
        Vec::new()
    } else {
        trace::find_traces(args.traces.as_deref().unwrap_or(&build.dir))
    };
    let options = headers::Options {
        include_system: args.system,
        top: opts.top,
    };
    Ok(headers::analyze(
        &deps,
        &traces,
        build.log.as_ref(),
        &build.paths,
        &options,
    ))
}

fn print_report(format: Format, report: &impl Serialize, blocks: Vec<Block>) {
    match format {
        Format::Json => print_json(&json!(report)),
        _ => print!("{}", render::render(&blocks, format)),
    }
}

fn print_json(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap_or_default());
}

/// All three reports. If one fails (say there is no .ninja_log yet), the
/// others still print.
fn full_report(build: &Build, opts: &Options, args: &ReportArgs) {
    let mut blocks = vec![Block::Title(format!("buildwhy report: {}", build.dir.display()))];
    let mut json = Map::new();
    json.insert("build_dir".into(), json!(build.dir));

    let mut add = |name: &str, result: Result<(Value, Vec<Block>), String>| match result {
        Ok((value, section)) => {
            json.insert(name.into(), value);
            blocks.extend(section);
        }
        Err(e) => {
            json.insert(name.into(), json!({ "error": e }));
            blocks.push(Block::Para(format!("({name}: {e})")));
        }
    };
    add(
        "rebuild",
        why(build, opts, &args.why).map(|r| (json!(r), rebuild::to_blocks(&r, args.why.verbose))),
    );
    add(
        "time",
        time(build, opts).map(|r| (json!(r), timing::to_blocks(&r))),
    );
    add(
        "headers",
        header_costs(build, opts, &args.headers).map(|r| (json!(r), headers::to_blocks(&r))),
    );

    match opts.format {
        Format::Json => print_json(&Value::Object(json)),
        _ => print!("{}", render::render(&blocks, opts.format)),
    }
}
