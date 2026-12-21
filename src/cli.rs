//! Command line (SPEC.md section 4): parsing, logging, and running the commands.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use tracing::{info, warn};

use crate::experiment::{self, Build, Experiment, Invalid};
use crate::ledger::{Ledger, QueryLine, Record};
use crate::qdrant::{Endpoint, Qdrant};
use crate::source::{self, CorpusInfo, PointId, Query};
use crate::{ingest, measure, report, score};

#[derive(Debug, Parser)]
#[command(
    name = "jingra",
    about = "Measure recall against speed for Qdrant collections and query settings"
)]
struct Cli {
    /// Log level: error, warn, info, debug or trace (default info, or RUST_LOG if set).
    #[arg(long, global = true, value_parser = ["error", "warn", "info", "debug", "trace"])]
    log_level: Option<String>,
    /// Same as --log-level debug.
    #[arg(short, long, global = true)]
    verbose: bool,
    /// Per-module log levels, e.g. "info,jingra::ingest=debug".
    #[arg(long, global = true)]
    log_filter: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate the experiment file without contacting Qdrant.
    Check(Common),
    /// Create each build's collection and upload the corpus.
    Ingest(Common),
    /// Run the queries against each build and store the results.
    Measure(WithRun),
    /// Ingest then measure, one build at a time.
    Run(WithRun),
    /// Write results.csv, summary.md and charts from stored results.
    Report(ReportArgs),
}

#[derive(Debug, Args)]
struct Common {
    /// The experiment file.
    experiment: PathBuf,
    /// Apply the named profile from the file.
    #[arg(long)]
    profile: Option<String>,
    /// Only these builds (repeatable). Default: all.
    #[arg(long = "build", value_name = "NAME")]
    builds: Vec<String>,
}

#[derive(Debug, Args)]
struct WithRun {
    #[command(flatten)]
    common: Common,
    /// Run id for the results (default: the experiment name).
    #[arg(long)]
    run: Option<String>,
}

#[derive(Debug, Args)]
struct ReportArgs {
    #[command(flatten)]
    common: Common,
    /// Run id to report on (default: the experiment name).
    #[arg(long)]
    run: Option<String>,
    /// Output folder (default: report.out from the file).
    #[arg(long)]
    out: Option<PathBuf>,
}

/// Parses arguments, sets up logging, runs the command, and maps the outcome to an exit code
/// (0 success, 1 failure, 2 invalid experiment file or command line).
pub fn main() -> ExitCode {
    let version = crate::version();
    let matches = Cli::command()
        .version(version.clone().leak() as &'static str)
        .get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    init_logging(&cli);
    info!("jingra {version}");

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("cannot start the async runtime: {e}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(dispatch(cli.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.downcast_ref::<Invalid>().is_some() => {
            tracing::error!("{e}");
            ExitCode::from(2)
        }
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::from(1)
        }
    }
}

fn init_logging(cli: &Cli) {
    use tracing_subscriber::EnvFilter;
    let filter = if let Some(f) = &cli.log_filter {
        EnvFilter::new(f)
    } else if cli.verbose {
        EnvFilter::new("debug")
    } else if let Some(level) = &cli.log_level {
        EnvFilter::new(level)
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .try_init();
}

async fn dispatch(command: Command) -> anyhow::Result<()> {
    match command {
        Command::Check(c) => check(&c),
        Command::Ingest(c) => {
            let exp = load(&c)?;
            let builds = select(&exp, &c.builds)?;
            let corpus = open_corpus(&exp).await?;
            let qdrant = connect(&exp).await?;
            for build in builds {
                ingest::ingest(&exp, build, &qdrant, &corpus.0, &corpus.1).await?;
            }
            Ok(())
        }
        Command::Measure(w) => run_builds(&w, false).await,
        Command::Run(w) => run_builds(&w, true).await,
        Command::Report(r) => report_cmd(&r).await,
    }
}

fn load(c: &Common) -> anyhow::Result<Experiment> {
    Ok(experiment::load(&c.experiment, c.profile.as_deref())?)
}

fn select<'a>(exp: &'a Experiment, names: &[String]) -> anyhow::Result<Vec<&'a Build>> {
    exp.select_builds(names).map_err(|message| {
        anyhow::Error::new(Invalid {
            file: PathBuf::from("--build"),
            problems: vec![experiment::Problem {
                path: String::new(),
                message,
            }],
        })
    })
}

fn check(c: &Common) -> anyhow::Result<()> {
    let exp = load(c)?;
    let builds = select(&exp, &c.builds)?;
    let mut total = 0;
    for build in &builds {
        let n = exp.settings_for(build).len();
        total += n;
        info!(
            "build {}: {n} setting(s), collection {}",
            build.name,
            exp.collection_name(build)
        );
    }
    info!(
        "{} is valid: {} build(s), {total} setting(s) to measure",
        c.experiment.display(),
        builds.len()
    );
    Ok(())
}

/// SPEC 4.1 step 1: find and read the corpus before Qdrant is contacted.
async fn open_corpus(exp: &Experiment) -> anyhow::Result<(Vec<PathBuf>, CorpusInfo)> {
    let files = source::resolve(&exp.corpus.location)
        .await
        .context("corpus")?;
    let spec = exp.corpus.clone();
    let scan = files.clone();
    let info = tokio::task::spawn_blocking(move || source::inspect_corpus(&scan, &spec))
        .await?
        .context("corpus")?;
    info!(
        "corpus: {} vectors of dimension {} in {} file(s)",
        info.rows,
        info.dimension,
        files.len()
    );
    Ok((files, info))
}

async fn connect(exp: &Experiment) -> anyhow::Result<Qdrant> {
    let endpoint = Endpoint::from_env(exp)?;
    let qdrant = Qdrant::connect(&endpoint, exp.measure.timeout).await?;
    let version = qdrant.version().await?;
    info!("Qdrant {version} at {}", endpoint.rest_url);
    if let Some(expected) = &exp.qdrant.version
        && expected.trim_start_matches('v') != version.trim_start_matches('v')
    {
        warn!("the experiment expects Qdrant {expected} but the server is {version}");
    }
    Ok(qdrant)
}

async fn run_builds(w: &WithRun, with_ingest: bool) -> anyhow::Result<()> {
    let exp = load(&w.common)?;
    let builds = select(&exp, &w.common.builds)?;
    let run = w.run.clone().unwrap_or_else(|| exp.name.clone());
    let ledger = Ledger::open(&exp.results, &exp.base_dir)?;

    let (files, info) = open_corpus(&exp).await?;
    let query_files = source::resolve(&exp.queries.location)
        .await
        .context("queries")?;
    let qspec = exp.queries.clone();
    let dimension = info.dimension;
    let queries =
        tokio::task::spawn_blocking(move || source::load_queries(&query_files, &qspec, dimension))
            .await?
            .context("queries")?;
    info!("queries: {}", queries.len());

    let qdrant = connect(&exp).await?;
    let qdrant_version = qdrant.version().await.ok();

    for build in builds {
        if with_ingest {
            ingest::ingest(&exp, build, &qdrant, &files, &info).await?;
        }
        measure_build(
            &exp,
            build,
            &qdrant,
            &queries,
            &info,
            &ledger,
            &run,
            qdrant_version.clone(),
        )
        .await?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn measure_build(
    exp: &Experiment,
    build: &Build,
    qdrant: &Qdrant,
    queries: &[Query],
    info: &CorpusInfo,
    ledger: &Ledger,
    run: &str,
    qdrant_version: Option<String>,
) -> anyhow::Result<()> {
    let collection = exp.collection_name(build);
    if !qdrant.collection_exists(&collection).await? {
        bail!(
            "collection {collection} for build {} does not exist; run `jingra ingest` first",
            build.name
        );
    }
    let state = qdrant.state(&collection).await?;
    if state.points != info.rows {
        bail!(
            "collection {collection} holds {} points but the corpus has {}; run `jingra ingest` again",
            state.points,
            info.rows
        );
    }

    if state.indexed_vectors < state.points {
        warn!(
            "collection {collection}: {} of {} vectors are in an HNSW index; the rest are searched by \
             brute force (segments below Qdrant's indexing_threshold), so hnsw settings only partly apply. \
             Set `collection: {{ optimizers_config: {{ indexing_threshold: 1 }} }}` on the build to index everything.",
            state.indexed_vectors, state.points
        );
    }

    let truth: Vec<&[PointId]> = queries.iter().map(|q| q.truth.as_slice()).collect();
    let settings = exp.settings_for(build);
    info!(
        "build {}: measuring {} setting(s)",
        build.name,
        settings.len()
    );
    let started = Instant::now();
    for setting in &settings {
        let label = setting.label();
        let m = measure::measure(
            qdrant,
            &collection,
            queries,
            setting,
            &exp.measure,
            exp.ingest.retries,
        )
        .await?;
        let s = score::score(
            &m.samples,
            &truth,
            setting.top_k as usize,
            m.wall.as_secs_f64(),
        );
        info!(
            "{} | {label} | recall {:.4} | {:.0} QPS | p99 {:.2} ms",
            build.name, s.recall, s.qps, s.client.p99
        );
        let record = Record {
            run: run.to_string(),
            build: build.name.clone(),
            group: build.group.clone(),
            label: label.clone(),
            params: setting.params(),
            top_k: setting.top_k,
            points: info.rows,
            queries: queries.len() as u64,
            rounds: exp.measure.rounds,
            workers: exp.measure.workers as u32,
            recall: s.recall,
            precision: s.precision,
            f1: s.f1,
            mrr: s.mrr,
            qps: s.qps,
            qps_latency_model: s.qps_latency_model,
            client_ms_mean: s.client.mean,
            client_ms_p50: s.client.p50,
            client_ms_p90: s.client.p90,
            client_ms_p95: s.client.p95,
            client_ms_p99: s.client.p99,
            server_ms_mean: s.server.map(|l| l.mean),
            server_ms_p50: s.server.map(|l| l.p50),
            server_ms_p90: s.server.map(|l| l.p90),
            server_ms_p95: s.server.map(|l| l.p95),
            server_ms_p99: s.server.map(|l| l.p99),
            qdrant_version: qdrant_version.clone(),
            jingra_version: crate::version(),
            measured_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        };
        let lines: Option<Vec<QueryLine>> = exp.measure.keep_per_query.then(|| {
            m.samples
                .iter()
                .map(|sample| QueryLine {
                    label: label.clone(),
                    pass: sample.pass,
                    query_id: queries[sample.query].id.to_string(),
                    ids: sample.ids.iter().map(point_id_text).collect(),
                    client_ms: sample.client_ms,
                    server_ms: sample.server_ms,
                })
                .collect()
        });
        ledger.append(&record, lines.as_deref()).await?;
    }
    info!(
        "build {}: done in {:.1}s",
        build.name,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn point_id_text(id: &PointId) -> String {
    match id {
        PointId::Num(n) => n.to_string(),
        PointId::Uuid(u) => u.to_string(),
    }
}

async fn report_cmd(r: &ReportArgs) -> anyhow::Result<()> {
    let exp = load(&r.common)?;
    let builds = select(&exp, &r.common.builds)?;
    let run = r.run.clone().unwrap_or_else(|| exp.name.clone());
    let names: Vec<String> = builds.iter().map(|b| b.name.clone()).collect();
    let selected = if r.common.builds.is_empty() {
        Vec::new()
    } else {
        names.clone()
    };
    let ledger = Ledger::open(&exp.results, &exp.base_dir)?;
    let loaded = ledger.load(&run, &selected).await?;
    if loaded.superseded > 0 {
        info!(
            "{} older result(s) replaced by newer measurements of the same build and setting",
            loaded.superseded
        );
    }
    info!("{} result(s) for run {run}", loaded.records.len());
    let out = r.out.clone().unwrap_or_else(|| exp.report.out.clone());
    let input = report::ReportInput {
        records: &loaded.records,
        build_order: &names,
        title: exp.report.title.as_deref(),
        target_recall: exp.report.target_recall,
        charts: exp.report.charts,
    };
    let written = report::write(&input, &out)?;
    info!("wrote {} file(s) to {}", written.files.len(), out.display());
    Ok(())
}
