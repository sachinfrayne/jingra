//! `report` outputs (SPEC.md section 4.4): results.csv, summary.md and charts.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Context;
use plotters::coord::Shift;
use plotters::coord::ranged1d::{AsRangedCoord, ValueFormatter};
use plotters::prelude::*;
use plotters::style::text_anchor::{HPos, Pos, VPos};

use crate::ledger::Record;

/// What the report needs besides the records.
#[derive(Debug, Clone)]
pub struct ReportInput<'a> {
    pub records: &'a [Record],
    /// Build names in experiment-file order (rows and series follow it).
    pub build_order: &'a [String],
    pub title: Option<&'a str>,
    pub target_recall: f64,
    pub charts: bool,
}

/// Files written, relative to the output folder, for logging.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Written {
    pub files: Vec<String>,
}

/// Column order of results.csv (SPEC.md section 6).
pub const CSV_COLUMNS: [&str; 25] = [
    "run",
    "build",
    "group",
    "label",
    "top_k",
    "points",
    "queries",
    "recall",
    "precision",
    "f1",
    "mrr",
    "qps",
    "qps_latency_model",
    "client_ms_mean",
    "client_ms_p50",
    "client_ms_p90",
    "client_ms_p95",
    "client_ms_p99",
    "server_ms_mean",
    "server_ms_p50",
    "server_ms_p90",
    "server_ms_p95",
    "server_ms_p99",
    "qdrant_version",
    "measured_at",
];

const BASELINE: &str = "baseline";
const PNG_SIZE: (u32, u32) = (1600, 1000);
const SVG_SIZE: (u32, u32) = (1000, 625);
const FONT_FAMILY: &str = "sans-serif";

/// Writes everything into `out` (created if missing).
pub fn write(input: &ReportInput, out: &Path) -> anyhow::Result<Written> {
    std::fs::create_dir_all(out).with_context(|| format!("creating {}", out.display()))?;
    let mut written = Written::default();

    let builds = ordered_builds(input.records, input.build_order);
    let all: Vec<&Record> = input.records.iter().collect();

    write_csv(&out.join("results.csv"), &sorted_rows(&all, &builds))?;
    written.files.push("results.csv".into());

    let summary = out.join("summary.md");
    std::fs::write(&summary, summary_markdown(input, &builds))
        .with_context(|| format!("writing {}", summary.display()))?;
    written.files.push("summary.md".into());

    let charts = input.charts && charts_possible();
    if charts {
        write_charts(out, "", &all, &builds, input, &mut written)?;
    }

    for group in groups(input.records) {
        let dir_name = safe_dir_name(&group);
        let dir = out.join(&dir_name);
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let members: Vec<&Record> = input
            .records
            .iter()
            .filter(|r| matches!(r.group.as_deref(), Some(g) if g == group || g == BASELINE))
            .collect();
        let group_builds: Vec<String> = builds
            .iter()
            .filter(|b| members.iter().any(|r| &r.build == *b))
            .cloned()
            .collect();
        write_csv(
            &dir.join("results.csv"),
            &sorted_rows(&members, &group_builds),
        )?;
        written.files.push(format!("{dir_name}/results.csv"));
        if charts {
            let prefix = format!("{dir_name}/");
            write_charts(&dir, &prefix, &members, &group_builds, input, &mut written)?;
        }
    }

    Ok(written)
}

/// Indices of the Pareto frontier of `points` (x = recall, higher better; y higher better if
/// `y_higher_better`, else lower better), sorted by x. A point is on the frontier if no other
/// point is at least as good on both axes and strictly better on one.
pub fn pareto(points: &[(f64, f64)], y_higher_better: bool) -> Vec<usize> {
    // Flip y so that higher is always better.
    let norm = |i: usize| {
        let (x, y) = points[i];
        (x, if y_higher_better { y } else { -y })
    };
    let valid: Vec<usize> = (0..points.len())
        .filter(|&i| !points[i].0.is_nan() && !points[i].1.is_nan())
        .collect();
    let mut front = Vec::new();
    for &i in &valid {
        let (xi, yi) = norm(i);
        let beaten = valid.iter().any(|&j| {
            if i == j {
                return false;
            }
            let (xj, yj) = norm(j);
            let dominates = xj >= xi && yj >= yi && (xj > xi || yj > yi);
            // Identical points: keep only the first.
            let earlier_twin = j < i && xj == xi && yj == yi;
            dominates || earlier_twin
        });
        if !beaten {
            front.push(i);
        }
    }
    front.sort_by(|&a, &b| points[a].0.total_cmp(&points[b].0).then(a.cmp(&b)));
    front
}

/// Builds in `build_order` that have records, then any other builds alphabetically.
fn ordered_builds(records: &[Record], build_order: &[String]) -> Vec<String> {
    let present: BTreeSet<&str> = records.iter().map(|r| r.build.as_str()).collect();
    let mut out: Vec<String> = Vec::new();
    for b in build_order {
        if present.contains(b.as_str()) && !out.contains(b) {
            out.push(b.clone());
        }
    }
    for b in present {
        if !out.iter().any(|o| o == b) {
            out.push(b.to_string());
        }
    }
    out
}

fn build_index(builds: &[String], build: &str) -> usize {
    builds
        .iter()
        .position(|b| b == build)
        .unwrap_or(builds.len())
}

fn sorted_rows<'a>(records: &[&'a Record], builds: &[String]) -> Vec<&'a Record> {
    let mut rows: Vec<&Record> = records.to_vec();
    rows.sort_by(|a, b| {
        build_index(builds, &a.build)
            .cmp(&build_index(builds, &b.build))
            .then(a.recall.total_cmp(&b.recall))
            .then(a.label.cmp(&b.label))
    });
    rows
}

/// Distinct non-baseline groups, alphabetically.
fn groups(records: &[Record]) -> Vec<String> {
    let set: BTreeSet<&str> = records
        .iter()
        .filter_map(|r| r.group.as_deref())
        .filter(|g| *g != BASELINE)
        .collect();
    set.into_iter().map(str::to_string).collect()
}

/// Keeps group folder names inside the output folder.
fn safe_dir_name(group: &str) -> String {
    let cleaned: String = group
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        format!("group{}", "_".repeat(cleaned.len().max(1)))
    } else {
        cleaned
    }
}

fn opt_f(v: Option<f64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

fn csv_row(r: &Record) -> Vec<String> {
    vec![
        r.run.clone(),
        r.build.clone(),
        r.group.clone().unwrap_or_default(),
        r.label.clone(),
        r.top_k.to_string(),
        r.points.to_string(),
        r.queries.to_string(),
        r.recall.to_string(),
        r.precision.to_string(),
        r.f1.to_string(),
        r.mrr.to_string(),
        r.qps.to_string(),
        r.qps_latency_model.to_string(),
        r.client_ms_mean.to_string(),
        r.client_ms_p50.to_string(),
        r.client_ms_p90.to_string(),
        r.client_ms_p95.to_string(),
        r.client_ms_p99.to_string(),
        opt_f(r.server_ms_mean),
        opt_f(r.server_ms_p50),
        opt_f(r.server_ms_p90),
        opt_f(r.server_ms_p95),
        opt_f(r.server_ms_p99),
        r.qdrant_version.clone().unwrap_or_default(),
        r.measured_at.clone(),
    ]
}

fn write_csv(path: &Path, rows: &[&Record]) -> anyhow::Result<()> {
    let ctx = || format!("writing {}", path.display());
    let mut w = csv::Writer::from_path(path).with_context(ctx)?;
    w.write_record(CSV_COLUMNS).with_context(ctx)?;
    for r in rows {
        w.write_record(csv_row(r)).with_context(ctx)?;
    }
    w.flush().with_context(ctx)?;
    Ok(())
}

/// Whole number with thousands separators, like 12,345.
fn thousands(v: f64) -> String {
    let s = format!("{:.0}", v.abs());
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0.0 && out.chars().any(|c| c != '0' && c != ',') {
        out.insert(0, '-');
    }
    out
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn summary_markdown(input: &ReportInput, builds: &[String]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "# {}\n", input.title.unwrap_or("Report"));
    let _ = writeln!(
        s,
        "Target recall: {}. For each build, the fastest setting (highest QPS) that reaches it.\n",
        input.target_recall
    );
    s.push_str(
        "| Build | Group | Points | Best recall | Fastest at target | QPS | p99 client (ms) |\n",
    );
    s.push_str("|---|---|---:|---:|---|---:|---:|\n");
    for b in builds {
        let recs: Vec<&Record> = input.records.iter().filter(|r| &r.build == b).collect();
        let group = recs.iter().find_map(|r| r.group.as_deref()).unwrap_or("");
        let points = recs.iter().map(|r| r.points).max().unwrap_or(0);
        let best = recs
            .iter()
            .map(|r| r.recall)
            .fold(f64::NEG_INFINITY, f64::max);
        let fastest = recs
            .iter()
            .filter(|r| r.recall >= input.target_recall)
            .max_by(|a, b| a.qps.total_cmp(&b.qps));
        let (label, qps, p99) = match fastest {
            Some(r) => (
                md_cell(&r.label),
                thousands(r.qps),
                format!("{:.2}", r.client_ms_p99),
            ),
            None => (
                "not reached".into(),
                "not reached".into(),
                "not reached".into(),
            ),
        };
        let _ = writeln!(
            s,
            "| {} | {} | {} | {:.3} | {} | {} | {} |",
            md_cell(b),
            md_cell(group),
            thousands(points as f64),
            best,
            label,
            qps,
            p99
        );
    }
    s
}

// Charts.

/// Okabe-Ito plus extras, chosen to stay apart for common color vision deficiencies.
const PALETTE: [(u8, u8, u8); 16] = [
    (0, 114, 178),
    (230, 159, 0),
    (0, 158, 115),
    (213, 94, 0),
    (204, 121, 167),
    (86, 180, 233),
    (160, 140, 0),
    (68, 68, 68),
    (136, 34, 85),
    (51, 34, 136),
    (17, 119, 51),
    (153, 153, 51),
    (170, 68, 153),
    (68, 170, 153),
    (204, 102, 119),
    (128, 64, 0),
];

/// Circle, triangle, square, diamond, cross.
const SHAPES: usize = 5;

fn series_color(i: usize) -> RGBColor {
    let (r, g, b) = PALETTE[i % PALETTE.len()];
    RGBColor(r, g, b)
}

fn series_shape(i: usize) -> usize {
    (i / PALETTE.len()) % SHAPES
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Metric {
    Qps,
    P99,
}

impl Metric {
    fn file(self) -> &'static str {
        match self {
            Metric::Qps => "recall_vs_qps",
            Metric::P99 => "recall_vs_p99",
        }
    }
    fn subject(self) -> &'static str {
        match self {
            Metric::Qps => "Recall vs throughput",
            Metric::P99 => "Recall vs p99 latency",
        }
    }
    fn y_desc(self) -> &'static str {
        match self {
            Metric::Qps => "Queries per second",
            Metric::P99 => "p99 latency (ms)",
        }
    }
    fn value(self, r: &Record) -> f64 {
        match self {
            Metric::Qps => r.qps,
            Metric::P99 => r.client_ms_p99,
        }
    }
    fn higher_better(self) -> bool {
        self == Metric::Qps
    }
}

struct Series {
    name: String,
    color: RGBColor,
    shape: usize,
    points: Vec<(f64, f64)>,
    front: Vec<(f64, f64)>,
}

struct ChartData {
    caption: String,
    x_desc: String,
    metric: Metric,
    x_range: (f64, f64),
    y_range: (f64, f64),
    series: Vec<Series>,
}

fn chart_data(
    records: &[&Record],
    builds: &[String],
    title: Option<&str>,
    metric: Metric,
) -> ChartData {
    // Log scale needs positive values.
    let usable = |r: &&&Record| {
        let y = metric.value(r);
        r.recall.is_finite() && y.is_finite() && (metric != Metric::Qps || y > 0.0)
    };
    let mut series = Vec::new();
    for (i, b) in builds.iter().enumerate() {
        let points: Vec<(f64, f64)> = records
            .iter()
            .filter(|r| &r.build == b)
            .filter(usable)
            .map(|r| (r.recall, metric.value(r)))
            .collect();
        let front = pareto(&points, metric.higher_better())
            .into_iter()
            .map(|j| points[j])
            .collect();
        series.push(Series {
            name: b.clone(),
            color: series_color(i),
            shape: series_shape(i),
            points,
            front,
        });
    }

    let all: Vec<(f64, f64)> = series
        .iter()
        .flat_map(|s| s.points.iter().copied())
        .collect();
    let min_x = all.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let x_lo = if min_x.is_finite() {
        (min_x - 0.02).clamp(0.0, 0.98)
    } else {
        0.0
    };
    let (y_min, y_max) = all
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
            (lo.min(p.1), hi.max(p.1))
        });
    let y_range = match metric {
        Metric::Qps if y_min.is_finite() => (y_min / 1.25, (y_max * 1.25).max(y_min / 1.25 * 2.0)),
        Metric::Qps => (1.0, 10.0),
        Metric::P99 if y_max.is_finite() && y_max > 0.0 => (0.0, y_max * 1.08),
        Metric::P99 => (0.0, 1.0),
    };

    let ks: BTreeSet<u64> = records.iter().map(|r| r.top_k).collect();
    let x_desc = match ks.first() {
        Some(k) if ks.len() == 1 => format!("Recall@{k}"),
        _ => "Recall".to_string(),
    };
    let caption = match title {
        Some(t) => format!("{t}: {}", metric.subject()),
        None => metric.subject().to_string(),
    };
    ChartData {
        caption,
        x_desc,
        metric,
        x_range: (x_lo, 1.0),
        y_range,
        series,
    }
}

/// Charts need a font for text layout; warns once per call if none is found.
fn charts_possible() -> bool {
    let ok = font_available();
    if !ok {
        tracing::warn!(
            "no TrueType font found (looked for Arial, Verdana, DejaVu Sans, Liberation Sans, Noto Sans); \
             skipping charts, results.csv and summary.md are still written"
        );
    }
    ok
}

fn write_charts(
    dir: &Path,
    prefix: &str,
    records: &[&Record],
    builds: &[String],
    input: &ReportInput,
    written: &mut Written,
) -> anyhow::Result<()> {
    for metric in [Metric::Qps, Metric::P99] {
        let data = chart_data(records, builds, input.title, metric);

        let svg = dir.join(format!("{}.svg", metric.file()));
        {
            let root = SVGBackend::new(&svg, SVG_SIZE).into_drawing_area();
            draw_chart(&root, &data).with_context(|| format!("drawing {}", svg.display()))?;
            root.present()
                .map_err(|e| anyhow::anyhow!("writing {}: {e}", svg.display()))?;
        }
        written.files.push(format!("{prefix}{}.svg", metric.file()));

        let png = dir.join(format!("{}.png", metric.file()));
        {
            let root = BitMapBackend::new(&png, PNG_SIZE).into_drawing_area();
            draw_chart(&root, &data).with_context(|| format!("drawing {}", png.display()))?;
            root.present()
                .map_err(|e| anyhow::anyhow!("writing {}: {e}", png.display()))?;
        }
        written.files.push(format!("{prefix}{}.png", metric.file()));
    }
    Ok(())
}

/// Draws markers of `shape` (circle, triangle, square, diamond, cross) at `points`. A macro,
/// since each shape is a different element type.
macro_rules! draw_markers {
    ($it:ident => $call:expr, $points:expr, $shape:expr, $r:expr, $style:expr) => {{
        let r: i32 = $r;
        let style: ShapeStyle = $style;
        let pts = $points;
        match $shape % SHAPES {
            0 => {
                let $it = pts.map(|p| EmptyElement::at(p) + Circle::new((0, 0), r, style));
                $call
            }
            1 => {
                let $it =
                    pts.map(|p| EmptyElement::at(p) + TriangleMarker::new((0, 0), r + 1, style));
                $call
            }
            2 => {
                let $it =
                    pts.map(|p| EmptyElement::at(p) + Rectangle::new([(-r, -r), (r, r)], style));
                $call
            }
            3 => {
                let d = r + 1;
                let $it = pts.map(|p| {
                    EmptyElement::at(p)
                        + Polygon::new(vec![(0, -d), (d, 0), (0, d), (-d, 0)], style)
                });
                $call
            }
            _ => {
                let $it =
                    pts.map(|p| EmptyElement::at(p) + Cross::new((0, 0), r, style.stroke_width(2)));
                $call
            }
        }
    }};
}

fn err<E: std::fmt::Display>(e: E) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

fn draw_chart<DB: DrawingBackend>(
    root: &DrawingArea<DB, Shift>,
    data: &ChartData,
) -> anyhow::Result<()> {
    let (w, _) = root.dim_in_pixel();
    // Sizes are given for a 1000 px wide chart and scaled.
    let s = w as f64 / 1000.0;
    let px = |v: f64| (v * s).round() as i32;
    root.fill(&WHITE).map_err(err)?;
    // Top margin: bitmap text is drawn slightly above its anchor.
    let titled = root
        .margin(px(14.0), 0, 0, 0)
        .titled(
            &data.caption,
            (FONT_FAMILY, 26.0 * s).into_font().color(&BLACK),
        )
        .map_err(err)?;
    let (plot_area, legend_area) = titled.split_horizontally((w as f64 * 0.78) as u32);

    match data.metric {
        Metric::Qps => plot(
            &plot_area,
            data,
            (data.y_range.0..data.y_range.1)
                .log_scale()
                .with_key_points(log_ticks(data.y_range.0, data.y_range.1)),
            &|v: &f64| thousands(*v),
            s,
        )?,
        Metric::P99 => plot(
            &plot_area,
            data,
            data.y_range.0..data.y_range.1,
            &|v: &f64| format!("{v}"),
            s,
        )?,
    }

    // Legend in its own panel, so it never covers data.
    let font = (FONT_FAMILY, 15.0 * s).into_font().color(&BLACK);
    let (_, lh) = legend_area.dim_in_pixel();
    let n = data.series.len().max(1) as i32;
    let row = px(26.0).min((lh as i32 - px(40.0)) / n).max(4);
    let mut y = px(40.0);
    for sr in &data.series {
        let name: String = if sr.name.chars().count() > 26 {
            let mut t: String = sr.name.chars().take(25).collect();
            t.push_str("...");
            t
        } else {
            sr.name.clone()
        };
        legend_area
            .draw(&PathElement::new(
                vec![(px(8.0), y), (px(40.0), y)],
                sr.color.stroke_width(px(3.0) as u32),
            ))
            .map_err(err)?;
        draw_markers!(it => it.into_iter().try_for_each(|e| legend_area.draw(&e)), std::iter::once((px(24.0), y)), sr.shape, px(5.0), sr.color.filled())
            .map_err(err)?;
        legend_area
            .draw(&Text::new(
                name,
                (px(48.0), y),
                font.clone().pos(Pos::new(HPos::Left, VPos::Center)),
            ))
            .map_err(err)?;
        y += row;
    }
    Ok(())
}

/// Tick values for a log axis: 1, 2, 3 and 5 times each power of ten inside `lo..=hi`, or every
/// integer multiple when that gives fewer than three, so even a narrow range gets several labels.
fn log_ticks(lo: f64, hi: f64) -> Vec<f64> {
    if !(lo > 0.0 && hi > lo) {
        return Vec::new();
    }
    let ticks_with = |multiples: &[f64]| {
        let mut ticks = Vec::new();
        let mut decade = 10f64.powi(lo.log10().floor() as i32);
        while decade <= hi {
            for m in multiples {
                let v = decade * m;
                if v >= lo && v <= hi {
                    ticks.push(v);
                }
            }
            decade *= 10.0;
        }
        ticks
    };
    let coarse = ticks_with(&[1.0, 2.0, 3.0, 5.0]);
    if coarse.len() >= 3 {
        coarse
    } else {
        ticks_with(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0])
    }
}

fn plot<DB, Y>(
    area: &DrawingArea<DB, Shift>,
    data: &ChartData,
    y: Y,
    y_fmt: &dyn Fn(&f64) -> String,
    s: f64,
) -> anyhow::Result<()>
where
    DB: DrawingBackend,
    Y: AsRangedCoord<Value = f64>,
    Y::CoordDescType: ValueFormatter<f64>,
{
    let px = |v: f64| (v * s).round() as i32;
    let mut chart = ChartBuilder::on(area)
        .margin(px(12.0))
        .x_label_area_size(px(55.0))
        .y_label_area_size(px(85.0))
        .build_cartesian_2d(data.x_range.0..data.x_range.1, y)
        .map_err(err)?;
    chart
        .configure_mesh()
        .x_desc(data.x_desc.as_str())
        .y_desc(data.metric.y_desc())
        .x_label_formatter(&|v| format!("{v:.2}"))
        .y_label_formatter(y_fmt)
        .label_style((FONT_FAMILY, 14.0 * s).into_font())
        .axis_desc_style((FONT_FAMILY, 18.0 * s).into_font())
        .light_line_style(RGBAColor(0, 0, 0, 0.05))
        .bold_line_style(RGBAColor(0, 0, 0, 0.12))
        .draw()
        .map_err(err)?;

    // Every measurement, faint.
    for sr in &data.series {
        let style = sr.color.mix(0.3).filled();
        draw_markers!(it => chart.draw_series(it).map(|_| ()), sr.points.iter().copied(), sr.shape, px(4.0), style).map_err(err)?;
    }
    // Frontiers on top, bold.
    for sr in &data.series {
        if sr.front.len() > 1 {
            chart
                .draw_series(LineSeries::new(
                    sr.front.iter().copied(),
                    sr.color.stroke_width(px(3.0) as u32),
                ))
                .map_err(err)?;
        }
        let style = sr.color.filled();
        draw_markers!(it => chart.draw_series(it).map(|_| ()), sr.front.iter().copied(), sr.shape, px(5.0), style).map_err(err)?;
    }
    Ok(())
}

/// Registers a system TrueType font for chart text, once. False if none was found.
fn font_available() -> bool {
    static FONT: OnceLock<bool> = OnceLock::new();
    *FONT.get_or_init(|| {
        for path in font_candidates() {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            // plotters keeps a 'static reference; this happens once per process.
            let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
            if plotters::style::register_font(FONT_FAMILY, FontStyle::Normal, bytes).is_ok() {
                tracing::debug!("chart font: {}", path.display());
                return true;
            }
        }
        false
    })
}

fn font_candidates() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = [
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/Library/Fonts/Arial.ttf",
        "/System/Library/Fonts/Supplemental/Verdana.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
    ]
    .iter()
    .map(PathBuf::from)
    .filter(|p| p.is_file())
    .collect();
    let names = [
        "DejaVuSans.ttf",
        "LiberationSans-Regular.ttf",
        "NotoSans-Regular.ttf",
        "Arial.ttf",
    ];
    for root in ["/usr/share/fonts", "/usr/local/share/fonts"] {
        let mut found = Vec::new();
        find_files(Path::new(root), &names, 6, &mut found);
        found.sort_by_key(|p| {
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            names.iter().position(|x| *x == n).unwrap_or(names.len())
        });
        out.extend(found);
    }
    out
}

fn find_files(dir: &Path, names: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth > 0 {
                find_files(&p, names, depth - 1, out);
            }
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| names.contains(&n))
        {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(build: &str, label: &str, recall: f64, qps: f64, p99: f64) -> Record {
        Record {
            run: "r1".into(),
            build: build.into(),
            group: None,
            label: label.into(),
            params: serde_json::Map::new(),
            top_k: 10,
            points: 1_000_000,
            queries: 1000,
            rounds: 1,
            workers: 4,
            recall,
            precision: recall,
            f1: recall,
            mrr: 0.9,
            qps,
            qps_latency_model: qps / 4.0,
            client_ms_mean: p99 / 2.0,
            client_ms_p50: p99 / 2.0,
            client_ms_p90: p99 * 0.8,
            client_ms_p95: p99 * 0.9,
            client_ms_p99: p99,
            server_ms_mean: None,
            server_ms_p50: None,
            server_ms_p90: None,
            server_ms_p95: None,
            server_ms_p99: None,
            qdrant_version: Some("1.15.0".into()),
            jingra_version: "1.0.0".into(),
            measured_at: "2026-01-01T00:00:00Z".into(),
        }
    }

    fn grouped(mut r: Record, g: &str) -> Record {
        r.group = Some(g.into());
        r
    }

    fn order(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn input<'a>(records: &'a [Record], order: &'a [String], charts: bool) -> ReportInput<'a> {
        ReportInput {
            records,
            build_order: order,
            title: Some("Test run"),
            target_recall: 0.95,
            charts,
        }
    }

    fn read_csv(path: &Path) -> (Vec<String>, Vec<Vec<String>>) {
        let mut r = csv::Reader::from_path(path).unwrap();
        let header = r.headers().unwrap().iter().map(str::to_string).collect();
        let rows = r
            .records()
            .map(|x| x.unwrap().iter().map(str::to_string).collect())
            .collect();
        (header, rows)
    }

    #[test]
    fn log_ticks_cover_small_and_wide_ranges() {
        assert_eq!(log_ticks(1500.0, 9000.0), vec![2000.0, 3000.0, 5000.0]);
        assert_eq!(
            log_ticks(5315.0, 10027.0),
            vec![6000.0, 7000.0, 8000.0, 9000.0, 10000.0]
        );
        assert_eq!(
            log_ticks(80.0, 2500.0),
            vec![100.0, 200.0, 300.0, 500.0, 1000.0, 2000.0]
        );
        assert!(log_ticks(0.0, 10.0).is_empty());
    }

    #[test]
    fn pareto_higher_better() {
        let pts = [
            (0.9, 100.0),
            (0.95, 80.0),
            (0.92, 70.0),
            (0.99, 10.0),
            (0.85, 90.0),
        ];
        assert_eq!(pareto(&pts, true), vec![0, 1, 3]);
    }

    #[test]
    fn pareto_lower_better() {
        let pts = [
            (0.9, 1.0),
            (0.95, 2.0),
            (0.92, 3.0),
            (0.99, 5.0),
            (0.85, 0.5),
            (0.85, 0.9),
        ];
        assert_eq!(pareto(&pts, false), vec![4, 0, 1, 3]);
    }

    #[test]
    fn pareto_ties_keep_one() {
        let pts = [(0.9, 5.0), (0.9, 5.0), (0.8, 6.0)];
        assert_eq!(pareto(&pts, true), vec![2, 0]);
        // Same x, different y: only the better y survives.
        let pts = [(0.9, 5.0), (0.9, 7.0)];
        assert_eq!(pareto(&pts, true), vec![1]);
        assert_eq!(pareto(&pts, false), vec![0]);
    }

    #[test]
    fn pareto_edge_cases() {
        assert!(pareto(&[], true).is_empty());
        assert_eq!(pareto(&[(0.5, 1.0)], false), vec![0]);
        assert_eq!(pareto(&[(f64::NAN, 1.0), (0.5, 1.0)], true), vec![1]);
        // One point beats all others.
        assert_eq!(pareto(&[(0.5, 1.0), (0.9, 9.0), (0.7, 3.0)], true), vec![1]);
        assert_eq!(
            pareto(&[(0.5, 9.0), (0.9, 1.0), (0.7, 3.0)], false),
            vec![1]
        );
    }

    #[test]
    fn thousands_format() {
        assert_eq!(thousands(0.0), "0");
        assert_eq!(thousands(999.4), "999");
        assert_eq!(thousands(1234.6), "1,235");
        assert_eq!(thousands(12345.0), "12,345");
        assert_eq!(thousands(1234567.0), "1,234,567");
    }

    #[test]
    fn safe_dir_names() {
        assert_eq!(safe_dir_name("quant"), "quant");
        assert_eq!(safe_dir_name("a/b"), "a_b");
        assert_eq!(safe_dir_name(".."), "group__");
        assert_eq!(safe_dir_name(""), "group_");
    }

    #[test]
    fn csv_columns_and_order() {
        let mut a = rec("a", "ef=64", 0.97, 900.0, 3.0);
        a.server_ms_p99 = Some(1.25);
        let records = vec![
            rec("zz", "x", 0.5, 10.0, 1.0),
            a,
            rec("b", "ef=32", 0.9, 1500.0, 2.0),
            rec("a", "ef=32", 0.93, 1200.0, 2.5),
            rec("extra", "y", 0.4, 10.0, 1.0),
        ];
        let ord = order(&["b", "a"]);
        let dir = tempfile::tempdir().unwrap();
        let w = write(&input(&records, &ord, false), dir.path()).unwrap();
        assert_eq!(w.files, vec!["results.csv", "summary.md"]);
        let (header, rows) = read_csv(&dir.path().join("results.csv"));
        assert_eq!(header, CSV_COLUMNS.to_vec());
        let keys: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r[1].as_str(), r[3].as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("b", "ef=32"),
                ("a", "ef=32"),
                ("a", "ef=64"),
                ("extra", "y"),
                ("zz", "x")
            ]
        );
        let a64 = &rows[2];
        assert_eq!(a64[2], "");
        assert_eq!(a64[7], "0.97");
        assert_eq!(a64[11], "900");
        assert_eq!(a64[18], "");
        assert_eq!(a64[22], "1.25");
        assert_eq!(a64[23], "1.15.0");
        assert_eq!(a64[24], "2026-01-01T00:00:00Z");
        assert!(!dir.path().join("recall_vs_qps.svg").exists());
    }

    #[test]
    fn csv_full_precision() {
        let records = vec![rec("a", "x", 0.123456789012345, 1234.5678901234, 1.0)];
        let ord = order(&["a"]);
        let dir = tempfile::tempdir().unwrap();
        write(&input(&records, &ord, false), dir.path()).unwrap();
        let (_, rows) = read_csv(&dir.path().join("results.csv"));
        assert_eq!(rows[0][7], "0.123456789012345");
        assert_eq!(rows[0][11], "1234.5678901234");
    }

    #[test]
    fn summary_reached_and_not() {
        let records = vec![
            rec("fast", "ef=16", 0.90, 20000.0, 1.0),
            rec("fast", "ef=64", 0.96, 12345.4, 2.345),
            rec("fast", "ef=128", 0.98, 8000.0, 4.0),
            rec("slow", "ef=16", 0.80, 500.0, 9.0),
        ];
        let ord = order(&["slow", "fast"]);
        let dir = tempfile::tempdir().unwrap();
        write(&input(&records, &ord, false), dir.path()).unwrap();
        let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
        assert!(md.starts_with("# Test run\n"));
        assert!(md.contains("Target recall: 0.95"));
        assert!(
            md.contains("| fast |  | 1,000,000 | 0.980 | ef=64 | 12,345 | 2.35 |"),
            "{md}"
        );
        assert!(
            md.contains(
                "| slow |  | 1,000,000 | 0.800 | not reached | not reached | not reached |"
            ),
            "{md}"
        );
        assert!(md.find("| slow").unwrap() < md.find("| fast").unwrap());
        assert!(!md.contains('\u{2014}'));
    }

    #[test]
    fn summary_without_title() {
        let records = vec![grouped(rec("a", "x", 0.99, 10.0, 1.0), "g")];
        let ord = order(&["a"]);
        let mut inp = input(&records, &ord, false);
        inp.title = None;
        let md = summary_markdown(&inp, &ord);
        assert!(md.starts_with("# Report\n"));
        assert!(
            md.contains("| a | g | 1,000,000 | 0.990 | x | 10 | 1.00 |"),
            "{md}"
        );
    }

    #[test]
    fn charts_written() {
        if !font_available() {
            eprintln!("no font on this machine; chart test skipped");
            return;
        }
        let mut records = Vec::new();
        // 18 builds, so colors repeat and a second shape is used.
        for i in 0..18 {
            let b = format!("build-{i}");
            for (j, ef) in [16, 32, 64, 128].iter().enumerate() {
                let recall = 0.8 + 0.05 * j as f64 + 0.001 * i as f64;
                records.push(rec(
                    &b,
                    &format!("ef={ef}"),
                    recall,
                    5000.0 / (j + 1) as f64,
                    1.0 + j as f64,
                ));
            }
        }
        let ord: Vec<String> = (0..18).map(|i| format!("build-{i}")).collect();
        let dir = tempfile::tempdir().unwrap();
        let w = write(&input(&records, &ord, true), dir.path()).unwrap();
        assert_eq!(
            w.files,
            vec![
                "results.csv",
                "summary.md",
                "recall_vs_qps.svg",
                "recall_vs_qps.png",
                "recall_vs_p99.svg",
                "recall_vs_p99.png"
            ]
        );
        for f in &w.files {
            let len = std::fs::metadata(dir.path().join(f)).unwrap().len();
            assert!(len > 0, "{f} is empty");
        }
        let svg = std::fs::read_to_string(dir.path().join("recall_vs_qps.svg")).unwrap();
        assert!(svg.contains("Test run: Recall vs throughput"));
        assert!(svg.contains("Recall@10"));
        assert!(svg.contains("Queries per second"));
        assert!(svg.contains("build-17"));
        let svg = std::fs::read_to_string(dir.path().join("recall_vs_p99.svg")).unwrap();
        assert!(svg.contains("p99 latency (ms)"));
        assert!(svg.contains("Test run: Recall vs p99 latency"));
        let png = std::fs::read(dir.path().join("recall_vs_qps.png")).unwrap();
        assert_eq!(&png[1..4], b"PNG");
    }

    #[test]
    fn chart_data_ranges_and_labels() {
        let mut b = rec("a", "y", 0.9, 10.0, 1.0);
        b.top_k = 100;
        let records = [
            rec("a", "x", 0.9, 10.0, 1.0),
            b,
            rec("a", "z", 0.95, 0.0, 2.0),
        ];
        let refs: Vec<&Record> = records.iter().collect();
        let d = chart_data(&refs, &order(&["a"]), None, Metric::Qps);
        assert_eq!(d.x_desc, "Recall");
        assert_eq!(d.caption, "Recall vs throughput");
        assert!((d.x_range.0 - 0.88).abs() < 1e-9);
        assert_eq!(d.x_range.1, 1.0);
        assert!(d.y_range.0 > 0.0 && d.y_range.1 > d.y_range.0);
        // Zero QPS cannot go on a log axis.
        assert_eq!(d.series[0].points.len(), 2);
        let d = chart_data(&refs[..1], &order(&["a"]), Some("T"), Metric::P99);
        assert_eq!(d.x_desc, "Recall@10");
        assert_eq!(d.caption, "T: Recall vs p99 latency");
        assert_eq!(d.y_range.0, 0.0);
    }

    #[test]
    fn charts_with_no_records() {
        let dir = tempfile::tempdir().unwrap();
        let w = write(&input(&[], &[], true), dir.path()).unwrap();
        assert_eq!(
            w.files.contains(&"recall_vs_qps.svg".to_string()),
            font_available()
        );
        let (header, rows) = read_csv(&dir.path().join("results.csv"));
        assert_eq!(header.len(), 25);
        assert!(rows.is_empty());
    }

    #[test]
    fn styles_cycle() {
        assert_eq!(series_color(0), series_color(16));
        assert_ne!(series_color(0), series_color(1));
        assert_eq!(series_shape(0), 0);
        assert_eq!(series_shape(16), 1);
        assert_eq!(series_shape(48), 3);
        let distinct: BTreeSet<(u8, u8, u8)> = PALETTE.iter().copied().collect();
        assert_eq!(distinct.len(), 16);
    }

    #[test]
    fn groups_get_folders() {
        let records = vec![
            grouped(rec("base", "x", 0.9, 100.0, 1.0), "baseline"),
            grouped(rec("q1", "x", 0.95, 200.0, 1.0), "quant"),
            grouped(rec("q2", "x", 0.96, 150.0, 1.0), "quant"),
            grouped(rec("h1", "x", 0.97, 120.0, 1.0), "hnsw"),
        ];
        let ord = order(&["base", "q1", "q2", "h1"]);
        let dir = tempfile::tempdir().unwrap();
        let charts = font_available();
        let w = write(&input(&records, &ord, true), dir.path()).unwrap();
        assert!(!dir.path().join("baseline").exists());
        for g in ["quant", "hnsw"] {
            assert!(w.files.contains(&format!("{g}/results.csv")));
            for f in [
                "recall_vs_qps.svg",
                "recall_vs_qps.png",
                "recall_vs_p99.svg",
                "recall_vs_p99.png",
            ] {
                assert_eq!(w.files.contains(&format!("{g}/{f}")), charts);
                if charts {
                    assert!(dir.path().join(g).join(f).metadata().unwrap().len() > 0);
                }
            }
        }
        let (_, rows) = read_csv(&dir.path().join("quant/results.csv"));
        let builds: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
        assert_eq!(builds, vec!["base", "q1", "q2"]);
        let (_, rows) = read_csv(&dir.path().join("hnsw/results.csv"));
        let builds: Vec<&str> = rows.iter().map(|r| r[1].as_str()).collect();
        assert_eq!(builds, vec!["base", "h1"]);
        // Group folders come after the top-level files, alphabetically.
        let hnsw = w
            .files
            .iter()
            .position(|f| f == "hnsw/results.csv")
            .unwrap();
        let quant = w
            .files
            .iter()
            .position(|f| f == "quant/results.csv")
            .unwrap();
        assert!(w.files.iter().position(|f| f == "summary.md").unwrap() < hnsw && hnsw < quant);
        if charts {
            let svg = std::fs::read_to_string(dir.path().join("hnsw/recall_vs_qps.svg")).unwrap();
            assert!(
                svg.contains(">\nbase\n<") && svg.contains(">\nh1\n<") && !svg.contains(">\nq1\n<")
            );
        }
    }

    #[test]
    fn groups_without_charts() {
        let records = vec![grouped(rec("q1", "x", 0.95, 200.0, 1.0), "a/b")];
        let ord = order(&["q1"]);
        let dir = tempfile::tempdir().unwrap();
        let w = write(&input(&records, &ord, false), dir.path()).unwrap();
        assert_eq!(
            w.files,
            vec!["results.csv", "summary.md", "a_b/results.csv"]
        );
        assert!(dir.path().join("a_b/results.csv").exists());
    }
}
