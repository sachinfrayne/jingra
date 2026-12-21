//! The experiment file (SPEC.md section 2): parsing, validation, profiles, and expanding builds
//! into the settings to measure.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

/// A validated experiment, with profile overrides already applied and paths resolved against
/// the experiment file's folder.
#[derive(Debug, Clone)]
pub struct Experiment {
    pub name: String,
    /// Folder of the experiment file; relative paths in it are resolved against this.
    pub base_dir: PathBuf,
    pub qdrant: QdrantTarget,
    pub distance: Distance,
    /// One or more `top_k` values (SPEC 2: integer or list).
    pub top_k: Vec<u64>,
    pub corpus: CorpusSpec,
    pub queries: QueriesSpec,
    /// Default HNSW settings for every build.
    pub hnsw: Option<Hnsw>,
    pub builds: Vec<Build>,
    pub sweep: Sweep,
    pub ingest: IngestOptions,
    pub measure: MeasureOptions,
    /// `file://`, `s3://`, `gs://` or `az://` location, as written (default `file://./results`).
    pub results: String,
    pub report: ReportOptions,
}

#[derive(Debug, Clone)]
pub struct QdrantTarget {
    pub url_env: String,
    pub grpc_url_env: String,
    pub api_key_env: String,
    pub version: Option<String>,
    pub collection_prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Distance {
    Cosine,
    Dot,
    Euclid,
    Manhattan,
}

impl Distance {
    /// Name as Qdrant's REST API spells it (`Cosine`, `Dot`, `Euclid`, `Manhattan`).
    pub fn qdrant_name(self) -> &'static str {
        match self {
            Distance::Cosine => "Cosine",
            Distance::Dot => "Dot",
            Distance::Euclid => "Euclid",
            Distance::Manhattan => "Manhattan",
        }
    }
}

/// Where vectors come from: a local file, a local folder, or an http(s) URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    File(PathBuf),
    Folder(PathBuf),
    Url(String),
}

#[derive(Debug, Clone)]
pub struct CorpusSpec {
    pub location: Location,
    pub id_field: String,
    pub vector_field: String,
}

#[derive(Debug, Clone)]
pub struct QueriesSpec {
    pub location: Location,
    /// None: queries are numbered by row.
    pub id_field: Option<String>,
    pub vector_field: String,
    pub truth: TruthSource,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TruthSource {
    /// A field in the queries file holding the list of correct ids, best first.
    Field(String),
    /// A JSON Lines file of `{"query_id": ..., "neighbors": [...]}`.
    File(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hnsw {
    pub m: Option<u64>,
    pub ef_construct: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Build {
    pub name: String,
    pub group: Option<String>,
    /// Overrides the experiment-wide `hnsw`, key by key.
    pub hnsw: Option<Hnsw>,
    /// Sent to Qdrant unchanged as `quantization_config`.
    pub quantization: Option<Value>,
    /// Sent to Qdrant unchanged as the vector `datatype`.
    pub datatype: Option<String>,
    pub on_disk: Option<bool>,
    /// Any other collection options, merged into the create-collection body unchanged.
    pub collection: Option<Value>,
}

impl Build {
    pub fn is_quantized(&self) -> bool {
        self.quantization.is_some()
    }
}

/// The lists to combine into settings (SPEC 2.1). Empty list = key not swept.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sweep {
    pub hnsw_ef: Vec<u64>,
    pub oversampling: Vec<f64>,
    pub rescore: Vec<bool>,
    pub ignore: Vec<bool>,
    pub exact: Vec<bool>,
    pub indexed_only: Vec<bool>,
}

/// One combination of query-time parameters (SPEC 2.1). `None` = not sent to Qdrant.
#[derive(Debug, Clone, PartialEq)]
pub struct Setting {
    pub top_k: u64,
    pub hnsw_ef: Option<u64>,
    pub oversampling: Option<f64>,
    pub rescore: Option<bool>,
    pub ignore: Option<bool>,
    pub exact: Option<bool>,
    pub indexed_only: Option<bool>,
}

impl Setting {
    /// `key=value` pairs sorted by key, joined by spaces, e.g.
    /// `hnsw_ef=64 oversampling=2 rescore=true top_k=10`. Floats print without a trailing `.0`.
    pub fn label(&self) -> String {
        self.pairs()
            .into_iter()
            .map(|(k, v)| match v {
                Value::Number(n) => match n.as_f64() {
                    Some(f) if !n.is_u64() && !n.is_i64() => format!("{k}={f}"),
                    _ => format!("{k}={n}"),
                },
                other => format!("{k}={other}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The same pairs as a JSON object (numbers and booleans as JSON values).
    pub fn params(&self) -> serde_json::Map<String, Value> {
        self.pairs()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
    }

    /// Pairs in alphabetical key order.
    fn pairs(&self) -> Vec<(&'static str, Value)> {
        let mut out: Vec<(&'static str, Value)> = Vec::new();
        if let Some(v) = self.exact {
            out.push(("exact", Value::Bool(v)));
        }
        if let Some(v) = self.hnsw_ef {
            out.push(("hnsw_ef", Value::from(v)));
        }
        if let Some(v) = self.ignore {
            out.push(("ignore", Value::Bool(v)));
        }
        if let Some(v) = self.indexed_only {
            out.push(("indexed_only", Value::Bool(v)));
        }
        if let Some(v) = self.oversampling {
            out.push(("oversampling", Value::from(v)));
        }
        if let Some(v) = self.rescore {
            out.push(("rescore", Value::Bool(v)));
        }
        out.push(("top_k", Value::from(self.top_k)));
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IngestOptions {
    pub clients: usize,
    pub batch: usize,
    pub queue: usize,
    pub retries: u32,
    /// Zero = do not wait.
    pub wait_indexed: Duration,
    pub replace: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeasureOptions {
    pub workers: usize,
    pub warmup: u32,
    pub rounds: u32,
    pub keep_per_query: bool,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReportOptions {
    /// Resolved against the experiment folder.
    pub out: PathBuf,
    pub title: Option<String>,
    pub target_recall: f64,
    pub charts: bool,
}

/// One problem found while validating, with the path of the offending key
/// (`builds[2].quantization`), or `""` for the whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Every problem in the file at once (SPEC 2.2). Never just the first.
#[derive(Debug, thiserror::Error)]
#[error("{} problem(s) in {}:\n{}", .problems.len(), .file.display(), .problems.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n"))]
pub struct Invalid {
    pub file: PathBuf,
    pub problems: Vec<Problem>,
}

/// Reads, validates and resolves an experiment file, applying `profile` if given.
/// Does not open the corpus or queries; it only checks that local paths exist.
pub fn load(path: &Path, profile: Option<&str>) -> Result<Experiment, Invalid> {
    let text = std::fs::read_to_string(path).map_err(|e| Invalid {
        file: path.to_path_buf(),
        problems: vec![Problem {
            path: String::new(),
            message: format!("cannot read the file: {e}"),
        }],
    })?;
    let base_dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    parse(&text, &base_dir, path, profile)
}

/// Same as [`load`] but from YAML text, with `base_dir` as the folder for relative paths.
/// `file` is only used in messages.
pub fn parse(
    yaml: &str,
    base_dir: &Path,
    file: &Path,
    profile: Option<&str>,
) -> Result<Experiment, Invalid> {
    let invalid = |problems: Vec<Problem>| Invalid {
        file: file.to_path_buf(),
        problems,
    };

    let raw: Value = match serde_yaml_ng::from_str(yaml) {
        Ok(v) => v,
        Err(e) => {
            return Err(invalid(vec![Problem {
                path: String::new(),
                message: format!("not valid YAML: {e}"),
            }]));
        }
    };

    // First pass: the whole file as written, profiles included.
    let mut ctx = Ctx::default();
    let parsed = parse_doc(&mut ctx, &raw, base_dir);
    if let Some(name) = profile {
        let exists = raw
            .get("profiles")
            .and_then(Value::as_object)
            .is_some_and(|p| p.contains_key(name));
        if !exists {
            ctx.add("profiles", format!("no profile named `{name}`"));
        }
    }
    if !ctx.problems.is_empty() {
        return Err(invalid(ctx.problems));
    }
    let Some(name) = profile else {
        return parsed.ok_or_else(|| {
            invalid(vec![Problem {
                path: String::new(),
                message: "invalid experiment".into(),
            }])
        });
    };

    // Second pass: the file with the profile applied.
    let merged = apply_profile(&raw, name);
    let mut ctx = Ctx::default();
    let parsed = parse_doc(&mut ctx, &merged, base_dir);
    if !ctx.problems.is_empty() {
        for p in &mut ctx.problems {
            p.message = format!("{} (with profile `{name}`)", p.message);
        }
        return Err(invalid(ctx.problems));
    }
    parsed.ok_or_else(|| {
        invalid(vec![Problem {
            path: String::new(),
            message: "invalid experiment".into(),
        }])
    })
}

impl Experiment {
    /// `<collection_prefix>-<name>-<build>`, lowercased, with characters Qdrant does not allow
    /// in collection names replaced by `-`.
    pub fn collection_name(&self, build: &Build) -> String {
        format!(
            "{}-{}-{}",
            self.qdrant.collection_prefix, self.name, build.name
        )
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
    }

    /// The builds named in `names`, in file order; all builds if `names` is empty.
    /// Unknown names are an error naming them.
    pub fn select_builds(&self, names: &[String]) -> Result<Vec<&Build>, String> {
        if names.is_empty() {
            return Ok(self.builds.iter().collect());
        }
        let mut unknown: Vec<&str> = Vec::new();
        for n in names {
            if !self.builds.iter().any(|b| &b.name == n) && !unknown.contains(&n.as_str()) {
                unknown.push(n);
            }
        }
        if !unknown.is_empty() {
            let known: Vec<&str> = self.builds.iter().map(|b| b.name.as_str()).collect();
            return Err(format!(
                "unknown build{}: {} (builds are: {})",
                if unknown.len() == 1 { "" } else { "s" },
                unknown.join(", "),
                known.join(", ")
            ));
        }
        Ok(self
            .builds
            .iter()
            .filter(|b| names.contains(&b.name))
            .collect())
    }

    /// HNSW for a build: the build's keys over the experiment-wide ones.
    pub fn hnsw_for(&self, build: &Build) -> Hnsw {
        let base = self.hnsw.unwrap_or_default();
        let own = build.hnsw.unwrap_or_default();
        Hnsw {
            m: own.m.or(base.m),
            ef_construct: own.ef_construct.or(base.ef_construct),
        }
    }

    /// Every setting to measure for `build`, after the reductions in SPEC 2.1, in a stable
    /// order (top_k, then the sweep keys in the order they appear in `Sweep`, each list in
    /// file order). Never empty: with nothing swept there is one setting per top_k.
    pub fn settings_for(&self, build: &Build) -> Vec<Setting> {
        fn opts<T: Copy>(list: &[T], used: bool) -> Vec<Option<T>> {
            if used && !list.is_empty() {
                list.iter().copied().map(Some).collect()
            } else {
                vec![None]
            }
        }
        let q = build.is_quantized();
        let s = &self.sweep;
        let hnsw_ef = opts(&s.hnsw_ef, true);
        let oversampling = opts(&s.oversampling, q);
        let rescore = opts(&s.rescore, q);
        let ignore = opts(&s.ignore, q);
        let exact = opts(&s.exact, true);
        let indexed_only = opts(&s.indexed_only, true);

        let top_ks: Vec<u64> = if self.top_k.is_empty() {
            vec![10]
        } else {
            self.top_k.clone()
        };
        let mut out: Vec<Setting> = Vec::new();
        for &top_k in &top_ks {
            for &h in &hnsw_ef {
                for &o in &oversampling {
                    for &r in &rescore {
                        for &i in &ignore {
                            for &e in &exact {
                                for &io in &indexed_only {
                                    let setting = Setting {
                                        top_k,
                                        hnsw_ef: if e == Some(true) { None } else { h },
                                        oversampling: if r == Some(false) { None } else { o },
                                        rescore: r,
                                        ignore: i,
                                        exact: e,
                                        indexed_only: io,
                                    };
                                    if !out.contains(&setting) {
                                        out.push(setting);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }
}

/// Parses `30s`, `15m`, `4h`, `1h30m`, `0`. Bare integers are seconds.
pub fn parse_duration(text: &str) -> Result<Duration, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("empty duration; write it like 30s, 15m, 4h or 1h30m".into());
    }
    if let Ok(secs) = t.parse::<u64>() {
        return Ok(Duration::from_secs(secs));
    }
    let bad = || format!("invalid duration `{text}`; write it like 30s, 15m, 4h or 1h30m");
    let mut total = Duration::ZERO;
    let mut rest = t;
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            return Err(bad());
        }
        let n: u64 = rest[..digits].parse().map_err(|_| bad())?;
        rest = &rest[digits..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        let part = match unit {
            "ms" => Duration::from_millis(n),
            "s" => Duration::from_secs(n),
            "m" => n.checked_mul(60).map(Duration::from_secs).ok_or_else(bad)?,
            "h" => n
                .checked_mul(3600)
                .map(Duration::from_secs)
                .ok_or_else(bad)?,
            "" => {
                return Err(format!(
                    "invalid duration `{text}`: a number needs a unit (ms, s, m, h)"
                ));
            }
            other => {
                return Err(format!(
                    "invalid duration `{text}`: unknown unit `{other}` (use ms, s, m or h)"
                ));
            }
        };
        total = total.checked_add(part).ok_or_else(bad)?;
    }
    Ok(total)
}

// ---- parsing helpers ----

type Map = serde_json::Map<String, Value>;

#[derive(Default)]
struct Ctx {
    problems: Vec<Problem>,
}

impl Ctx {
    fn add(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem {
            path: path.into(),
            message: message.into(),
        });
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "nothing",
        Value::Bool(_) => "a boolean",
        Value::Number(n) if n.is_u64() || n.is_i64() => "an integer",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

fn as_map<'a>(ctx: &mut Ctx, v: &'a Value, path: &str) -> Option<&'a Map> {
    match v {
        Value::Object(m) => Some(m),
        other => {
            ctx.add(path, format!("expected a mapping, got {}", kind(other)));
            None
        }
    }
}

fn check_keys(ctx: &mut Ctx, map: &Map, path: &str, allowed: &[&str]) {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            ctx.add(join(path, key), "unknown key");
        }
    }
}

/// A key's value, with YAML `null` treated as absent.
fn opt<'a>(map: &'a Map, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|v| !v.is_null())
}

/// Converts an optional key; a wrong value is a problem and gives None.
fn field<T>(
    ctx: &mut Ctx,
    map: &Map,
    path: &str,
    key: &str,
    conv: impl Fn(&Value) -> Result<T, String>,
) -> Option<T> {
    let v = opt(map, key)?;
    match conv(v) {
        Ok(t) => Some(t),
        Err(e) => {
            ctx.add(join(path, key), e);
            None
        }
    }
}

/// Like [`field`], but a missing key is a problem too.
fn required<T>(
    ctx: &mut Ctx,
    map: &Map,
    path: &str,
    key: &str,
    conv: impl Fn(&Value) -> Result<T, String>,
) -> Option<T> {
    if opt(map, key).is_none() {
        ctx.add(join(path, key), "missing required key");
        return None;
    }
    field(ctx, map, path, key, conv)
}

fn to_string(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        other => Err(format!("expected a string, got {}", kind(other))),
    }
}

fn to_nonempty_string(v: &Value) -> Result<String, String> {
    let s = to_string(v)?;
    if s.trim().is_empty() {
        Err("must not be empty".into())
    } else {
        Ok(s)
    }
}

fn to_bool(v: &Value) -> Result<bool, String> {
    v.as_bool()
        .ok_or_else(|| format!("expected true or false, got {}", kind(v)))
}

fn to_u64(v: &Value) -> Result<u64, String> {
    v.as_u64().ok_or_else(|| match v {
        Value::Number(n) if n.is_i64() => format!("expected a non-negative integer, got {n}"),
        other => format!("expected a non-negative integer, got {}", kind(other)),
    })
}

fn to_u64_min(min: u64) -> impl Fn(&Value) -> Result<u64, String> {
    move |v| {
        let n = to_u64(v)?;
        if n < min {
            Err(format!("must be at least {min}, got {n}"))
        } else {
            Ok(n)
        }
    }
}

fn to_usize_min(min: u64) -> impl Fn(&Value) -> Result<usize, String> {
    move |v| {
        let n = to_u64_min(min)(v)?;
        usize::try_from(n).map_err(|_| format!("too large: {n}"))
    }
}

fn to_u32(v: &Value) -> Result<u32, String> {
    let n = to_u64(v)?;
    u32::try_from(n).map_err(|_| format!("too large: {n}"))
}

fn to_u32_min(min: u32) -> impl Fn(&Value) -> Result<u32, String> {
    move |v| {
        let n = to_u32(v)?;
        if n < min {
            Err(format!("must be at least {min}, got {n}"))
        } else {
            Ok(n)
        }
    }
}

fn to_f64(v: &Value) -> Result<f64, String> {
    v.as_f64()
        .ok_or_else(|| format!("expected a number, got {}", kind(v)))
}

fn to_positive_f64(v: &Value) -> Result<f64, String> {
    let f = to_f64(v)?;
    if f > 0.0 && f.is_finite() {
        Ok(f)
    } else {
        Err(format!("must be greater than 0, got {f}"))
    }
}

fn to_duration(v: &Value) -> Result<Duration, String> {
    match v {
        Value::String(s) => parse_duration(s),
        Value::Number(_) => to_u64(v)
            .map(Duration::from_secs)
            .map_err(|_| format!("expected a duration like 30s, got {v}")),
        other => Err(format!("expected a duration like 30s, got {}", kind(other))),
    }
}

fn to_positive_duration(v: &Value) -> Result<Duration, String> {
    let d = to_duration(v)?;
    if d.is_zero() {
        Err("must be greater than 0".into())
    } else {
        Ok(d)
    }
}

fn to_mapping(v: &Value) -> Result<Value, String> {
    if v.is_object() {
        Ok(v.clone())
    } else {
        Err(format!("expected a mapping, got {}", kind(v)))
    }
}

/// A list of values (a scalar counts as a one-element list), each converted; never empty.
fn list<T>(
    ctx: &mut Ctx,
    v: &Value,
    path: &str,
    conv: impl Fn(&Value) -> Result<T, String>,
) -> Option<Vec<T>> {
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Object(_) => {
            ctx.add(path, "expected a list, got a mapping");
            return None;
        }
        other => vec![other],
    };
    if items.is_empty() {
        ctx.add(path, "must not be an empty list");
        return None;
    }
    let mut out = Vec::new();
    let mut ok = true;
    for (i, item) in items.iter().enumerate() {
        match conv(item) {
            Ok(t) => out.push(t),
            Err(e) => {
                let p = if v.is_array() {
                    format!("{path}[{i}]")
                } else {
                    path.to_string()
                };
                ctx.add(p, e);
                ok = false;
            }
        }
    }
    ok.then_some(out)
}

fn list_field<T>(
    ctx: &mut Ctx,
    map: &Map,
    path: &str,
    key: &str,
    conv: impl Fn(&Value) -> Result<T, String>,
) -> Option<Vec<T>> {
    let v = opt(map, key)?;
    list(ctx, v, &join(path, key), conv)
}

/// Resolves a vector source: URL, existing folder, or existing file.
fn location(ctx: &mut Ctx, text: &str, base_dir: &Path, path: &str) -> Option<Location> {
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Location::Url(text.to_string()));
    }
    let resolved = base_dir.join(text);
    if resolved.is_dir() {
        Some(Location::Folder(resolved))
    } else if resolved.exists() {
        Some(Location::File(resolved))
    } else {
        ctx.add(path, format!("does not exist: {}", resolved.display()));
        None
    }
}

// ---- sections ----

const ROOT_KEYS: &[&str] = &[
    "name", "qdrant", "distance", "top_k", "corpus", "queries", "hnsw", "builds", "sweep",
    "ingest", "measure", "results", "report", "profiles",
];
const SWEEP_KEYS: &[&str] = &[
    "hnsw_ef",
    "oversampling",
    "rescore",
    "ignore",
    "exact",
    "indexed_only",
];
const INGEST_KEYS: &[&str] = &[
    "clients",
    "batch",
    "queue",
    "retries",
    "wait_indexed",
    "replace",
];
const MEASURE_KEYS: &[&str] = &["workers", "warmup", "rounds", "keep_per_query", "timeout"];
const REPORT_KEYS: &[&str] = &["out", "title", "target_recall", "charts"];
const PROFILE_KEYS: &[&str] = &["builds", "sweep", "measure", "ingest", "report"];

fn parse_doc(ctx: &mut Ctx, raw: &Value, base_dir: &Path) -> Option<Experiment> {
    let root = as_map(ctx, raw, "")?;
    check_keys(ctx, root, "", ROOT_KEYS);

    let name = required(ctx, root, "", "name", to_nonempty_string);
    let qdrant = parse_qdrant(ctx, opt(root, "qdrant"));
    let distance = required(ctx, root, "", "distance", |v| {
        let s = to_string(v)?;
        match s.to_ascii_lowercase().as_str() {
            "cosine" => Ok(Distance::Cosine),
            "dot" => Ok(Distance::Dot),
            "euclid" => Ok(Distance::Euclid),
            "manhattan" => Ok(Distance::Manhattan),
            _ => Err(format!(
                "unknown distance `{s}` (use cosine, dot, euclid or manhattan)"
            )),
        }
    });
    let top_k = match opt(root, "top_k") {
        None => {
            ctx.add("top_k", "missing required key");
            None
        }
        Some(v) => list(ctx, v, "top_k", to_u64_min(1)),
    };
    let corpus = parse_corpus(ctx, opt(root, "corpus"), base_dir);
    let queries = parse_queries(ctx, opt(root, "queries"), base_dir);
    let hnsw = opt(root, "hnsw").and_then(|v| parse_hnsw(ctx, v, "hnsw"));
    let builds = parse_builds(ctx, opt(root, "builds"));
    let sweep = match opt(root, "sweep") {
        Some(v) => parse_sweep(ctx, v, "sweep"),
        None => Some(Sweep::default()),
    };
    let ingest = parse_ingest(ctx, opt(root, "ingest"), "ingest");
    let measure = parse_measure(ctx, opt(root, "measure"), "measure");
    let results = field(ctx, root, "", "results", |v| {
        let s = to_string(v)?;
        let ok = ["file://", "s3://", "gs://", "az://"]
            .iter()
            .any(|p| s.starts_with(p));
        if ok {
            Ok(s)
        } else {
            Err(format!(
                "`{s}` must start with file://, s3://, gs:// or az://"
            ))
        }
    })
    .unwrap_or_else(|| "file://./results".to_string());
    let report = parse_report(ctx, opt(root, "report"), "report", base_dir);
    if let Some(v) = opt(root, "profiles") {
        let names: Vec<String> = builds.iter().flatten().map(|b| b.name.clone()).collect();
        validate_profiles(ctx, v, &names);
    }

    Some(Experiment {
        name: name?,
        base_dir: base_dir.to_path_buf(),
        qdrant: qdrant?,
        distance: distance?,
        top_k: top_k?,
        corpus: corpus?,
        queries: queries?,
        hnsw,
        builds: builds?,
        sweep: sweep?,
        ingest: ingest?,
        measure: measure?,
        results,
        report: report?,
    })
}

fn parse_qdrant(ctx: &mut Ctx, v: Option<&Value>) -> Option<QdrantTarget> {
    let mut t = QdrantTarget {
        url_env: "QDRANT_URL".into(),
        grpc_url_env: "QDRANT_GRPC_URL".into(),
        api_key_env: "QDRANT_API_KEY".into(),
        version: None,
        collection_prefix: "jingra".into(),
    };
    let Some(v) = v else { return Some(t) };
    let p = "qdrant";
    let m = as_map(ctx, v, p)?;
    check_keys(
        ctx,
        m,
        p,
        &[
            "url_env",
            "grpc_url_env",
            "api_key_env",
            "version",
            "collection_prefix",
        ],
    );
    let before = ctx.problems.len();
    if let Some(s) = field(ctx, m, p, "url_env", to_nonempty_string) {
        t.url_env = s;
    }
    if let Some(s) = field(ctx, m, p, "grpc_url_env", to_nonempty_string) {
        t.grpc_url_env = s;
    }
    if let Some(s) = field(ctx, m, p, "api_key_env", to_nonempty_string) {
        t.api_key_env = s;
    }
    t.version = field(ctx, m, p, "version", |v| match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        other => Err(format!(
            "expected a version string like 1.20.3, got {}",
            kind(other)
        )),
    });
    if let Some(s) = field(ctx, m, p, "collection_prefix", to_nonempty_string) {
        t.collection_prefix = s;
    }
    (ctx.problems.len() == before).then_some(t)
}

fn parse_corpus(ctx: &mut Ctx, v: Option<&Value>, base_dir: &Path) -> Option<CorpusSpec> {
    let p = "corpus";
    let Some(v) = v else {
        ctx.add(p, "missing required key");
        return None;
    };
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, &["path", "id", "vector"]);
    let path = required(ctx, m, p, "path", to_nonempty_string);
    let loc = path.and_then(|s| location(ctx, &s, base_dir, &join(p, "path")));
    let id = required(ctx, m, p, "id", to_nonempty_string);
    let vector = required(ctx, m, p, "vector", to_nonempty_string);
    Some(CorpusSpec {
        location: loc?,
        id_field: id?,
        vector_field: vector?,
    })
}

fn parse_queries(ctx: &mut Ctx, v: Option<&Value>, base_dir: &Path) -> Option<QueriesSpec> {
    let p = "queries";
    let Some(v) = v else {
        ctx.add(p, "missing required key");
        return None;
    };
    let m = as_map(ctx, v, p)?;
    check_keys(
        ctx,
        m,
        p,
        &["path", "id", "vector", "truth", "truth_file", "limit"],
    );
    let path = required(ctx, m, p, "path", to_nonempty_string);
    let loc = path.and_then(|s| location(ctx, &s, base_dir, &join(p, "path")));
    let before = ctx.problems.len();
    let id = field(ctx, m, p, "id", to_nonempty_string);
    let vector = required(ctx, m, p, "vector", to_nonempty_string);
    let limit = field(ctx, m, p, "limit", to_usize_min(1));
    let truth = match (opt(m, "truth").is_some(), opt(m, "truth_file").is_some()) {
        (true, true) => {
            ctx.add(
                join(p, "truth_file"),
                "give either `truth` or `truth_file`, not both",
            );
            None
        }
        (false, false) => {
            ctx.add(
                join(p, "truth"),
                "missing required key (or give `truth_file`)",
            );
            None
        }
        (true, false) => field(ctx, m, p, "truth", to_nonempty_string).map(TruthSource::Field),
        (false, true) => field(ctx, m, p, "truth_file", to_nonempty_string).and_then(|s| {
            let resolved = base_dir.join(&s);
            if resolved.is_file() {
                Some(TruthSource::File(resolved))
            } else {
                ctx.add(
                    join(p, "truth_file"),
                    format!("file does not exist: {}", resolved.display()),
                );
                None
            }
        }),
    };
    if ctx.problems.len() != before {
        return None;
    }
    Some(QueriesSpec {
        location: loc?,
        id_field: id,
        vector_field: vector?,
        truth: truth?,
        limit,
    })
}

fn parse_hnsw(ctx: &mut Ctx, v: &Value, p: &str) -> Option<Hnsw> {
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, &["m", "ef_construct"]);
    let before = ctx.problems.len();
    let h = Hnsw {
        m: field(ctx, m, p, "m", to_u64),
        ef_construct: field(ctx, m, p, "ef_construct", to_u64_min(1)),
    };
    (ctx.problems.len() == before).then_some(h)
}

fn parse_builds(ctx: &mut Ctx, v: Option<&Value>) -> Option<Vec<Build>> {
    let Some(v) = v else {
        ctx.add("builds", "missing required key");
        return None;
    };
    let Value::Array(items) = v else {
        ctx.add("builds", format!("expected a list, got {}", kind(v)));
        return None;
    };
    if items.is_empty() {
        ctx.add("builds", "must not be an empty list");
        return None;
    }
    let mut out = Vec::new();
    let mut ok = true;
    let mut seen: Vec<String> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let p = format!("builds[{i}]");
        match parse_build(ctx, item, &p) {
            Some(b) => {
                if seen.contains(&b.name) {
                    ctx.add(
                        join(&p, "name"),
                        format!("duplicate build name `{}`", b.name),
                    );
                    ok = false;
                }
                seen.push(b.name.clone());
                out.push(b);
            }
            None => ok = false,
        }
    }
    ok.then_some(out)
}

fn parse_build(ctx: &mut Ctx, v: &Value, p: &str) -> Option<Build> {
    let m = as_map(ctx, v, p)?;
    check_keys(
        ctx,
        m,
        p,
        &[
            "name",
            "group",
            "hnsw",
            "quantization",
            "datatype",
            "on_disk",
            "collection",
        ],
    );
    let before = ctx.problems.len();
    let name = required(ctx, m, p, "name", to_nonempty_string);
    let group = field(ctx, m, p, "group", to_nonempty_string);
    let hnsw = opt(m, "hnsw").and_then(|v| parse_hnsw(ctx, v, &join(p, "hnsw")));
    let quantization = field(ctx, m, p, "quantization", to_mapping);
    let datatype = field(ctx, m, p, "datatype", to_nonempty_string);
    let on_disk = field(ctx, m, p, "on_disk", to_bool);
    let collection = field(ctx, m, p, "collection", to_mapping);
    if ctx.problems.len() != before {
        return None;
    }
    Some(Build {
        name: name?,
        group,
        hnsw,
        quantization,
        datatype,
        on_disk,
        collection,
    })
}

fn parse_sweep(ctx: &mut Ctx, v: &Value, p: &str) -> Option<Sweep> {
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, SWEEP_KEYS);
    let before = ctx.problems.len();
    let s = Sweep {
        hnsw_ef: list_field(ctx, m, p, "hnsw_ef", to_u64_min(1)).unwrap_or_default(),
        oversampling: list_field(ctx, m, p, "oversampling", to_positive_f64).unwrap_or_default(),
        rescore: list_field(ctx, m, p, "rescore", to_bool).unwrap_or_default(),
        ignore: list_field(ctx, m, p, "ignore", to_bool).unwrap_or_default(),
        exact: list_field(ctx, m, p, "exact", to_bool).unwrap_or_default(),
        indexed_only: list_field(ctx, m, p, "indexed_only", to_bool).unwrap_or_default(),
    };
    (ctx.problems.len() == before).then_some(s)
}

fn parse_ingest(ctx: &mut Ctx, v: Option<&Value>, p: &str) -> Option<IngestOptions> {
    let mut o = IngestOptions {
        clients: 4,
        batch: 1000,
        queue: 8,
        retries: 10,
        wait_indexed: Duration::from_secs(4 * 3600),
        replace: true,
    };
    let Some(v) = v else { return Some(o) };
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, INGEST_KEYS);
    let before = ctx.problems.len();
    if let Some(x) = field(ctx, m, p, "clients", to_usize_min(1)) {
        o.clients = x;
    }
    if let Some(x) = field(ctx, m, p, "batch", to_usize_min(1)) {
        o.batch = x;
    }
    if let Some(x) = field(ctx, m, p, "queue", to_usize_min(1)) {
        o.queue = x;
    }
    if let Some(x) = field(ctx, m, p, "retries", to_u32) {
        o.retries = x;
    }
    if let Some(x) = field(ctx, m, p, "wait_indexed", to_duration) {
        o.wait_indexed = x;
    }
    if let Some(x) = field(ctx, m, p, "replace", to_bool) {
        o.replace = x;
    }
    (ctx.problems.len() == before).then_some(o)
}

fn parse_measure(ctx: &mut Ctx, v: Option<&Value>, p: &str) -> Option<MeasureOptions> {
    let mut o = MeasureOptions {
        workers: 4,
        warmup: 1,
        rounds: 3,
        keep_per_query: false,
        timeout: Duration::from_secs(30),
    };
    let Some(v) = v else { return Some(o) };
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, MEASURE_KEYS);
    let before = ctx.problems.len();
    if let Some(x) = field(ctx, m, p, "workers", to_usize_min(1)) {
        o.workers = x;
    }
    if let Some(x) = field(ctx, m, p, "warmup", to_u32) {
        o.warmup = x;
    }
    if let Some(x) = field(ctx, m, p, "rounds", to_u32_min(1)) {
        o.rounds = x;
    }
    if let Some(x) = field(ctx, m, p, "keep_per_query", to_bool) {
        o.keep_per_query = x;
    }
    if let Some(x) = field(ctx, m, p, "timeout", to_positive_duration) {
        o.timeout = x;
    }
    (ctx.problems.len() == before).then_some(o)
}

fn parse_report(
    ctx: &mut Ctx,
    v: Option<&Value>,
    p: &str,
    base_dir: &Path,
) -> Option<ReportOptions> {
    let mut o = ReportOptions {
        out: base_dir.join("./report"),
        title: None,
        target_recall: 0.95,
        charts: true,
    };
    let Some(v) = v else { return Some(o) };
    let m = as_map(ctx, v, p)?;
    check_keys(ctx, m, p, REPORT_KEYS);
    let before = ctx.problems.len();
    if let Some(x) = field(ctx, m, p, "out", to_nonempty_string) {
        o.out = base_dir.join(x);
    }
    o.title = field(ctx, m, p, "title", to_string);
    if let Some(x) = field(ctx, m, p, "target_recall", |v| {
        let f = to_f64(v)?;
        if f > 0.0 && f <= 1.0 {
            Ok(f)
        } else {
            Err(format!("must be greater than 0 and at most 1, got {f}"))
        }
    }) {
        o.target_recall = x;
    }
    if let Some(x) = field(ctx, m, p, "charts", to_bool) {
        o.charts = x;
    }
    (ctx.problems.len() == before).then_some(o)
}

fn validate_profiles(ctx: &mut Ctx, v: &Value, build_names: &[String]) {
    let Some(profiles) = as_map(ctx, v, "profiles") else {
        return;
    };
    for (name, body) in profiles {
        let p = join("profiles", name);
        let Some(m) = as_map(ctx, body, &p) else {
            continue;
        };
        check_keys(ctx, m, &p, PROFILE_KEYS);
        if let Some(list_v) = opt(m, "builds") {
            let bp = join(&p, "builds");
            if let Some(names) = list(ctx, list_v, &bp, to_nonempty_string) {
                for (i, n) in names.iter().enumerate() {
                    if !build_names.is_empty() && !build_names.contains(n) {
                        let ip = if list_v.is_array() {
                            format!("{bp}[{i}]")
                        } else {
                            bp.clone()
                        };
                        ctx.add(ip, format!("unknown build `{n}`"));
                    }
                }
            }
        }
        if let Some(s) = opt(m, "sweep") {
            parse_sweep(ctx, s, &join(&p, "sweep"));
        }
        if let Some(s) = opt(m, "ingest") {
            parse_ingest(ctx, Some(s), &join(&p, "ingest"));
        }
        if let Some(s) = opt(m, "measure") {
            parse_measure(ctx, Some(s), &join(&p, "measure"));
        }
        if let Some(s) = opt(m, "report") {
            parse_report(ctx, Some(s), &join(&p, "report"), Path::new("."));
        }
    }
}

/// The raw document with profile `name` applied. Assumes the document was already validated.
fn apply_profile(raw: &Value, name: &str) -> Value {
    let mut doc = raw.clone();
    let Some(profile) = raw
        .get("profiles")
        .and_then(|p| p.get(name))
        .and_then(Value::as_object)
    else {
        return doc;
    };
    let Some(root) = doc.as_object_mut() else {
        return doc;
    };
    // Profiles were checked in the first pass; other profiles may name builds dropped here.
    root.remove("profiles");

    if let Some(keep) = opt(profile, "builds") {
        let keep: Vec<&str> = match keep {
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            other => other.as_str().into_iter().collect(),
        };
        if let Some(Value::Array(builds)) = root.get_mut("builds") {
            builds.retain(|b| {
                b.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| keep.contains(&n))
            });
        }
    }
    for section in ["sweep", "ingest", "measure", "report"] {
        let Some(Value::Object(over)) = opt(profile, section) else {
            continue;
        };
        let target = root
            .entry(section.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !target.is_object() {
            *target = Value::Object(Map::new());
        }
        if let Value::Object(t) = target {
            for (k, v) in over {
                t.insert(k.clone(), v.clone());
            }
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A temp folder with a corpus file, a queries folder and a truth file.
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("corpus.parquet"), b"x").unwrap();
        fs::create_dir(dir.path().join("queries")).unwrap();
        fs::write(dir.path().join("golden.jsonl"), b"{}").unwrap();
        dir
    }

    const MINIMAL: &str = "
name: demo
distance: cosine
top_k: 10
corpus: { path: corpus.parquet, id: id, vector: vector }
queries: { path: queries, vector: vector, truth: neighbors }
builds:
  - name: float32
";

    fn ok(yaml: &str, dir: &Path, profile: Option<&str>) -> Experiment {
        match parse(yaml, dir, Path::new("exp.yaml"), profile) {
            Ok(e) => e,
            Err(e) => panic!("expected valid, got {e}"),
        }
    }

    fn problems(yaml: &str, dir: &Path, profile: Option<&str>) -> Vec<String> {
        match parse(yaml, dir, Path::new("exp.yaml"), profile) {
            Ok(_) => panic!("expected problems"),
            Err(e) => e.problems.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn has(ps: &[String], needle: &str) -> bool {
        ps.iter().any(|p| p.contains(needle))
    }

    fn with_sweep(dir: &Path, sweep: &str, quantized: bool) -> (Experiment, Build) {
        let q = if quantized {
            "\n    quantization: { scalar: { type: int8 } }"
        } else {
            ""
        };
        let yaml = format!("{MINIMAL}{q}\nsweep: {sweep}\n");
        let e = ok(&yaml, dir, None);
        let b = e.builds[0].clone();
        (e, b)
    }

    fn labels(e: &Experiment, b: &Build) -> Vec<String> {
        e.settings_for(b).iter().map(Setting::label).collect()
    }

    #[test]
    fn minimal_file_gets_all_defaults() {
        let d = fixture();
        let e = ok(MINIMAL, d.path(), None);
        assert_eq!(e.name, "demo");
        assert_eq!(e.qdrant.url_env, "QDRANT_URL");
        assert_eq!(e.qdrant.grpc_url_env, "QDRANT_GRPC_URL");
        assert_eq!(e.qdrant.api_key_env, "QDRANT_API_KEY");
        assert_eq!(e.qdrant.collection_prefix, "jingra");
        assert_eq!(e.qdrant.version, None);
        assert_eq!(e.distance, Distance::Cosine);
        assert_eq!(e.top_k, vec![10]);
        assert_eq!(
            e.ingest,
            IngestOptions {
                clients: 4,
                batch: 1000,
                queue: 8,
                retries: 10,
                wait_indexed: Duration::from_secs(4 * 3600),
                replace: true
            }
        );
        assert_eq!(
            e.measure,
            MeasureOptions {
                workers: 4,
                warmup: 1,
                rounds: 3,
                keep_per_query: false,
                timeout: Duration::from_secs(30)
            }
        );
        assert_eq!(e.results, "file://./results");
        assert_eq!(e.report.out, d.path().join("./report"));
        assert_eq!(e.report.target_recall, 0.95);
        assert!(e.report.charts);
        assert_eq!(e.report.title, None);
        assert_eq!(e.sweep, Sweep::default());
        assert_eq!(e.hnsw, None);
        assert_eq!(e.base_dir, d.path());
    }

    #[test]
    fn locations_resolve_to_file_folder_and_url() {
        let d = fixture();
        let e = ok(MINIMAL, d.path(), None);
        assert_eq!(
            e.corpus.location,
            Location::File(d.path().join("corpus.parquet"))
        );
        assert_eq!(
            e.queries.location,
            Location::Folder(d.path().join("queries"))
        );
        assert_eq!(e.queries.truth, TruthSource::Field("neighbors".into()));
        assert_eq!(e.queries.id_field, None);
        let yaml = MINIMAL.replace("corpus.parquet", "https://example.com/v.parquet");
        let e = ok(&yaml, d.path(), None);
        assert_eq!(
            e.corpus.location,
            Location::Url("https://example.com/v.parquet".into())
        );
    }

    #[test]
    fn full_file_parses() {
        let d = fixture();
        let yaml = "
name: glove
qdrant:
  url_env: MY_URL
  grpc_url_env: MY_GRPC
  api_key_env: MY_KEY
  version: 1.20.3
  collection_prefix: bench
distance: Euclid
top_k: [10, 100]
corpus: { path: corpus.parquet, id: pid, vector: emb }
queries:
  path: queries
  id: qid
  vector: emb
  truth_file: golden.jsonl
  limit: 500
hnsw: { m: 16, ef_construct: 100 }
builds:
  - name: float32
    group: baseline
  - name: m32
    hnsw: { m: 32 }
  - name: scalar
    quantization: { scalar: { type: int8, quantile: 0.99 } }
    datatype: float16
    on_disk: true
    collection: { shard_number: 2 }
sweep:
  hnsw_ef: [32, 64]
  oversampling: [1.0, 2.5]
  rescore: true
ingest: { clients: 2, batch: 50, queue: 3, retries: 0, wait_indexed: 0, replace: false }
measure: { workers: 8, warmup: 0, rounds: 5, keep_per_query: true, timeout: 90 }
results: s3://bucket/results
report: { out: out, title: GloVe, target_recall: 0.9, charts: false }
";
        let e = ok(yaml, d.path(), None);
        assert_eq!(e.qdrant.version.as_deref(), Some("1.20.3"));
        assert_eq!(e.qdrant.collection_prefix, "bench");
        assert_eq!(e.distance, Distance::Euclid);
        assert_eq!(e.top_k, vec![10, 100]);
        assert_eq!(
            e.queries.truth,
            TruthSource::File(d.path().join("golden.jsonl"))
        );
        assert_eq!(e.queries.limit, Some(500));
        assert_eq!(e.queries.id_field.as_deref(), Some("qid"));
        assert_eq!(e.builds.len(), 3);
        assert_eq!(e.builds[0].group.as_deref(), Some("baseline"));
        assert!(e.builds[2].is_quantized());
        assert_eq!(e.builds[2].datatype.as_deref(), Some("float16"));
        assert_eq!(e.builds[2].on_disk, Some(true));
        assert_eq!(
            e.builds[2].collection,
            Some(serde_json::json!({"shard_number": 2}))
        );
        assert_eq!(e.sweep.rescore, vec![true]);
        assert_eq!(e.sweep.oversampling, vec![1.0, 2.5]);
        assert_eq!(e.ingest.wait_indexed, Duration::ZERO);
        assert!(!e.ingest.replace);
        assert_eq!(e.measure.timeout, Duration::from_secs(90));
        assert!(e.measure.keep_per_query);
        assert_eq!(e.results, "s3://bucket/results");
        assert_eq!(e.report.out, d.path().join("out"));
        assert!(!e.report.charts);
        assert_eq!(
            e.hnsw_for(&e.builds[0]),
            Hnsw {
                m: Some(16),
                ef_construct: Some(100)
            }
        );
        assert_eq!(
            e.hnsw_for(&e.builds[1]),
            Hnsw {
                m: Some(32),
                ef_construct: Some(100)
            }
        );
    }

    #[test]
    fn hnsw_for_without_any_hnsw_is_empty() {
        let d = fixture();
        let e = ok(MINIMAL, d.path(), None);
        assert_eq!(e.hnsw_for(&e.builds[0]), Hnsw::default());
    }

    #[test]
    fn unknown_keys_are_reported_with_paths() {
        let d = fixture();
        let yaml = format!(
            "{MINIMAL}  - name: b2\n    hnws: {{ m: 8 }}\nsweeep: {{}}\nmeasure: {{ round: 2 }}\nqdrant: {{ urll: x }}\n"
        );
        let ps = problems(&yaml, d.path(), None);
        assert!(has(&ps, "builds[1].hnws: unknown key"), "{ps:?}");
        assert!(has(&ps, "sweeep: unknown key"), "{ps:?}");
        assert!(has(&ps, "measure.round: unknown key"), "{ps:?}");
        assert!(has(&ps, "qdrant.urll: unknown key"), "{ps:?}");
    }

    #[test]
    fn all_problems_are_collected() {
        let d = fixture();
        let yaml = "
distance: chebyshev
top_k: [0, x]
corpus: { path: missing.parquet }
queries: { path: queries, vector: v, truth: n, truth_file: golden.jsonl }
builds:
  - name: a
  - name: a
  - group: g
sweep: { hnsw_ef: [], rescore: [yes, 1] }
ingest: { clients: 0, wait_indexed: soon }
measure: { rounds: 0, timeout: 0 }
results: http://nope
report: { target_recall: 2 }
";
        let ps = problems(yaml, d.path(), None);
        for needle in [
            "name: missing required key",
            "distance: unknown distance",
            "top_k[0]: must be at least 1",
            "top_k[1]: expected a non-negative integer",
            "corpus.path: does not exist",
            "corpus.id: missing required key",
            "corpus.vector: missing required key",
            "queries.truth_file: give either",
            "builds[1].name: duplicate build name `a`",
            "builds[2].name: missing required key",
            "sweep.hnsw_ef: must not be an empty list",
            "sweep.rescore[1]: expected true or false",
            "ingest.clients: must be at least 1",
            "ingest.wait_indexed: invalid duration",
            "measure.rounds: must be at least 1",
            "measure.timeout: must be greater than 0",
            "results: `http://nope` must start with",
            "report.target_recall: must be greater than 0",
        ] {
            assert!(has(&ps, needle), "missing {needle:?} in {ps:?}");
        }
    }

    #[test]
    fn yaml_bool_words_are_strings_in_yaml_1_2() {
        // `yes` is not a boolean in YAML 1.2, so it is a type problem.
        let d = fixture();
        let ps = problems(
            &format!("{MINIMAL}sweep: {{ exact: yes }}\n"),
            d.path(),
            None,
        );
        assert!(has(&ps, "sweep.exact: expected true or false"), "{ps:?}");
    }

    #[test]
    fn missing_sections_are_problems() {
        let d = fixture();
        let ps = problems("name: x\n", d.path(), None);
        for needle in [
            "distance: missing",
            "top_k: missing",
            "corpus: missing",
            "queries: missing",
            "builds: missing",
        ] {
            assert!(has(&ps, needle), "missing {needle:?} in {ps:?}");
        }
    }

    #[test]
    fn empty_builds_and_wrong_shapes() {
        let d = fixture();
        let yaml = MINIMAL.replace("builds:\n  - name: float32", "builds: []");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "builds: must not be an empty list"
        ));
        let yaml = MINIMAL.replace("builds:\n  - name: float32", "builds: { a: 1 }");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "builds: expected a list, got a mapping"
        ));
        let yaml = format!("{MINIMAL}    quantization: int8\n");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "builds[0].quantization: expected a mapping"
        ));
        let yaml = format!("{MINIMAL}    hnsw: {{ m: -1 }}\n");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "builds[0].hnsw.m: expected a non-negative integer"
        ));
        assert!(has(
            &problems("- a\n", d.path(), None),
            "expected a mapping, got a list"
        ));
    }

    #[test]
    fn invalid_yaml_is_one_problem() {
        let d = fixture();
        let ps = problems("name: [unclosed\n", d.path(), None);
        assert_eq!(ps.len(), 1);
        assert!(ps[0].contains("not valid YAML"));
    }

    #[test]
    fn queries_need_truth_and_truth_file_must_exist() {
        let d = fixture();
        let yaml = MINIMAL.replace(", truth: neighbors", "");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "queries.truth: missing required key"
        ));
        let yaml = MINIMAL.replace("truth: neighbors", "truth_file: nope.jsonl");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "queries.truth_file: file does not exist"
        ));
        let yaml = MINIMAL.replace("truth: neighbors", "truth: neighbors, limit: 0");
        assert!(has(
            &problems(&yaml, d.path(), None),
            "queries.limit: must be at least 1"
        ));
    }

    #[test]
    fn scalars_count_as_one_element_lists() {
        let d = fixture();
        let (e, _) = with_sweep(
            d.path(),
            "{ hnsw_ef: 64, oversampling: 2, exact: false }",
            true,
        );
        assert_eq!(e.sweep.hnsw_ef, vec![64]);
        assert_eq!(e.sweep.oversampling, vec![2.0]);
        assert_eq!(e.sweep.exact, vec![false]);
    }

    #[test]
    fn distance_is_case_insensitive() {
        let d = fixture();
        for (text, want) in [
            ("dot", Distance::Dot),
            ("MANHATTAN", Distance::Manhattan),
            ("Cosine", Distance::Cosine),
        ] {
            let e = ok(
                &MINIMAL.replace("distance: cosine", &format!("distance: {text}")),
                d.path(),
                None,
            );
            assert_eq!(e.distance, want);
        }
        assert_eq!(Distance::Euclid.qdrant_name(), "Euclid");
    }

    #[test]
    fn unquantized_builds_use_only_hnsw_ef_exact_indexed_only() {
        let d = fixture();
        let (e, b) = with_sweep(
            d.path(),
            "{ hnsw_ef: [32, 64], oversampling: [1, 2], rescore: [true, false], ignore: [true] }",
            false,
        );
        assert_eq!(
            labels(&e, &b),
            vec!["hnsw_ef=32 top_k=10", "hnsw_ef=64 top_k=10"]
        );
    }

    #[test]
    fn oversampling_only_with_rescore_true() {
        let d = fixture();
        let (e, b) = with_sweep(
            d.path(),
            "{ hnsw_ef: [64], oversampling: [1.0, 2.0], rescore: [true, false] }",
            true,
        );
        assert_eq!(
            labels(&e, &b),
            vec![
                "hnsw_ef=64 oversampling=1 rescore=true top_k=10",
                "hnsw_ef=64 rescore=false top_k=10",
                "hnsw_ef=64 oversampling=2 rescore=true top_k=10",
            ]
        );
    }

    #[test]
    fn oversampling_applies_when_rescore_not_swept() {
        let d = fixture();
        let (e, b) = with_sweep(d.path(), "{ oversampling: [1.5, 3] }", true);
        assert_eq!(
            labels(&e, &b),
            vec!["oversampling=1.5 top_k=10", "oversampling=3 top_k=10"]
        );
    }

    #[test]
    fn exact_drops_hnsw_ef_and_collapses() {
        let d = fixture();
        let (e, b) = with_sweep(
            d.path(),
            "{ hnsw_ef: [32, 64], exact: [false, true] }",
            false,
        );
        assert_eq!(
            labels(&e, &b),
            vec![
                "exact=false hnsw_ef=32 top_k=10",
                "exact=true top_k=10",
                "exact=false hnsw_ef=64 top_k=10"
            ]
        );
    }

    #[test]
    fn top_k_multiplies_and_comes_first() {
        let d = fixture();
        let yaml =
            MINIMAL.replace("top_k: 10", "top_k: [10, 100]") + "sweep: { hnsw_ef: [32, 64] }\n";
        let e = ok(&yaml, d.path(), None);
        let s = e.settings_for(&e.builds[0]);
        let got: Vec<(u64, Option<u64>)> = s.iter().map(|s| (s.top_k, s.hnsw_ef)).collect();
        assert_eq!(
            got,
            vec![
                (10, Some(32)),
                (10, Some(64)),
                (100, Some(32)),
                (100, Some(64))
            ]
        );
    }

    #[test]
    fn nothing_swept_gives_one_setting_per_top_k() {
        let d = fixture();
        let e = ok(
            &MINIMAL.replace("top_k: 10", "top_k: [1, 5]"),
            d.path(),
            None,
        );
        let s = e.settings_for(&e.builds[0]);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].label(), "top_k=1");
        assert_eq!(s[1].label(), "top_k=5");
    }

    #[test]
    fn full_quantized_sweep_order_and_count() {
        let d = fixture();
        let (e, b) = with_sweep(
            d.path(),
            "{ hnsw_ef: [16], oversampling: [2], rescore: [false, true], ignore: [false, true], exact: [false], indexed_only: [true] }",
            true,
        );
        assert_eq!(
            labels(&e, &b),
            vec![
                "exact=false hnsw_ef=16 ignore=false indexed_only=true rescore=false top_k=10",
                "exact=false hnsw_ef=16 ignore=true indexed_only=true rescore=false top_k=10",
                "exact=false hnsw_ef=16 ignore=false indexed_only=true oversampling=2 rescore=true top_k=10",
                "exact=false hnsw_ef=16 ignore=true indexed_only=true oversampling=2 rescore=true top_k=10",
            ]
        );
    }

    #[test]
    fn label_and_params_format() {
        let s = Setting {
            top_k: 10,
            hnsw_ef: Some(64),
            oversampling: Some(2.0),
            rescore: Some(true),
            ignore: None,
            exact: None,
            indexed_only: None,
        };
        assert_eq!(s.label(), "hnsw_ef=64 oversampling=2 rescore=true top_k=10");
        let p = s.params();
        assert_eq!(
            p.keys().cloned().collect::<Vec<_>>(),
            vec!["hnsw_ef", "oversampling", "rescore", "top_k"]
        );
        assert_eq!(p["hnsw_ef"], serde_json::json!(64));
        assert_eq!(p["oversampling"].as_f64(), Some(2.0));
        assert_eq!(p["rescore"], serde_json::json!(true));
        assert_eq!(p["top_k"], serde_json::json!(10));
        let s = Setting {
            oversampling: Some(1.5),
            hnsw_ef: None,
            rescore: None,
            exact: Some(true),
            ..s
        };
        assert_eq!(s.label(), "exact=true oversampling=1.5 top_k=10");
    }

    #[test]
    fn collection_names_are_sanitized() {
        let d = fixture();
        let yaml = MINIMAL
            .replace("name: demo", "name: GloVe 100")
            .replace("name: float32", "name: Scalar.Int8/x_y");
        let e = ok(&yaml, d.path(), None);
        assert_eq!(
            e.collection_name(&e.builds[0]),
            "jingra-glove-100-scalar-int8-x_y"
        );
    }

    #[test]
    fn select_builds_in_file_order() {
        let d = fixture();
        let yaml = format!("{MINIMAL}  - name: b\n  - name: c\n");
        let e = ok(&yaml, d.path(), None);
        let names = |v: Vec<&Build>| v.iter().map(|b| b.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(e.select_builds(&[]).unwrap()),
            vec!["float32", "b", "c"]
        );
        assert_eq!(
            names(e.select_builds(&["c".into(), "float32".into()]).unwrap()),
            vec!["float32", "c"]
        );
        let err = e
            .select_builds(&["c".into(), "zz".into(), "yy".into()])
            .unwrap_err();
        assert!(
            err.contains("zz") && err.contains("yy") && err.contains("unknown builds"),
            "{err}"
        );
    }

    const PROFILED: &str = "
sweep: { hnsw_ef: [32, 64, 128], exact: [false] }
measure: { rounds: 5, workers: 2 }
profiles:
  quick:
    builds: [float32, c]
    sweep: { hnsw_ef: [16] }
    measure: { rounds: 1 }
    ingest: { clients: 1 }
    report: { charts: false }
  other:
    builds: b
";

    fn profiled() -> String {
        format!("{MINIMAL}  - name: b\n  - name: c\n{PROFILED}")
    }

    #[test]
    fn profile_applies_subset_and_merges() {
        let d = fixture();
        let e = ok(&profiled(), d.path(), Some("quick"));
        assert_eq!(
            e.builds.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            vec!["float32", "c"]
        );
        assert_eq!(e.sweep.hnsw_ef, vec![16]);
        assert_eq!(e.sweep.exact, vec![false]);
        assert_eq!(e.measure.rounds, 1);
        assert_eq!(e.measure.workers, 2);
        assert_eq!(e.ingest.clients, 1);
        assert_eq!(e.ingest.batch, 1000);
        assert!(!e.report.charts);
        assert_eq!(e.report.target_recall, 0.95);

        let e = ok(&profiled(), d.path(), Some("other"));
        assert_eq!(e.builds.len(), 1);
        assert_eq!(e.builds[0].name, "b");
        assert_eq!(e.measure.rounds, 5);

        let e = ok(&profiled(), d.path(), None);
        assert_eq!(e.builds.len(), 3);
        assert_eq!(e.sweep.hnsw_ef, vec![32, 64, 128]);
    }

    #[test]
    fn unknown_profile_is_a_problem() {
        let d = fixture();
        let ps = problems(&profiled(), d.path(), Some("nope"));
        assert!(has(&ps, "profiles: no profile named `nope`"), "{ps:?}");
        let ps = problems(MINIMAL, d.path(), Some("quick"));
        assert!(has(&ps, "no profile named `quick`"), "{ps:?}");
    }

    #[test]
    fn profiles_are_validated_even_when_not_selected() {
        let d = fixture();
        let yaml = format!(
            "{MINIMAL}profiles:\n  bad:\n    builds: [float32, ghost]\n    sweep: {{ hnsw_ef: [x] }}\n    measure: {{ rounds: 0, typo: 1 }}\n    ingest: {{ batch: -2 }}\n    report: {{ charts: maybe }}\n    extra: 1\n  notmap: 3\n"
        );
        let ps = problems(&yaml, d.path(), None);
        for needle in [
            "profiles.bad.builds[1]: unknown build `ghost`",
            "profiles.bad.sweep.hnsw_ef[0]: expected a non-negative integer",
            "profiles.bad.measure.rounds: must be at least 1",
            "profiles.bad.measure.typo: unknown key",
            "profiles.bad.ingest.batch: expected a non-negative integer",
            "profiles.bad.report.charts: expected true or false",
            "profiles.bad.extra: unknown key",
            "profiles.notmap: expected a mapping",
        ] {
            assert!(has(&ps, needle), "missing {needle:?} in {ps:?}");
        }
    }

    #[test]
    fn load_reads_the_file_and_uses_its_folder() {
        let d = fixture();
        let path = d.path().join("exp.yaml");
        fs::write(&path, MINIMAL).unwrap();
        let e = load(&path, None).unwrap();
        assert_eq!(e.base_dir, d.path());
        assert_eq!(
            e.corpus.location,
            Location::File(d.path().join("corpus.parquet"))
        );
        let err = load(&d.path().join("missing.yaml"), None).unwrap_err();
        assert_eq!(err.problems.len(), 1);
        assert!(err.to_string().contains("cannot read"));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_duration("4h").unwrap(), Duration::from_secs(14400));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_duration("1h2m3s").unwrap(), Duration::from_secs(3723));
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
        assert_eq!(
            parse_duration(" 250ms ").unwrap(),
            Duration::from_millis(250)
        );
        assert!(parse_duration("").unwrap_err().contains("empty"));
        assert!(
            parse_duration("10x")
                .unwrap_err()
                .contains("unknown unit `x`")
        );
        assert!(parse_duration("1h30").unwrap_err().contains("needs a unit"));
        assert!(parse_duration("h").is_err());
        assert!(parse_duration("-5s").is_err());
        assert!(parse_duration("1.5h").is_err());
    }

    #[test]
    fn yaml_durations_accept_strings_and_integers() {
        let d = fixture();
        let e = ok(
            &format!("{MINIMAL}ingest: {{ wait_indexed: 1h30m }}\nmeasure: {{ timeout: 5 }}\n"),
            d.path(),
            None,
        );
        assert_eq!(e.ingest.wait_indexed, Duration::from_secs(5400));
        assert_eq!(e.measure.timeout, Duration::from_secs(5));
        let ps = problems(
            &format!("{MINIMAL}measure: {{ timeout: true }}\n"),
            d.path(),
            None,
        );
        assert!(has(&ps, "measure.timeout: expected a duration"), "{ps:?}");
    }

    #[test]
    fn invalid_display_lists_every_problem() {
        let d = fixture();
        let err = parse("name: x\n", d.path(), Path::new("exp.yaml"), None).unwrap_err();
        let text = err.to_string();
        assert!(text.starts_with(&format!("{} problem(s) in exp.yaml:", err.problems.len())));
        assert!(text.contains("  - builds: missing required key"));
    }
}
