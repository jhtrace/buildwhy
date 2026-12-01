use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde::Serialize;
use serde_json::{Map, Value, json};

use buildwhy::build_dir::{self, Generator};
use buildwhy::build_log::BuildLog;
use buildwhy::deps::DepsEntry;
use buildwhy::fullbuild::{self, FullReport};
use buildwhy::headers::{self, HeaderReport};
use buildwhy::paths::PathCtx;
use buildwhy::rebuild::{self, RebuildReport};
use buildwhy::render::{self, Block, Format};
use buildwhy::schedule::Order;
use buildwhy::targets::Targets;
use buildwhy::timing::{self, TimeReport};
use buildwhy::{
    advice, compdb, deps, duplicates, explain, files, html, includes, make, measure, ninja, ninja_log,
    presets, probe, record, settings, targets, trace,
};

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
    #[arg(short = 'C', long = "build-dir", global = true)]
    build_dir: Option<PathBuf>,
    /// Use the build directory of this CMake preset (configure or build
    /// preset). Run from the directory with CMakePresets.json.
    #[arg(long, global = true, conflicts_with = "build_dir")]
    preset: Option<String>,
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
    /// What bounds a full (from scratch) build, and what would make it
    /// faster, with estimated savings.
    Full(FullArgs),
    /// Which #include lines make the compiler read the most code, and
    /// roughly how long parsing it takes. Runs the preprocessor on every
    /// file in compile_commands.json, so only use it on a build you trust.
    /// Writes nothing.
    Includes(IncludesArgs),
    /// Templates and inline functions that many files compile and the
    /// linker then throws away. Reads the object files with nm, and
    /// compiles a few files again to time code generation, so only use it
    /// on a build you trust. Writes nothing.
    Duplicates(DuplicatesArgs),
    /// Configure a separate build directory with build times turned on,
    /// build it from scratch and show the full-build report. Changes
    /// nothing in the project: the launchers and compile_commands.json are
    /// passed as `-D` options. With `--preset`, uses that configure preset.
    Measure(MeasureArgs),
    /// All reports (the default).
    Report(ReportArgs),
    /// All reports as one HTML page, with a dependency graph, a
    /// timeline of the last build and charts of the costliest headers.
    Html(HtmlArgs),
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

#[derive(Args, Clone)]
struct FullArgs {
    /// Compile a few files again to measure header, precompiled header,
    /// unity build and debug info costs. Needs compile_commands.json
    /// (`-DCMAKE_EXPORT_COMPILE_COMMANDS=ON`). Writes nothing to the build
    /// dir, but runs its compile commands: only use it on a build you trust.
    #[arg(long)]
    probe: bool,
    /// How many of the slowest files to compile again.
    #[arg(long, default_value_t = 8)]
    probe_files: usize,
    /// How many of the targets with the most compile time to check for
    /// precompiled headers and unity builds.
    #[arg(long, default_value_t = 5)]
    probe_targets: usize,
}

impl Default for FullArgs {
    fn default() -> Self {
        FullArgs {
            probe: false,
            probe_files: 8,
            probe_targets: 5,
        }
    }
}

#[derive(Args, Clone)]
struct IncludesArgs {
    /// Files to preprocess at once (default: the number of cores).
    #[arg(short, long)]
    jobs: Option<usize>,
    /// How many files to compile with -fsyntax-only to measure how fast
    /// the compiler parses.
    #[arg(long, default_value_t = 8)]
    timed_files: usize,
}

#[derive(Args, Clone)]
struct DuplicatesArgs {
    /// Object files to read at once (default: the number of cores).
    #[arg(short, long)]
    jobs: Option<usize>,
    /// How many files to compile again to measure how long generating
    /// code takes.
    #[arg(long, default_value_t = 5)]
    timed_files: usize,
}

#[derive(Args)]
struct MeasureArgs {
    /// The project's source directory.
    #[arg(long, default_value = ".")]
    source: PathBuf,
    /// Where to build. Defaults to a directory under ~/.cache/buildwhy.
    /// Emptied first if an earlier `buildwhy measure` made it; any other
    /// directory must be empty or missing.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Parallel jobs for the build (default: one per core, at most one per
    /// 2 GB of free memory).
    #[arg(short, long)]
    jobs: Option<usize>,
    #[command(flatten)]
    full: FullArgs,
    /// Also write the HTML page (into the build directory).
    #[arg(long)]
    html: bool,
    /// Also show which #include lines cost the most (see `buildwhy
    /// includes`).
    #[arg(long)]
    includes: bool,
    /// Also show code the linker throws away (see `buildwhy duplicates`).
    #[arg(long)]
    duplicates: bool,
    /// More options for the configure step, after `--`.
    #[arg(last = true)]
    cmake_args: Vec<String>,
}

#[derive(Args, Default)]
struct ReportArgs {
    #[command(flatten)]
    why: WhyArgs,
    #[command(flatten)]
    headers: HeaderArgs,
    #[command(flatten)]
    full: FullArgs,
}

#[derive(Args)]
struct HtmlArgs {
    #[command(flatten)]
    report: ReportArgs,
    /// Where to write the page. Without it, `buildwhy-report.html` goes in
    /// the current directory, or in the build directory or your home
    /// directory if the current one can't be written.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Open the page in your browser once it is written.
    #[arg(long)]
    open: bool,
    /// Also show which #include lines cost the most. Runs the
    /// preprocessor on every file.
    #[arg(long)]
    includes: bool,
    /// Also show code the linker throws away. Reads every object file.
    #[arg(long)]
    duplicates: bool,
    /// Most object files to show in the graph (the slowest ones).
    #[arg(long, default_value_t = 400)]
    graph_objects: usize,
    /// Most headers to show in the graph (the costliest ones).
    #[arg(long, default_value_t = 60)]
    graph_headers: usize,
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
            // Errors can quote preset names and file names from the build.
            eprintln!("buildwhy: {}", render::clean(&e));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), String> {
    let opts = cli.options;
    if let Some(Command::Measure(args)) = &cli.command {
        return measure_build(&opts, args);
    }
    let dir = match (&opts.preset, &opts.build_dir) {
        (Some(name), _) => presets::binary_dir(Path::new("."), name)?,
        (None, Some(dir)) => dir.clone(),
        (None, None) => PathBuf::from("."),
    };
    let build = open_build(&dir)?;

    match cli.command.unwrap_or(Command::Report(ReportArgs::default())) {
        Command::Why(args) => {
            let report = why(&build, &opts, &args)?;
            print_report(opts.format, &report, rebuild::to_blocks(&report, args.verbose));
        }
        Command::Time => {
            let report = time(&build, &opts)?;
            print_report(opts.format, &report, timing::to_blocks(&report));
        }
        Command::Full(args) => {
            let report = full(&build, &opts, &args)?;
            print_report(opts.format, &report, fullbuild::to_blocks(&report));
        }
        Command::Headers(args) => {
            let report = header_costs(&build, &opts, &args)?;
            print_report(opts.format, &report, headers::to_blocks(&report));
        }
        Command::Report(args) => {
            let reports = all_reports(&build, &opts, &args);
            match opts.format {
                Format::Json => print_json(&Value::Object(reports_json(&build, &reports))),
                _ => {
                    let blocks = reports_blocks(&build, &reports, args.why.verbose);
                    print!("{}", render::render(&blocks, opts.format));
                }
            }
        }
        Command::Includes(args) => {
            let report = include_costs(&build, &opts, &args)?;
            print_report(opts.format, &report, includes::to_blocks(&report));
        }
        Command::Duplicates(args) => {
            let report = duplicate_code(&build, &opts, &args)?;
            print_report(opts.format, &report, duplicates::to_blocks(&report));
        }
        Command::Html(args) => html_report(&build, &opts, &args)?,
        Command::Record { .. } => unreachable!("handled in main"),
        Command::Measure(_) => unreachable!("handled above"),
    }
    Ok(())
}

fn open_build(dir: &Path) -> Result<Build, String> {
    let found = build_dir::find(dir)?;
    Ok(Build {
        paths: PathCtx::new(found.path.clone(), found.source_dir),
        log: read_log(&found.path, found.generator)?,
        dir: found.path,
        generator: found.generator,
    })
}

fn measure_build(opts: &Options, args: &MeasureArgs) -> Result<(), String> {
    if opts.build_dir.is_some() {
        return Err("measure makes its own build directory; use --out instead of -C.".into());
    }
    let jobs = args.jobs.unwrap_or_else(measure::default_jobs);
    let measured = measure::run(&measure::Options {
        source: &args.source,
        preset: opts.preset.as_deref(),
        out: args.out.as_deref(),
        jobs,
        cmake_args: &args.cmake_args,
    })?;
    let dir = measured.dir;
    // When the build failed part way, the report covers what was built
    // before that, and the build's error is what counts.
    let failed = |e: String| measured.build_error.clone().unwrap_or(e);
    if measured.build_error.is_some() {
        eprintln!("buildwhy: the build failed; reporting on the steps that finished");
    }
    let build = open_build(&dir).map_err(failed)?;
    // Saved reports and the page say so too, not only the terminal.
    let mark_failed = |report: &mut Result<FullReport, String>| {
        if let (Ok(report), Some(e)) = (report.as_mut(), &measured.build_error) {
            report.notes.insert(
                0,
                format!("The build failed, so this covers only the steps that finished: {e}"),
            );
        }
    };
    let include_args = IncludesArgs {
        jobs: Some(jobs),
        timed_files: 8,
    };
    let duplicate_args = DuplicatesArgs {
        jobs: Some(jobs),
        timed_files: 5,
    };
    let includes = || args.includes.then(|| include_costs(&build, opts, &include_args));
    let duplicates = || {
        args.duplicates
            .then(|| duplicate_code(&build, opts, &duplicate_args))
    };
    if args.html {
        let report = ReportArgs {
            full: args.full.clone(),
            ..ReportArgs::default()
        };
        let mut reports = all_reports(&build, opts, &report);
        mark_failed(&mut reports.full);
        reports.includes = includes();
        reports.duplicates = duplicates();
        print_measured(
            opts.format,
            &reports.full,
            reports.includes.as_ref(),
            reports.duplicates.as_ref(),
        );
        let limits = html::Limits {
            objects: 400,
            headers: 60,
            include_system: false,
        };
        let page = dir.join(html::DEFAULT_NAME);
        let page = write_page(&build, opts, &reports, &limits, Some(&page), false).map_err(failed)?;
        // stdout holds only the report.
        eprintln!("buildwhy: wrote {}", render::clean(&page.display().to_string()));
    } else {
        let mut report = full(&build, opts, &args.full);
        mark_failed(&mut report);
        let (includes, duplicates) = (includes(), duplicates());
        print_measured(opts.format, &report, includes.as_ref(), duplicates.as_ref());
        report.map_err(failed)?;
    }
    let shown = render::clean(&dir.display().to_string());
    let quoted = shown.replace('\'', "'\\''");
    eprintln!("buildwhy: the build is in {shown}. Delete it when you're done: rm -rf '{quoted}'");
    match measured.build_error {
        Some(e) => Err(format!(
            "{e} The report above covers only the steps that finished."
        )),
        None => Ok(()),
    }
}

/// The reports `measure` prints: the full build, and what else was asked
/// for. With JSON and more than one report, one object holding them, so
/// the output stays a single JSON document.
fn print_measured(
    format: Format,
    full: &Result<FullReport, String>,
    include_costs: Option<&Result<includes::IncludeReport, String>>,
    duplicate_code: Option<&Result<duplicates::DuplicateReport, String>>,
) {
    fn value(result: &Result<impl Serialize, String>) -> Value {
        match result {
            Ok(report) => json!(report),
            Err(e) => json!({ "error": e }),
        }
    }
    if include_costs.is_none() && duplicate_code.is_none() {
        if let Ok(full) = full {
            print_report(format, full, fullbuild::to_blocks(full));
        }
        return;
    }
    if format == Format::Json {
        let mut json = Map::new();
        json.insert("full".into(), value(full));
        if let Some(r) = include_costs {
            json.insert("includes".into(), value(r));
        }
        if let Some(r) = duplicate_code {
            json.insert("duplicates".into(), value(r));
        }
        print_json(&Value::Object(json));
        return;
    }
    if let Ok(full) = full {
        print_report(format, full, fullbuild::to_blocks(full));
    }
    match include_costs {
        Some(Ok(report)) => print_report(format, report, includes::to_blocks(report)),
        Some(Err(e)) => eprintln!("buildwhy: {}", render::clean(e)),
        None => {}
    }
    match duplicate_code {
        Some(Ok(report)) => print_report(format, report, duplicates::to_blocks(report)),
        Some(Err(e)) => eprintln!("buildwhy: {}", render::clean(e)),
        None => {}
    }
}

fn read_log(build_dir: &Path, generator: Generator) -> Result<Option<BuildLog>, String> {
    let path = build_dir.join(log_name(generator));
    match files::read(&path) {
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

fn full(build: &Build, opts: &Options, args: &FullArgs) -> Result<FullReport, String> {
    time(build, opts)?;
    let log = build.log.as_ref().ok_or("no build log")?;
    let (order, targets) = read_targets(build);
    let compiles = compdb::read(&build.dir)?;
    let settings = settings::read(&build.dir, compiles.as_deref());
    let deps: HashMap<String, HashSet<PathBuf>> = read_deps(build, opts)
        .unwrap_or_default()
        .into_iter()
        .filter(|d| buildwhy::paths::step_kind(&d.output) == buildwhy::paths::StepKind::Compile)
        .map(|d| {
            let abs = d.deps.iter().map(|p| build.paths.abs(p)).collect();
            (d.output, abs)
        })
        .collect();

    let probe = if args.probe {
        let Some(list) = &compiles else {
            return Err(format!(
                "--probe needs {} in {}. Configure with -DCMAKE_EXPORT_COMPILE_COMMANDS=ON.",
                compdb::FILE,
                build.dir.display()
            ));
        };
        let compiler = settings
            .compiler
            .as_ref()
            .map_or(buildwhy::settings::CompilerKind::Other, |c| c.kind);
        let input = probe::Input {
            compiles: list,
            compiler,
            log_ms: &log.latest_durations(),
            deps: &deps,
            ctx: &build.paths,
        };
        let options = probe::Options {
            files: args.probe_files,
            targets: args.probe_targets,
        };
        Some(probe::run(&input, &options)?)
    } else {
        None
    };
    Ok(fullbuild::analyze(fullbuild::Input {
        log,
        targets: targets.as_ref().ok(),
        order,
        objects_in_build: compiles.as_ref().map_or(0, Vec::len).max(deps.len()),
        settings,
        probe,
    }))
}

fn read_targets(build: &Build) -> (Order, Result<Targets, String>) {
    match build.generator {
        Generator::Make => (Order::Make, make::targets(&build.dir)),
        Generator::Ninja => (
            Order::Ninja,
            targets::read_build_ninja(&build.dir.join("build.ninja")),
        ),
    }
}

fn include_costs(
    build: &Build,
    opts: &Options,
    args: &IncludesArgs,
) -> Result<includes::IncludeReport, String> {
    let Some(compiles) = compdb::read(&build.dir)? else {
        return Err(format!(
            "this needs {} in {}. Configure with -DCMAKE_EXPORT_COMPILE_COMMANDS=ON (it doesn't \
             change what gets built), or run `buildwhy measure --includes`, which builds in a \
             separate directory.",
            compdb::FILE,
            build.dir.display()
        ));
    };
    if settings::compiler(&build.dir).is_some_and(|c| c.kind == settings::CompilerKind::Other) {
        return Err("this needs GCC or clang.".into());
    }
    let options = includes::Options {
        jobs: args
            .jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get())),
        top: opts.top,
        samples: args.timed_files,
    };
    // With a build log, the lines are also priced in wall time.
    let replay = build.log.as_ref().and_then(|log| {
        let (order, targets) = read_targets(build);
        targets.ok().map(|t| fullbuild::replay(log, t, order))
    });
    Ok(includes::run(&compiles, &build.paths, &options, replay.as_ref()))
}

fn duplicate_code(
    build: &Build,
    opts: &Options,
    args: &DuplicatesArgs,
) -> Result<duplicates::DuplicateReport, String> {
    let Some(compiles) = compdb::read(&build.dir)? else {
        return Err(format!(
            "this needs {} in {}. Configure with -DCMAKE_EXPORT_COMPILE_COMMANDS=ON (it doesn't \
             change what gets built), or run `buildwhy measure --duplicates`, which builds in a \
             separate directory.",
            compdb::FILE,
            build.dir.display()
        ));
    };
    let options = duplicates::Options {
        jobs: args
            .jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get())),
        top: opts.top,
        samples: args.timed_files,
    };
    let durations = build
        .log
        .as_ref()
        .map(BuildLog::latest_durations)
        .unwrap_or_default();
    let replay = build.log.as_ref().and_then(|log| {
        let (order, targets) = read_targets(build);
        targets.ok().map(|t| fullbuild::replay(log, t, order))
    });
    Ok(duplicates::run(
        &compiles,
        &build.dir,
        &options,
        &durations,
        replay.as_ref(),
    ))
}

fn read_deps(build: &Build, opts: &Options) -> Result<Vec<DepsEntry>, String> {
    match build.generator {
        Generator::Ninja => Ok(deps::parse(&ninja::deps(&opts.ninja, &build.dir)?)),
        Generator::Make => make::deps(&build.dir),
    }
}

fn header_costs(build: &Build, opts: &Options, args: &HeaderArgs) -> Result<HeaderReport, String> {
    let deps = read_deps(build, opts)?;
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

/// The results of all the reports. If one fails (say there is no
/// .ninja_log yet), the others are still there.
struct Reports {
    rebuild: Result<RebuildReport, String>,
    time: Result<TimeReport, String>,
    headers: Result<HeaderReport, String>,
    full: Result<FullReport, String>,
    /// Only when asked for: it runs the preprocessor on every file.
    includes: Option<Result<includes::IncludeReport, String>>,
    /// Only when asked for: it reads every object file.
    duplicates: Option<Result<duplicates::DuplicateReport, String>>,
}

fn all_reports(build: &Build, opts: &Options, args: &ReportArgs) -> Reports {
    Reports {
        rebuild: why(build, opts, &args.why),
        time: time(build, opts),
        headers: header_costs(build, opts, &args.headers),
        full: full(build, opts, &args.full),
        includes: None,
        duplicates: None,
    }
}

/// All the reports as one JSON object, with an `error` field in place of
/// a report that failed.
fn reports_json(build: &Build, r: &Reports) -> Map<String, Value> {
    fn value(result: &Result<impl Serialize, String>) -> Value {
        match result {
            Ok(report) => json!(report),
            Err(e) => json!({ "error": e }),
        }
    }
    let mut json = Map::new();
    json.insert("build_dir".into(), json!(build.dir));
    let generator = match build.generator {
        Generator::Ninja => "ninja",
        Generator::Make => "make",
    };
    json.insert("generator".into(), json!(generator));
    json.insert("rebuild".into(), value(&r.rebuild));
    json.insert("time".into(), value(&r.time));
    json.insert("headers".into(), value(&r.headers));
    json.insert("full".into(), value(&r.full));
    if let Some(duplicates) = &r.duplicates {
        json.insert("duplicates".into(), value(duplicates));
    }
    if let Some(includes) = &r.includes {
        json.insert("includes".into(), value(includes));
    }
    json.insert("advice".into(), json!(advice_for(build, r)));
    json
}

fn reports_blocks(build: &Build, r: &Reports, verbose: bool) -> Vec<Block> {
    let mut blocks = vec![Block::Title(format!("buildwhy report: {}", build.dir.display()))];
    let mut add = |name: &str, result: Result<Vec<Block>, &String>| match result {
        Ok(section) => blocks.extend(section),
        Err(e) => blocks.push(Block::Para(format!("({name}: {e})"))),
    };
    add(
        "rebuild",
        r.rebuild.as_ref().map(|r| rebuild::to_blocks(r, verbose)),
    );
    add("time", r.time.as_ref().map(timing::to_blocks));
    add("headers", r.headers.as_ref().map(headers::to_blocks));
    add("full build", r.full.as_ref().map(fullbuild::to_blocks));
    if let Some(includes) = &r.includes {
        add("includes", includes.as_ref().map(includes::to_blocks));
    }
    if let Some(duplicates) = &r.duplicates {
        add("duplicates", duplicates.as_ref().map(duplicates::to_blocks));
    }
    blocks.extend(advice::to_blocks(&advice_for(build, r)));
    blocks
}

fn advice_for(build: &Build, r: &Reports) -> Vec<advice::Advice> {
    advice::suggest(
        r.time.as_ref().ok(),
        r.headers.as_ref().ok(),
        build.generator == Generator::Make,
    )
}

fn html_report(build: &Build, opts: &Options, args: &HtmlArgs) -> Result<(), String> {
    let mut reports = all_reports(build, opts, &args.report);
    if args.includes {
        let include_args = IncludesArgs {
            jobs: None,
            timed_files: 8,
        };
        reports.includes = Some(include_costs(build, opts, &include_args));
    }
    if args.duplicates {
        let duplicate_args = DuplicatesArgs {
            jobs: None,
            timed_files: 5,
        };
        reports.duplicates = Some(duplicate_code(build, opts, &duplicate_args));
    }
    let limits = html::Limits {
        objects: args.graph_objects,
        headers: args.graph_headers,
        include_system: args.report.headers.system,
    };
    let path = write_page(build, opts, &reports, &limits, args.output.as_deref(), args.open)?;
    println!("Wrote {}", render::clean(&path.display().to_string()));
    Ok(())
}

/// Builds the page, writes it, and returns its full path.
fn write_page(
    build: &Build,
    opts: &Options,
    reports: &Reports,
    limits: &html::Limits,
    output: Option<&Path>,
    open: bool,
) -> Result<PathBuf, String> {
    // Already read once for the headers report; a failure shows up there.
    let deps = read_deps(build, opts).unwrap_or_default();
    let graph = html::graph(
        &deps,
        build.log.as_ref(),
        reports.rebuild.as_ref().ok(),
        &build.paths,
        limits,
    );
    let timeline = build.log.as_ref().map(html::timeline).unwrap_or_default();

    let mut data = reports_json(build, reports);
    data.insert("graph".into(), json!(graph));
    data.insert("timeline".into(), json!(timeline));
    let page = html::page(&Value::Object(data));
    let path = match output {
        Some(path) => {
            html::save(&page, path, false).map_err(|e| format!("{}: {e}", path.display()))?;
            path.to_path_buf()
        }
        None => save_somewhere(&page, &build.dir)?,
    };
    let path = std::path::absolute(&path).unwrap_or(path);
    if open && let Err(e) = html::open_in_browser(&path) {
        eprintln!("Couldn't open a browser: {e}");
    }
    Ok(path)
}

/// Writes the page to the first default place that works, and says why
/// the ones before it didn't.
fn save_somewhere(page: &str, build_dir: &Path) -> Result<PathBuf, String> {
    let mut failures: Vec<String> = Vec::new();
    for place in html::default_places(build_dir) {
        match html::save(page, &place, true) {
            Ok(()) => {
                for failure in &failures {
                    eprintln!("Couldn't write {}", render::clean(failure));
                }
                return Ok(place);
            }
            Err(e) => failures.push(format!("{}: {e}", place.display())),
        }
    }
    Err(format!(
        "couldn't write the page anywhere ({}). Pick a place with -o.",
        failures.join("; ")
    ))
}
