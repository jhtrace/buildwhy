use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use serde_json::{Map, Value, json};

use buildwhy::build_dir::{self, Generator};
use buildwhy::build_log::BuildLog;
use buildwhy::headers::{self, HeaderReport};
use buildwhy::paths::PathCtx;
use buildwhy::rebuild::{self, RebuildReport};
use buildwhy::render::{self, Block, Format};
use buildwhy::timing::{self, TimeReport};
use buildwhy::{deps, explain, make, ninja, ninja_log, record, trace};

/// Explains why a CMake build (Ninja or Make) rebuilds, where the time goes,
/// and which headers cost the most. Point it at an existing build directory.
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
    /// CMake build directory. Tries `.` and then `./build`.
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
    /// Run a compile or link command and log how long it took. Used as a
    /// CMake compiler launcher to get build times for Make builds.
    Record {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
}

#[derive(Args, Default)]
struct WhyArgs {
    /// Only look at these targets.
    targets: Vec<String>,
    /// Read saved `ninja -d explain` output instead of running ninja.
    /// Use `-` for stdin. Ninja only.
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
    generator: Generator,
    paths: PathCtx,
    log: Option<BuildLog>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(Command::Record { command }) = &cli.command {
        // Exit codes outside 0..=255 can't be passed on; report a failure.
        return ExitCode::from(u8::try_from(record::run(command)).unwrap_or(1));
    }
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("buildwhy: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    let opts = cli.options;
    let found = build_dir::find(&opts.build_dir)?;
    let build = Build {
        paths: PathCtx::new(found.path.clone(), found.source_dir),
        log: read_log(&found.path, found.generator)?,
        dir: found.path,
        generator: found.generator,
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
        Command::Record { .. } => unreachable!("handled in main"),
    }
    Ok(())
}

fn read_log(build_dir: &Path, generator: Generator) -> Result<Option<BuildLog>, String> {
    let path = build_dir.join(log_name(generator));
    match std::fs::read_to_string(&path) {
        Ok(text) => match generator {
            Generator::Ninja => ninja_log::parse(&text).map(Some),
            Generator::Make => Ok(Some(record::parse(&text))),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn why(build: &Build, opts: &Options, args: &WhyArgs) -> Result<RebuildReport, String> {
    let events = match (&args.explain_log, build.generator) {
        (Some(path), _) if path.as_os_str() == "-" => {
            explain::parse(&std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())?)
        }
        (Some(path), _) => {
            explain::parse(&std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?)
        }
        (None, Generator::Ninja) => explain::parse(&ninja::explain(&opts.ninja, &build.dir, &args.targets)?),
        (None, Generator::Make) => make::explain(&build.dir, &args.targets)?,
    };
    Ok(rebuild::analyze(&events, &build.paths, build.log.as_ref()))
}

fn time(build: &Build, opts: &Options) -> Result<TimeReport, String> {
    match &build.log {
        Some(log) => Ok(timing::analyze(log, opts.top)),
        None if build.generator == Generator::Ninja => Err(format!(
            "no .ninja_log in {}. Build once with ninja first.",
            build.dir.display()
        )),
        None => Err(format!(
            "no {} in {}. Make doesn't record build times, so configure with \
             -DCMAKE_CXX_COMPILER_LAUNCHER=\"buildwhy;record\" \
             -DCMAKE_CXX_LINKER_LAUNCHER=\"buildwhy;record\" (and the same for C) and build again.",
            record::LOG_FILE,
            build.dir.display()
        )),
    }
}

fn header_costs(build: &Build, opts: &Options, args: &HeaderArgs) -> Result<HeaderReport, String> {
    let deps = match build.generator {
        Generator::Ninja => deps::parse(&ninja::deps(&opts.ninja, &build.dir)?),
        Generator::Make => make::deps(&build.dir)?,
    };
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

fn log_name(generator: Generator) -> &'static str {
    match generator {
        Generator::Ninja => ".ninja_log",
        Generator::Make => record::LOG_FILE,
    }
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
