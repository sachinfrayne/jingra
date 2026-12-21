//! Reading vectors and queries (SPEC.md section 3): Parquet, NDJSON, folders, URLs, ids, truth.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, FixedSizeListArray, Float16Array, Float32Array, Float64Array, Int64Array,
    LargeListArray, ListArray, StringArray, UInt64Array,
};
use arrow::compute::cast;
use arrow::datatypes::DataType;
use arrow::record_batch::RecordBatch;
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::{ParquetRecordBatchReader, ParquetRecordBatchReaderBuilder};

use crate::experiment::{CorpusSpec, Location, QueriesSpec, TruthSource};

/// An id as written in the user's file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RawId {
    Int(i64),
    Text(String),
}

impl std::fmt::Display for RawId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RawId::Int(n) => write!(f, "{n}"),
            RawId::Text(s) => write!(f, "{s}"),
        }
    }
}

/// An id as Qdrant stores it (SPEC 3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PointId {
    Num(u64),
    Uuid(uuid::Uuid),
}

/// Fixed namespace for mapping arbitrary ids to UUID v5. Never change it: stored collections and
/// truth files depend on it.
pub const ID_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x6a1f_3c2e_9b4d_4e7a_8c15_2d0f_7b39_e641);

/// SPEC 3.2: non-negative integers and UUID strings as they are; everything else (negative
/// integers, other strings, integers written as strings stay strings) to UUID v5 of its text.
pub fn point_id(raw: &RawId) -> PointId {
    match raw {
        RawId::Int(n) if *n >= 0 => PointId::Num(*n as u64),
        RawId::Text(s) => match uuid::Uuid::try_parse(s) {
            Ok(u) => PointId::Uuid(u),
            Err(_) => PointId::Uuid(uuid::Uuid::new_v5(&ID_NAMESPACE, s.as_bytes())),
        },
        RawId::Int(_) => PointId::Uuid(uuid::Uuid::new_v5(
            &ID_NAMESPACE,
            raw.to_string().as_bytes(),
        )),
    }
}

impl std::fmt::Display for PointId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PointId::Num(n) => write!(f, "{n}"),
            PointId::Uuid(u) => write!(f, "{u}"),
        }
    }
}

/// One corpus row.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: RawId,
    pub vector: Vec<f32>,
}

/// One query with its truth, already mapped to point ids.
#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    pub id: RawId,
    pub vector: Arc<[f32]>,
    /// Correct ids, best first.
    pub truth: Vec<PointId>,
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("{path}: {message}")]
    File { path: PathBuf, message: String },
    #[error("{path}, row {row}: {message}")]
    Row {
        path: PathBuf,
        row: usize,
        message: String,
    },
    #[error("download of {url} failed: {message}")]
    Download { url: String, message: String },
    #[error("{0}")]
    Other(String),
}

fn file_err(path: &Path, message: impl Into<String>) -> SourceError {
    SourceError::File {
        path: path.to_path_buf(),
        message: message.into(),
    }
}

fn row_err(path: &Path, row: usize, message: impl Into<String>) -> SourceError {
    SourceError::Row {
        path: path.to_path_buf(),
        row,
        message: message.into(),
    }
}

/// What [`inspect_corpus`] learns without keeping vectors in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorpusInfo {
    pub files: Vec<PathBuf>,
    pub rows: u64,
    pub dimension: usize,
}

// ---------------------------------------------------------------------------------------------
// Formats

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Parquet,
    Json,
}

fn format_of(path: &Path) -> Result<Format, SourceError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("parquet") => Ok(Format::Parquet),
        Some("ndjson") | Some("jsonl") => Ok(Format::Json),
        _ => Err(file_err(
            path,
            "unsupported file type, expected .parquet, .ndjson or .jsonl",
        )),
    }
}

/// Which fields to read from a file.
#[derive(Debug, Clone)]
struct Fields {
    id: Option<String>,
    vector: String,
    truth: Option<String>,
}

/// One decoded record. `row` is the row used in error messages: 0-based index for Parquet,
/// 1-based line number for NDJSON.
#[derive(Debug)]
struct Rec {
    row: usize,
    id: Option<RawId>,
    vector: Vec<f32>,
    truth: Option<Vec<RawId>>,
}

enum FileReader {
    Parquet {
        path: PathBuf,
        reader: ParquetRecordBatchReader,
        next_row: usize,
        fields: Fields,
    },
    Json {
        path: PathBuf,
        lines: std::io::Lines<BufReader<File>>,
        line: usize,
        chunk: usize,
        fields: Fields,
    },
}

impl FileReader {
    fn open(path: &Path, fields: &Fields, chunk: usize) -> Result<Self, SourceError> {
        let chunk = chunk.max(1);
        match format_of(path)? {
            Format::Parquet => {
                let file =
                    File::open(path).map_err(|e| file_err(path, format!("cannot open: {e}")))?;
                let builder = ParquetRecordBatchReaderBuilder::try_new(file)
                    .map_err(|e| file_err(path, format!("not a readable Parquet file: {e}")))?;
                let schema = builder.schema().clone();
                let mut wanted: Vec<&str> = vec![fields.vector.as_str()];
                wanted.extend(fields.id.as_deref());
                wanted.extend(fields.truth.as_deref());
                let mut roots = Vec::new();
                for name in wanted {
                    match schema.index_of(name) {
                        Ok(i) => roots.push(i),
                        Err(_) => {
                            let have: Vec<&str> =
                                schema.fields().iter().map(|f| f.name().as_str()).collect();
                            return Err(file_err(
                                path,
                                format!("no column \"{name}\" (columns: {})", have.join(", ")),
                            ));
                        }
                    }
                }
                let mask = ProjectionMask::roots(builder.parquet_schema(), roots);
                let reader = builder
                    .with_projection(mask)
                    .with_batch_size(chunk)
                    .build()
                    .map_err(|e| file_err(path, format!("cannot read Parquet: {e}")))?;
                Ok(FileReader::Parquet {
                    path: path.to_path_buf(),
                    reader,
                    next_row: 0,
                    fields: fields.clone(),
                })
            }
            Format::Json => {
                let file =
                    File::open(path).map_err(|e| file_err(path, format!("cannot open: {e}")))?;
                Ok(FileReader::Json {
                    path: path.to_path_buf(),
                    lines: BufReader::new(file).lines(),
                    line: 0,
                    chunk,
                    fields: fields.clone(),
                })
            }
        }
    }

    /// Next chunk of records, None at end of file.
    fn next_chunk(&mut self) -> Option<Result<Vec<Rec>, SourceError>> {
        match self {
            FileReader::Parquet {
                path,
                reader,
                next_row,
                fields,
            } => {
                let batch = match reader.next()? {
                    Ok(b) => b,
                    Err(e) => {
                        return Some(Err(file_err(path, format!("cannot read Parquet: {e}"))));
                    }
                };
                let first = *next_row;
                *next_row += batch.num_rows();
                Some(decode_batch(path, &batch, fields, first))
            }
            FileReader::Json {
                path,
                lines,
                line,
                chunk,
                fields,
            } => {
                let mut out = Vec::new();
                while out.len() < *chunk {
                    let text = match lines.next() {
                        None => break,
                        Some(Ok(t)) => t,
                        Some(Err(e)) => {
                            return Some(Err(row_err(
                                path,
                                *line + 1,
                                format!("cannot read: {e}"),
                            )));
                        }
                    };
                    *line += 1;
                    if text.trim().is_empty() {
                        continue;
                    }
                    match decode_json_line(&text, fields) {
                        Ok(mut rec) => {
                            rec.row = *line;
                            out.push(rec);
                        }
                        Err(m) => return Some(Err(row_err(path, *line, m))),
                    }
                }
                if out.is_empty() { None } else { Some(Ok(out)) }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// NDJSON

fn json_id(v: &serde_json::Value) -> Result<RawId, String> {
    match v {
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(RawId::Int(i)),
            None if n.as_u64().is_some() => Err(format!(
                "id {n} is larger than the largest signed 64-bit integer"
            )),
            None => Err(format!("id {n} is not an integer")),
        },
        serde_json::Value::String(s) => Ok(RawId::Text(s.clone())),
        serde_json::Value::Null => Err("id is null".into()),
        other => Err(format!(
            "id must be an integer or a string, found {}",
            json_kind(other)
        )),
    }
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "a boolean",
        serde_json::Value::Number(_) => "a number",
        serde_json::Value::String(_) => "a string",
        serde_json::Value::Array(_) => "an array",
        serde_json::Value::Object(_) => "an object",
    }
}

fn json_vector(v: &serde_json::Value, field: &str) -> Result<Vec<f32>, String> {
    let arr = match v {
        serde_json::Value::Array(a) => a,
        serde_json::Value::Null => return Err(format!("\"{field}\" is null")),
        other => {
            return Err(format!(
                "\"{field}\" must be an array of numbers, found {}",
                json_kind(other)
            ));
        }
    };
    arr.iter()
        .enumerate()
        .map(|(i, x)| {
            x.as_f64()
                .map(|f| f as f32)
                .ok_or_else(|| format!("\"{field}\" element {i} is {}, not a number", json_kind(x)))
        })
        .collect()
}

fn json_id_list(v: &serde_json::Value, field: &str) -> Result<Vec<RawId>, String> {
    match v {
        serde_json::Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, x)| json_id(x).map_err(|m| format!("\"{field}\" element {i}: {m}")))
            .collect(),
        serde_json::Value::Null => Ok(Vec::new()),
        other => Err(format!(
            "\"{field}\" must be an array of ids, found {}",
            json_kind(other)
        )),
    }
}

fn decode_json_line(text: &str, fields: &Fields) -> Result<Rec, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| format!("expected a JSON object, found {}", json_kind(&value)))?;
    let get = |name: &str| {
        obj.get(name)
            .ok_or_else(|| format!("missing field \"{name}\""))
    };
    let id = match &fields.id {
        Some(name) => Some(json_id(get(name)?).map_err(|m| format!("\"{name}\": {m}"))?),
        None => None,
    };
    let vector = json_vector(get(&fields.vector)?, &fields.vector)?;
    let truth = match &fields.truth {
        Some(name) => Some(json_id_list(get(name)?, name)?),
        None => None,
    };
    Ok(Rec {
        row: 0,
        id,
        vector,
        truth,
    })
}

// ---------------------------------------------------------------------------------------------
// Parquet / Arrow decoding

enum ColErr {
    /// The column as a whole is unusable.
    Type(String),
    /// A problem in one row, index within the batch.
    Row(usize, String),
}

fn decode_batch(
    path: &Path,
    batch: &RecordBatch,
    fields: &Fields,
    first: usize,
) -> Result<Vec<Rec>, SourceError> {
    let lift = |name: &str, e: ColErr| match e {
        ColErr::Type(m) => file_err(path, format!("column \"{name}\": {m}")),
        ColErr::Row(i, m) => row_err(path, first + i, format!("column \"{name}\": {m}")),
    };
    let column = |name: &str| {
        batch
            .column_by_name(name)
            .cloned()
            .ok_or_else(|| file_err(path, format!("no column \"{name}\"")))
    };
    let vectors = decode_vectors(&column(&fields.vector)?).map_err(|e| lift(&fields.vector, e))?;
    let ids = match &fields.id {
        Some(name) => Some(decode_ids(&column(name)?).map_err(|e| lift(name, e))?),
        None => None,
    };
    let truths = match &fields.truth {
        Some(name) => Some(decode_truth(&column(name)?).map_err(|e| lift(name, e))?),
        None => None,
    };
    let mut ids = ids.map(Vec::into_iter);
    let mut truths = truths.map(Vec::into_iter);
    let mut out = Vec::with_capacity(vectors.len());
    for (i, vector) in vectors.into_iter().enumerate() {
        let id = ids.as_mut().and_then(Iterator::next);
        let truth = truths
            .as_mut()
            .and_then(Iterator::next)
            .map(Option::unwrap_or_default);
        out.push(Rec {
            row: first + i,
            id,
            vector,
            truth,
        });
    }
    Ok(out)
}

/// Float values of a list's child array.
enum Floats<'a> {
    F32(&'a Float32Array),
    F16(&'a Float16Array),
    F64(&'a Float64Array),
}

impl<'a> Floats<'a> {
    fn new(values: &'a ArrayRef) -> Result<Self, ColErr> {
        let any = values.as_any();
        match values.data_type() {
            DataType::Float32 => Ok(Floats::F32(any.downcast_ref().expect("float32"))),
            DataType::Float16 => Ok(Floats::F16(any.downcast_ref().expect("float16"))),
            DataType::Float64 => Ok(Floats::F64(any.downcast_ref().expect("float64"))),
            other => Err(ColErr::Type(format!(
                "vector elements must be float32, float16 or float64, found {other}"
            ))),
        }
    }

    fn has_nulls(&self, start: usize, len: usize) -> bool {
        let arr: &dyn Array = match self {
            Floats::F32(a) => *a,
            Floats::F16(a) => *a,
            Floats::F64(a) => *a,
        };
        arr.null_count() > 0 && (start..start + len).any(|j| arr.is_null(j))
    }

    fn read(&self, start: usize, len: usize) -> Vec<f32> {
        match self {
            Floats::F32(a) => a.values()[start..start + len].to_vec(),
            Floats::F16(a) => a.values()[start..start + len]
                .iter()
                .map(|x| x.to_f32())
                .collect(),
            Floats::F64(a) => a.values()[start..start + len]
                .iter()
                .map(|&x| x as f32)
                .collect(),
        }
    }
}

/// (start, len) of each row of a list-like column, None for a null row.
type Ranges = Vec<Option<(usize, usize)>>;

fn list_ranges(col: &ArrayRef) -> Result<(Ranges, ArrayRef), ColErr> {
    let any = col.as_any();
    let n = col.len();
    let mut ranges = Vec::with_capacity(n);
    let values = match col.data_type() {
        DataType::List(_) => {
            let l: &ListArray = any.downcast_ref().expect("list");
            let off = l.value_offsets();
            for i in 0..n {
                ranges.push(
                    (!l.is_null(i)).then(|| (off[i] as usize, (off[i + 1] - off[i]) as usize)),
                );
            }
            l.values().clone()
        }
        DataType::LargeList(_) => {
            let l: &LargeListArray = any.downcast_ref().expect("large list");
            let off = l.value_offsets();
            for i in 0..n {
                ranges.push(
                    (!l.is_null(i)).then(|| (off[i] as usize, (off[i + 1] - off[i]) as usize)),
                );
            }
            l.values().clone()
        }
        DataType::FixedSizeList(_, size) => {
            let l: &FixedSizeListArray = any.downcast_ref().expect("fixed size list");
            let size = *size as usize;
            for i in 0..n {
                ranges.push((!l.is_null(i)).then(|| (l.value_offset(i) as usize, size)));
            }
            l.values().clone()
        }
        other => {
            return Err(ColErr::Type(format!(
                "expected a list column, found {other}"
            )));
        }
    };
    Ok((ranges, values))
}

fn decode_vectors(col: &ArrayRef) -> Result<Vec<Vec<f32>>, ColErr> {
    let (ranges, values) = list_ranges(col)?;
    let floats = Floats::new(&values)?;
    ranges
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            let (start, len) = r.ok_or_else(|| ColErr::Row(i, "vector is null".into()))?;
            if floats.has_nulls(start, len) {
                return Err(ColErr::Row(i, "vector contains a null element".into()));
            }
            Ok(floats.read(start, len))
        })
        .collect()
}

/// Ids of a flat array (integers or strings), None for nulls.
fn id_values(arr: &ArrayRef) -> Result<Vec<Option<RawId>>, ColErr> {
    let dt = arr.data_type();
    if *dt == DataType::UInt64 {
        let a: &UInt64Array = arr.as_any().downcast_ref().expect("uint64");
        return a
            .iter()
            .enumerate()
            .map(|(i, v)| match v {
                None => Ok(None),
                Some(v) => i64::try_from(v).map(|v| Some(RawId::Int(v))).map_err(|_| {
                    ColErr::Row(
                        i,
                        format!("id {v} is larger than the largest signed 64-bit integer"),
                    )
                }),
            })
            .collect();
    }
    if dt.is_integer() {
        let c = cast(arr, &DataType::Int64).map_err(|e| ColErr::Type(e.to_string()))?;
        let a: &Int64Array = c.as_any().downcast_ref().expect("int64");
        return Ok(a.iter().map(|v| v.map(RawId::Int)).collect());
    }
    if matches!(
        dt,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
    ) {
        let c = cast(arr, &DataType::Utf8).map_err(|e| ColErr::Type(e.to_string()))?;
        let a: &StringArray = c.as_any().downcast_ref().expect("utf8");
        return Ok(a
            .iter()
            .map(|v| v.map(|s| RawId::Text(s.to_string())))
            .collect());
    }
    Err(ColErr::Type(format!(
        "ids must be integers or strings, found {dt}"
    )))
}

fn decode_ids(col: &ArrayRef) -> Result<Vec<RawId>, ColErr> {
    id_values(col)?
        .into_iter()
        .enumerate()
        .map(|(i, v)| v.ok_or_else(|| ColErr::Row(i, "id is null".into())))
        .collect()
}

/// Truth lists; a null list is None (reported later as missing truth).
fn decode_truth(col: &ArrayRef) -> Result<Vec<Option<Vec<RawId>>>, ColErr> {
    let (ranges, values) = list_ranges(col)?;
    let ids = id_values(&values).map_err(|e| match e {
        ColErr::Type(m) => ColErr::Type(format!("truth elements: {m}")),
        ColErr::Row(_, m) => ColErr::Type(m),
    })?;
    ranges
        .into_iter()
        .enumerate()
        .map(|(i, r)| match r {
            None => Ok(None),
            Some((start, len)) => ids[start..start + len]
                .iter()
                .map(|v| {
                    v.clone()
                        .ok_or_else(|| ColErr::Row(i, "truth list contains a null".into()))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Resolving locations

/// Resolves a location to local files in name order, downloading a URL into the cache first
/// (`$JINGRA_CACHE`, default `~/.cache/jingra`), checked against `Content-Length` and reused
/// when already complete. A folder must contain at least one `.parquet`, `.ndjson` or `.jsonl`.
pub async fn resolve(location: &Location) -> Result<Vec<PathBuf>, SourceError> {
    match location {
        Location::File(path) => {
            if !path.is_file() {
                return Err(file_err(path, "file not found"));
            }
            format_of(path)?;
            Ok(vec![path.clone()])
        }
        Location::Folder(dir) => list_folder(dir),
        Location::Url(url) => Ok(vec![download(url, &cache_dir()).await?]),
    }
}

fn list_folder(dir: &Path) -> Result<Vec<PathBuf>, SourceError> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| file_err(dir, format!("cannot read folder: {e}")))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| file_err(dir, format!("cannot read folder: {e}")))?;
        let path = entry.path();
        if path.is_file() && format_of(&path).is_ok() {
            files.push(path);
        }
    }
    if files.is_empty() {
        return Err(file_err(
            dir,
            "folder has no .parquet, .ndjson or .jsonl files",
        ));
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(files)
}

/// Cache file name for a URL: short stable hash of the whole URL, then its last path segment.
fn cache_name(url: &url::Url) -> String {
    let last = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .unwrap_or("download");
    let clean: String = last
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_URL, url.as_str().as_bytes())
        .simple()
        .to_string();
    format!("{}-{clean}", &hash[..12])
}

fn content_length(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Downloads `url` into `dir` unless a complete copy is already there.
async fn download(url: &str, dir: &Path) -> Result<PathBuf, SourceError> {
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    let fail = |message: String| SourceError::Download {
        url: url.to_string(),
        message,
    };
    let parsed = url::Url::parse(url).map_err(|e| fail(format!("invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(fail("only http and https URLs can be downloaded".into()));
    }
    let target = dir.join(cache_name(&parsed));
    format_of(&target)
        .map_err(|_| fail("the URL must end in .parquet, .ndjson or .jsonl".into()))?;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| fail(format!("cannot create cache folder {}: {e}", dir.display())))?;

    let existing = tokio::fs::metadata(&target)
        .await
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    let client = reqwest::Client::builder()
        .build()
        .map_err(|e| fail(e.to_string()))?;

    let head_len = match client.head(url).send().await {
        Ok(r) if r.status().is_success() => content_length(&r),
        _ => None,
    };
    if existing.is_some() && existing == head_len {
        tracing::debug!(url, path = %target.display(), "reusing cached download");
        return Ok(target);
    }

    let resp = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| fail(e.to_string()))?;
    let expected = content_length(&resp).or(head_len);
    if existing.is_some() && existing == expected {
        tracing::debug!(url, path = %target.display(), "reusing cached download");
        return Ok(target);
    }

    tracing::info!(url, path = %target.display(), "downloading");
    let mut part_name = target.file_name().expect("file name").to_os_string();
    part_name.push(".part");
    let part = target.with_file_name(part_name);
    let result: Result<u64, String> = async {
        let mut file = tokio::fs::File::create(&part)
            .await
            .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        let mut written = 0u64;
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
            written += chunk.len() as u64;
        }
        file.flush()
            .await
            .map_err(|e| format!("cannot write {}: {e}", part.display()))?;
        Ok(written)
    }
    .await;
    let written = match result {
        Ok(w) => w,
        Err(m) => {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(fail(m));
        }
    };
    if let Some(len) = expected
        && written != len
    {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(fail(format!("got {written} bytes, server announced {len}")));
    }
    tokio::fs::rename(&part, &target)
        .await
        .map_err(|e| fail(format!("cannot move {} into place: {e}", part.display())))?;
    Ok(target)
}

/// Cache folder for downloads.
pub fn cache_dir() -> PathBuf {
    cache_dir_from(std::env::var_os("JINGRA_CACHE"), std::env::var_os("HOME"))
}

fn cache_dir_from(
    jingra_cache: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    match jingra_cache {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(home.unwrap_or_else(|| ".".into()))
            .join(".cache")
            .join("jingra"),
    }
}

// ---------------------------------------------------------------------------------------------
// Corpus

const INSPECT_CHUNK: usize = 4096;

/// Reads the whole corpus once without keeping it: counts rows, checks every vector has the
/// same dimension, and that ids are unique (by point id). Errors name the file and row.
pub fn inspect_corpus(files: &[PathBuf], spec: &CorpusSpec) -> Result<CorpusInfo, SourceError> {
    let fields = Fields {
        id: Some(spec.id_field.clone()),
        vector: spec.vector_field.clone(),
        truth: None,
    };
    let mut seen: HashSet<PointId> = HashSet::new();
    let mut rows = 0u64;
    let mut dimension: Option<usize> = None;
    for path in files {
        let mut reader = FileReader::open(path, &fields, INSPECT_CHUNK)?;
        while let Some(chunk) = reader.next_chunk() {
            for rec in chunk? {
                let dim = rec.vector.len();
                match dimension {
                    None if dim == 0 => return Err(row_err(path, rec.row, "vector is empty")),
                    None => dimension = Some(dim),
                    Some(d) if d != dim => {
                        return Err(row_err(
                            path,
                            rec.row,
                            format!("vector has dimension {dim}, expected {d}"),
                        ));
                    }
                    Some(_) => {}
                }
                let raw = rec.id.expect("id field requested");
                if !seen.insert(point_id(&raw)) {
                    return Err(row_err(path, rec.row, format!("duplicate id {raw}")));
                }
                rows += 1;
            }
        }
    }
    match dimension {
        Some(dimension) => Ok(CorpusInfo {
            files: files.to_vec(),
            rows,
            dimension,
        }),
        None => Err(SourceError::Other(format!(
            "the corpus is empty ({})",
            files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

struct CorpusIter {
    files: VecDeque<PathBuf>,
    current: Option<FileReader>,
    pending: VecDeque<Rec>,
    fields: Fields,
    batch: usize,
    done: bool,
}

impl CorpusIter {
    fn fill(&mut self) -> Result<Vec<Row>, SourceError> {
        let mut out = Vec::with_capacity(self.batch.min(INSPECT_CHUNK));
        while out.len() < self.batch {
            if let Some(rec) = self.pending.pop_front() {
                out.push(Row {
                    id: rec.id.expect("id field requested"),
                    vector: rec.vector,
                });
                continue;
            }
            if let Some(reader) = &mut self.current {
                match reader.next_chunk() {
                    Some(chunk) => self.pending.extend(chunk?),
                    None => self.current = None,
                }
                continue;
            }
            match self.files.pop_front() {
                Some(path) => {
                    self.current =
                        Some(FileReader::open(&path, &self.fields, self.batch.min(8192))?)
                }
                None => break,
            }
        }
        Ok(out)
    }
}

impl Iterator for CorpusIter {
    type Item = Result<Vec<Row>, SourceError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.fill() {
            Ok(rows) if rows.is_empty() => {
                self.done = true;
                None
            }
            Ok(rows) => Some(Ok(rows)),
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

/// Streams the corpus in batches of at most `batch` rows, files in order. Memory use is about
/// one batch plus one decoded Parquet row group / NDJSON chunk.
#[allow(clippy::type_complexity)]
pub fn read_corpus(
    files: &[PathBuf],
    spec: &CorpusSpec,
    batch: usize,
) -> Result<Box<dyn Iterator<Item = Result<Vec<Row>, SourceError>> + Send>, SourceError> {
    for path in files {
        format_of(path)?;
    }
    Ok(Box::new(CorpusIter {
        files: files.iter().cloned().collect(),
        current: None,
        pending: VecDeque::new(),
        fields: Fields {
            id: Some(spec.id_field.clone()),
            vector: spec.vector_field.clone(),
            truth: None,
        },
        batch: batch.max(1),
        done: false,
    }))
}

// ---------------------------------------------------------------------------------------------
// Queries

/// Loads all queries with their truth (from the field or the truth file), applies `limit`,
/// and checks: same dimension as `dimension`, every query has a non-empty truth list.
pub fn load_queries(
    files: &[PathBuf],
    spec: &QueriesSpec,
    dimension: usize,
) -> Result<Vec<Query>, SourceError> {
    let truth_field = match &spec.truth {
        TruthSource::Field(name) => Some(name.clone()),
        TruthSource::File(_) => None,
    };
    let fields = Fields {
        id: spec.id_field.clone(),
        vector: spec.vector_field.clone(),
        truth: truth_field,
    };
    let limit = spec.limit.unwrap_or(usize::MAX);

    // (file, record) in file order, up to the limit.
    let mut recs: Vec<(usize, Rec)> = Vec::new();
    'files: for (fi, path) in files.iter().enumerate() {
        if recs.len() >= limit {
            break;
        }
        let mut reader = FileReader::open(path, &fields, INSPECT_CHUNK)?;
        while let Some(chunk) = reader.next_chunk() {
            for rec in chunk? {
                if recs.len() >= limit {
                    break 'files;
                }
                recs.push((fi, rec));
            }
        }
    }
    if recs.is_empty() {
        return Err(SourceError::Other(format!(
            "no queries found in {}",
            files
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    let mut queries = Vec::with_capacity(recs.len());
    for (n, (fi, rec)) in recs.into_iter().enumerate() {
        let path = &files[fi];
        if rec.vector.len() != dimension {
            return Err(row_err(
                path,
                rec.row,
                format!(
                    "query vector has dimension {}, the corpus has {dimension}",
                    rec.vector.len()
                ),
            ));
        }
        let id = rec.id.unwrap_or(RawId::Int(n as i64));
        queries.push((fi, rec.row, id, rec.vector, rec.truth));
    }

    if let TruthSource::File(truth_path) = &spec.truth {
        let mut table = read_truth_file(truth_path)?;
        let mut missing = Vec::new();
        for q in &mut queries {
            match find_truth(&mut table, &q.2) {
                Some(t) => q.4 = Some(t),
                None => missing.push(q.2.to_string()),
            }
        }
        if !missing.is_empty() {
            let mut shown = missing
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            if missing.len() > 5 {
                shown.push_str(&format!(" and {} more", missing.len() - 5));
            }
            return Err(file_err(
                truth_path,
                format!(
                    "no neighbors for {} {}: {shown}",
                    missing.len(),
                    plural(missing.len(), "query", "queries")
                ),
            ));
        }
    }

    let mut out = Vec::with_capacity(queries.len());
    for (fi, row, id, vector, truth) in queries {
        let truth = truth.unwrap_or_default();
        if truth.is_empty() {
            return Err(row_err(
                &files[fi],
                row,
                format!("query {id} has no truth (an empty list of correct ids)"),
            ));
        }
        out.push(Query {
            id,
            vector: vector.into(),
            truth: truth.iter().map(point_id).collect(),
        });
    }
    Ok(out)
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// Truth file: JSON Lines of `{"query_id": ..., "neighbors": [...]}`.
fn read_truth_file(path: &Path) -> Result<HashMap<RawId, Vec<RawId>>, SourceError> {
    let file =
        File::open(path).map_err(|e| file_err(path, format!("cannot open truth file: {e}")))?;
    let mut table = HashMap::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let row = i + 1;
        let line = line.map_err(|e| row_err(path, row, format!("cannot read: {e}")))?;
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&line)
            .map_err(|e| row_err(path, row, format!("invalid JSON: {e}")))?;
        let id = value
            .get("query_id")
            .ok_or_else(|| row_err(path, row, "missing field \"query_id\""))
            .and_then(|v| {
                json_id(v).map_err(|m| row_err(path, row, format!("\"query_id\": {m}")))
            })?;
        let neighbors = value
            .get("neighbors")
            .ok_or_else(|| row_err(path, row, "missing field \"neighbors\""))
            .and_then(|v| json_id_list(v, "neighbors").map_err(|m| row_err(path, row, m)))?;
        if table.insert(id.clone(), neighbors).is_some() {
            return Err(row_err(
                path,
                row,
                format!("query {id} appears more than once"),
            ));
        }
    }
    Ok(table)
}

/// Looks up a query's truth; an integer id also matches the same number written as a string
/// and the other way round.
fn find_truth(table: &mut HashMap<RawId, Vec<RawId>>, id: &RawId) -> Option<Vec<RawId>> {
    if let Some(t) = table.get(id) {
        return Some(t.clone());
    }
    let alt = match id {
        RawId::Int(n) => RawId::Text(n.to_string()),
        RawId::Text(s) => RawId::Int(s.parse().ok()?),
    };
    table.get(&alt).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::builder::{
        FixedSizeListBuilder, Float16Builder, Float32Builder, Float64Builder, Int64Builder,
        LargeListBuilder, ListBuilder, StringBuilder,
    };
    use arrow::array::{Int32Array, UInt32Array};
    use parquet::arrow::ArrowWriter;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn write_parquet(path: &Path, cols: Vec<(&str, ArrayRef)>) {
        let batch = RecordBatch::try_from_iter(cols).unwrap();
        let file = File::create(path).unwrap();
        let mut w = ArrowWriter::try_new(file, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
    }

    fn f32_lists(rows: &[Option<Vec<f32>>]) -> ArrayRef {
        let mut b = ListBuilder::new(Float32Builder::new());
        for r in rows {
            match r {
                Some(v) => {
                    b.values().append_slice(v);
                    b.append(true);
                }
                None => b.append(false),
            }
        }
        Arc::new(b.finish())
    }

    fn vecs(rows: &[&[f32]]) -> ArrayRef {
        f32_lists(&rows.iter().map(|r| Some(r.to_vec())).collect::<Vec<_>>())
    }

    fn ints(v: &[i64]) -> ArrayRef {
        Arc::new(Int64Array::from(v.to_vec()))
    }

    fn strs(v: &[&str]) -> ArrayRef {
        Arc::new(StringArray::from(v.to_vec()))
    }

    fn corpus_spec(path: &Path) -> CorpusSpec {
        CorpusSpec {
            location: Location::File(path.into()),
            id_field: "id".into(),
            vector_field: "emb".into(),
        }
    }

    fn queries_spec(
        path: &Path,
        id: Option<&str>,
        truth: TruthSource,
        limit: Option<usize>,
    ) -> QueriesSpec {
        QueriesSpec {
            location: Location::File(path.into()),
            id_field: id.map(String::from),
            vector_field: "emb".into(),
            truth,
            limit,
        }
    }

    fn write_text(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    fn all_rows(files: &[PathBuf], spec: &CorpusSpec, batch: usize) -> Vec<Vec<Row>> {
        read_corpus(files, spec, batch)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    // point ids

    #[test]
    fn point_id_mapping() {
        assert_eq!(point_id(&RawId::Int(0)), PointId::Num(0));
        assert_eq!(point_id(&RawId::Int(42)), PointId::Num(42));
        let u = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            point_id(&RawId::Text(u.into())),
            PointId::Uuid(uuid::Uuid::parse_str(u).unwrap())
        );
        let v5 = |s: &str| PointId::Uuid(uuid::Uuid::new_v5(&ID_NAMESPACE, s.as_bytes()));
        assert_eq!(point_id(&RawId::Int(-7)), v5("-7"));
        assert_eq!(point_id(&RawId::Text("doc-1".into())), v5("doc-1"));
        // digit-only strings stay strings
        assert_eq!(point_id(&RawId::Text("42".into())), v5("42"));
        assert_ne!(point_id(&RawId::Text("42".into())), PointId::Num(42));
    }

    #[test]
    fn point_id_namespace_is_stable() {
        // Pins the mapping: changing it would break stored collections.
        let PointId::Uuid(u) = point_id(&RawId::Text("a".into())) else {
            panic!()
        };
        assert_eq!(u, uuid::Uuid::new_v5(&ID_NAMESPACE, b"a"));
        assert_eq!(
            ID_NAMESPACE.to_string(),
            "6a1f3c2e-9b4d-4e7a-8c15-2d0f7b39e641"
        );
    }

    // parquet corpus

    #[test]
    fn parquet_f32_list_int_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        write_parquet(
            &p,
            vec![
                ("id", ints(&[1, 2, 3])),
                ("emb", vecs(&[&[1.0, 2.0], &[3.0, 4.0], &[5.0, 6.0]])),
                ("extra", strs(&["a", "b", "c"])),
            ],
        );
        let spec = corpus_spec(&p);
        let info = inspect_corpus(std::slice::from_ref(&p), &spec).unwrap();
        assert_eq!(
            info,
            CorpusInfo {
                files: vec![p.clone()],
                rows: 3,
                dimension: 2
            }
        );
        let batches = all_rows(&[p], &spec, 2);
        assert_eq!(batches.len(), 2);
        assert_eq!(
            batches[0],
            vec![
                Row {
                    id: RawId::Int(1),
                    vector: vec![1.0, 2.0]
                },
                Row {
                    id: RawId::Int(2),
                    vector: vec![3.0, 4.0]
                }
            ]
        );
        assert_eq!(
            batches[1],
            vec![Row {
                id: RawId::Int(3),
                vector: vec![5.0, 6.0]
            }]
        );
    }

    #[test]
    fn parquet_f16_and_f64_vectors() {
        let d = tempfile::tempdir().unwrap();
        let p16 = d.path().join("a.parquet");
        let mut b = ListBuilder::new(Float16Builder::new());
        for v in [[0.5f32, 1.5], [2.0, -1.0]] {
            for x in v {
                b.values().append_value(half::f16::from_f32(x));
            }
            b.append(true);
        }
        write_parquet(
            &p16,
            vec![("id", ints(&[1, 2])), ("emb", Arc::new(b.finish()))],
        );

        let p64 = d.path().join("b.parquet");
        let mut b = LargeListBuilder::new(Float64Builder::new());
        b.values().append_slice(&[0.25, 0.75]);
        b.append(true);
        write_parquet(
            &p64,
            vec![("id", ints(&[3])), ("emb", Arc::new(b.finish()))],
        );

        let spec = corpus_spec(&p16);
        let rows: Vec<Row> = all_rows(&[p16, p64], &spec, 10).concat();
        assert_eq!(
            rows,
            vec![
                Row {
                    id: RawId::Int(1),
                    vector: vec![0.5, 1.5]
                },
                Row {
                    id: RawId::Int(2),
                    vector: vec![2.0, -1.0]
                },
                Row {
                    id: RawId::Int(3),
                    vector: vec![0.25, 0.75]
                },
            ]
        );
    }

    #[test]
    fn parquet_fixed_size_list_and_small_int_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        let mut b = FixedSizeListBuilder::new(Float32Builder::new(), 3);
        for v in [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]] {
            b.values().append_slice(&v);
            b.append(true);
        }
        write_parquet(
            &p,
            vec![
                ("id", Arc::new(UInt32Array::from(vec![7u32, 8]))),
                ("emb", Arc::new(b.finish())),
            ],
        );
        let spec = corpus_spec(&p);
        let info = inspect_corpus(std::slice::from_ref(&p), &spec).unwrap();
        assert_eq!(info.dimension, 3);
        let rows = all_rows(&[p], &spec, 100).concat();
        assert_eq!(
            rows[1],
            Row {
                id: RawId::Int(8),
                vector: vec![4.0, 5.0, 6.0]
            }
        );

        let p2 = d.path().join("i32.parquet");
        write_parquet(
            &p2,
            vec![
                ("id", Arc::new(Int32Array::from(vec![-1]))),
                ("emb", vecs(&[&[1.0]])),
            ],
        );
        assert_eq!(all_rows(&[p2], &spec, 1).concat()[0].id, RawId::Int(-1));
    }

    #[test]
    fn parquet_string_and_uuid_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        let u = "550e8400-e29b-41d4-a716-446655440000";
        write_parquet(
            &p,
            vec![
                ("id", strs(&["doc-a", u, "17"])),
                ("emb", vecs(&[&[1.0], &[2.0], &[3.0]])),
            ],
        );
        let spec = corpus_spec(&p);
        inspect_corpus(std::slice::from_ref(&p), &spec).unwrap();
        let rows = all_rows(&[p], &spec, 10).concat();
        let ids: Vec<RawId> = rows.into_iter().map(|r| r.id).collect();
        assert_eq!(
            ids,
            vec![
                RawId::Text("doc-a".into()),
                RawId::Text(u.into()),
                RawId::Text("17".into())
            ]
        );
        assert_eq!(
            point_id(&ids[1]),
            PointId::Uuid(uuid::Uuid::parse_str(u).unwrap())
        );
    }

    #[test]
    fn parquet_uint64_too_large_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        write_parquet(
            &p,
            vec![
                ("id", Arc::new(UInt64Array::from(vec![1u64, u64::MAX]))),
                ("emb", vecs(&[&[1.0], &[2.0]])),
            ],
        );
        let err = inspect_corpus(&[p], &corpus_spec(Path::new("x")))
            .unwrap_err()
            .to_string();
        assert!(err.contains("row 1") && err.contains("larger"), "{err}");
    }

    #[test]
    fn parquet_null_id_and_vector_name_row() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        let ids: ArrayRef = Arc::new(Int64Array::from(vec![Some(1), None]));
        write_parquet(&p, vec![("id", ids), ("emb", vecs(&[&[1.0], &[2.0]]))]);
        let err = inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("c.parquet, row 1") && err.contains("id is null"),
            "{err}"
        );

        let p2 = d.path().join("d.parquet");
        write_parquet(
            &p2,
            vec![
                ("id", ints(&[1, 2])),
                ("emb", f32_lists(&[Some(vec![1.0]), None])),
            ],
        );
        let err = read_corpus(std::slice::from_ref(&p2), &corpus_spec(&p2), 10)
            .unwrap()
            .next()
            .unwrap()
            .unwrap_err();
        assert!(
            err.to_string().contains("d.parquet, row 1")
                && err.to_string().contains("vector is null"),
            "{err}"
        );
    }

    #[test]
    fn parquet_missing_column_and_wrong_type() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        write_parquet(&p, vec![("id", ints(&[1])), ("other", vecs(&[&[1.0]]))]);
        let err = inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no column \"emb\"") && err.contains("other"),
            "{err}"
        );

        let p2 = d.path().join("d.parquet");
        write_parquet(&p2, vec![("id", ints(&[1])), ("emb", strs(&["x"]))]);
        let err = inspect_corpus(std::slice::from_ref(&p2), &corpus_spec(&p2))
            .unwrap_err()
            .to_string();
        assert!(err.contains("expected a list column"), "{err}");
    }

    #[test]
    fn dimension_mismatch_names_file_row_and_numbers() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.parquet");
        let b = d.path().join("b.parquet");
        write_parquet(
            &a,
            vec![
                ("id", ints(&[1, 2])),
                ("emb", vecs(&[&[1.0, 2.0], &[3.0, 4.0]])),
            ],
        );
        write_parquet(
            &b,
            vec![
                ("id", ints(&[3, 4])),
                ("emb", vecs(&[&[1.0, 2.0], &[3.0, 4.0, 5.0]])),
            ],
        );
        let err = inspect_corpus(&[a, b], &corpus_spec(Path::new("x"))).unwrap_err();
        match &err {
            SourceError::Row { path, row, message } => {
                assert!(path.ends_with("b.parquet"));
                assert_eq!(*row, 1);
                assert!(message.contains('3') && message.contains('2'), "{message}");
            }
            other => panic!("{other}"),
        }
    }

    #[test]
    fn duplicate_ids_across_files() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.parquet");
        let b = d.path().join("b.ndjson");
        write_parquet(
            &a,
            vec![("id", ints(&[1, 2])), ("emb", vecs(&[&[1.0], &[2.0]]))],
        );
        write_text(&b, "{\"id\": 3, \"emb\": [1]}\n{\"id\": 2, \"emb\": [1]}\n");
        let err = inspect_corpus(&[a, b], &corpus_spec(Path::new("x")))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("b.ndjson, row 2") && err.contains("duplicate id 2"),
            "{err}"
        );
    }

    #[test]
    fn duplicate_string_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.parquet");
        write_parquet(
            &p,
            vec![
                ("id", strs(&["x", "y", "x"])),
                ("emb", vecs(&[&[1.0], &[2.0], &[3.0]])),
            ],
        );
        let err = inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("row 2") && err.contains("duplicate id x"),
            "{err}"
        );
    }

    #[test]
    fn empty_corpus_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.jsonl");
        write_text(&p, "\n\n");
        let err = inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p))
            .unwrap_err()
            .to_string();
        assert!(err.contains("empty"), "{err}");
        assert!(
            read_corpus(std::slice::from_ref(&p), &corpus_spec(&p), 4)
                .unwrap()
                .next()
                .is_none()
        );
    }

    // NDJSON

    #[test]
    fn ndjson_corpus_skips_blank_lines() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.ndjson");
        write_text(
            &p,
            "{\"id\": 1, \"emb\": [1, 2.5]}\n\n   \n{\"id\": \"b\", \"emb\": [3, 4], \"x\": true}\n",
        );
        let spec = corpus_spec(&p);
        let info = inspect_corpus(std::slice::from_ref(&p), &spec).unwrap();
        assert_eq!((info.rows, info.dimension), (2, 2));
        let rows = all_rows(&[p], &spec, 1);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1][0],
            Row {
                id: RawId::Text("b".into()),
                vector: vec![3.0, 4.0]
            }
        );
    }

    #[test]
    fn ndjson_errors_give_line_numbers() {
        let d = tempfile::tempdir().unwrap();
        let cases = [
            (
                "{\"id\": 1, \"emb\": [1]}\n\nnot json\n",
                "row 3",
                "invalid JSON",
            ),
            ("{\"id\": 1}\n", "row 1", "missing field \"emb\""),
            ("{\"id\": null, \"emb\": [1]}\n", "row 1", "null"),
            ("{\"id\": 1.5, \"emb\": [1]}\n", "row 1", "not an integer"),
            ("{\"id\": 1, \"emb\": [1, \"a\"]}\n", "row 1", "element 1"),
            ("[1, 2]\n", "row 1", "expected a JSON object"),
            (
                "{\"id\": 1, \"emb\": [1]}\n{\"id\": 2, \"emb\": [1, 2]}\n",
                "row 2",
                "dimension 2, expected 1",
            ),
        ];
        for (i, (text, row, msg)) in cases.iter().enumerate() {
            let p = d.path().join(format!("c{i}.jsonl"));
            write_text(&p, text);
            let err = inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(&format!("c{i}.jsonl, {row}")) && err.contains(msg),
                "case {i}: {err}"
            );
        }
    }

    // read_corpus

    #[test]
    fn read_corpus_batches_span_files() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.parquet");
        let b = d.path().join("b.jsonl");
        write_parquet(
            &a,
            vec![
                ("id", ints(&[1, 2, 3])),
                ("emb", vecs(&[&[1.0], &[2.0], &[3.0]])),
            ],
        );
        write_text(&b, "{\"id\": 4, \"emb\": [4]}\n{\"id\": 5, \"emb\": [5]}\n");
        let batches = all_rows(&[a, b], &corpus_spec(Path::new("x")), 2);
        let sizes: Vec<usize> = batches.iter().map(Vec::len).collect();
        assert_eq!(sizes, vec![2, 2, 1]);
        let ids: Vec<RawId> = batches.concat().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, (1..=5).map(RawId::Int).collect::<Vec<_>>());
    }

    #[test]
    fn read_corpus_is_send_and_stops_after_error() {
        fn is_send<T: Send>(_: &T) {}
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.ndjson");
        write_text(
            &p,
            "{\"id\": 1, \"emb\": [1]}\nbad\n{\"id\": 3, \"emb\": [1]}\n",
        );
        let mut it = read_corpus(std::slice::from_ref(&p), &corpus_spec(&p), 1).unwrap();
        is_send(&it);
        assert!(it.next().unwrap().is_ok());
        assert!(it.next().unwrap().is_err());
        assert!(it.next().is_none());
    }

    #[test]
    fn unsupported_extension_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.csv");
        write_text(&p, "id,emb\n");
        assert!(read_corpus(std::slice::from_ref(&p), &corpus_spec(&p), 1).is_err());
        assert!(inspect_corpus(std::slice::from_ref(&p), &corpus_spec(&p)).is_err());
    }

    // resolve

    #[tokio::test]
    async fn resolve_folder_sorted_by_name() {
        let d = tempfile::tempdir().unwrap();
        for name in [
            "b.ndjson",
            "a.parquet",
            "c.jsonl",
            "notes.txt",
            "10.parquet",
        ] {
            write_text(&d.path().join(name), "");
        }
        std::fs::create_dir(d.path().join("sub.parquet")).unwrap();
        let files = resolve(&Location::Folder(d.path().into())).await.unwrap();
        let names: Vec<_> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec!["10.parquet", "a.parquet", "b.ndjson", "c.jsonl"]
        );
    }

    #[tokio::test]
    async fn resolve_empty_folder_and_bad_file() {
        let d = tempfile::tempdir().unwrap();
        write_text(&d.path().join("x.csv"), "");
        let err = resolve(&Location::Folder(d.path().into()))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no .parquet"), "{err}");
        assert!(
            resolve(&Location::File(d.path().join("x.csv")))
                .await
                .is_err()
        );
        assert!(
            resolve(&Location::File(d.path().join("missing.parquet")))
                .await
                .is_err()
        );
        write_text(&d.path().join("ok.JSONL"), "");
        assert_eq!(
            resolve(&Location::File(d.path().join("ok.JSONL")))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn cache_dir_rules() {
        assert_eq!(
            cache_dir_from(Some("/c".into()), Some("/h".into())),
            PathBuf::from("/c")
        );
        assert_eq!(
            cache_dir_from(Some("".into()), Some("/h".into())),
            PathBuf::from("/h/.cache/jingra")
        );
        assert_eq!(
            cache_dir_from(None, Some("/h".into())),
            PathBuf::from("/h/.cache/jingra")
        );
    }

    #[test]
    fn cache_names_are_stable_and_distinct() {
        let a = url::Url::parse("https://x.test/data/base.parquet?sig=1").unwrap();
        let b = url::Url::parse("https://y.test/data/base.parquet").unwrap();
        let na = cache_name(&a);
        assert!(
            na.ends_with("-base.parquet") && na.len() == 12 + 1 + "base.parquet".len(),
            "{na}"
        );
        assert_eq!(na, cache_name(&a));
        assert_ne!(na, cache_name(&b));
        let c = url::Url::parse("https://x.test/").unwrap();
        assert!(cache_name(&c).ends_with("-download"));
    }

    /// Tiny HTTP server. `declared` is the Content-Length sent, None for none.
    fn serve(body: Vec<u8>, declared: Option<usize>) -> (String, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let gets = Arc::new(AtomicUsize::new(0));
        let gets2 = gets.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                let head = req.starts_with(b"HEAD");
                if !head {
                    gets2.fetch_add(1, Ordering::SeqCst);
                }
                let mut resp = String::from("HTTP/1.1 200 OK\r\nConnection: close\r\n");
                if let Some(n) = declared {
                    resp.push_str(&format!("Content-Length: {n}\r\n"));
                }
                resp.push_str("\r\n");
                let _ = s.write_all(resp.as_bytes());
                if !head {
                    let _ = s.write_all(&body);
                }
                let _ = s.flush();
            }
        });
        (format!("http://{addr}"), gets)
    }

    #[tokio::test]
    async fn download_then_reuse() {
        let body = b"{\"id\": 1, \"emb\": [1]}\n".to_vec();
        let (base, gets) = serve(body.clone(), Some(body.len()));
        let cache = tempfile::tempdir().unwrap();
        let url = format!("{base}/sets/q.ndjson");
        let p = download(&url, cache.path()).await.unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), body);
        assert!(
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-q.ndjson")
        );
        assert_eq!(gets.load(Ordering::SeqCst), 1);
        let again = download(&url, cache.path()).await.unwrap();
        assert_eq!(again, p);
        assert_eq!(
            gets.load(Ordering::SeqCst),
            1,
            "complete file should be reused"
        );

        // A partial file is replaced.
        std::fs::write(&p, b"xx").unwrap();
        download(&url, cache.path()).await.unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), body);
        assert_eq!(gets.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn download_size_mismatch_fails() {
        let (base, _) = serve(b"short".to_vec(), Some(100));
        let cache = tempfile::tempdir().unwrap();
        let err = download(&format!("{base}/x.parquet"), cache.path())
            .await
            .unwrap_err();
        assert!(matches!(err, SourceError::Download { .. }), "{err}");
        let left: Vec<_> = std::fs::read_dir(cache.path()).unwrap().collect();
        assert!(left.is_empty(), "no file should be left behind");
    }

    #[tokio::test]
    async fn download_without_length_and_bad_names() {
        let (base, _) = serve(b"abc".to_vec(), None);
        let cache = tempfile::tempdir().unwrap();
        let p = download(&format!("{base}/x.jsonl"), cache.path())
            .await
            .unwrap();
        assert_eq!(std::fs::read(p).unwrap(), b"abc");
        assert!(
            download(&format!("{base}/x.csv"), cache.path())
                .await
                .is_err()
        );
        assert!(
            download("ftp://x.test/a.parquet", cache.path())
                .await
                .is_err()
        );
    }

    // queries

    fn truth_lists(rows: &[&[i64]]) -> ArrayRef {
        let mut b = ListBuilder::new(Int64Builder::new());
        for r in rows {
            b.values().append_slice(r);
            b.append(true);
        }
        Arc::new(b.finish())
    }

    #[test]
    fn queries_truth_from_int_field() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("q.parquet");
        write_parquet(
            &p,
            vec![
                ("qid", ints(&[10, 11])),
                ("emb", vecs(&[&[1.0, 0.0], &[0.0, 1.0]])),
                ("gt", truth_lists(&[&[3, 1], &[2]])),
            ],
        );
        let spec = queries_spec(&p, Some("qid"), TruthSource::Field("gt".into()), None);
        let qs = load_queries(&[p], &spec, 2).unwrap();
        assert_eq!(qs.len(), 2);
        assert_eq!(qs[0].id, RawId::Int(10));
        assert_eq!(&*qs[0].vector, &[1.0, 0.0]);
        assert_eq!(qs[0].truth, vec![PointId::Num(3), PointId::Num(1)]);
        assert_eq!(qs[1].truth, vec![PointId::Num(2)]);
    }

    #[test]
    fn queries_truth_from_string_field_maps_ids() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("q.parquet");
        let mut b = ListBuilder::new(StringBuilder::new());
        b.values().append_value("doc-1");
        b.values()
            .append_value("550e8400-e29b-41d4-a716-446655440000");
        b.append(true);
        write_parquet(
            &p,
            vec![("emb", vecs(&[&[1.0]])), ("gt", Arc::new(b.finish()))],
        );
        let spec = queries_spec(&p, None, TruthSource::Field("gt".into()), None);
        let qs = load_queries(&[p], &spec, 1).unwrap();
        assert_eq!(qs[0].id, RawId::Int(0));
        assert_eq!(
            qs[0].truth,
            vec![
                point_id(&RawId::Text("doc-1".into())),
                PointId::Uuid(
                    uuid::Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap()
                ),
            ]
        );
    }

    #[test]
    fn queries_numbered_by_row_across_files() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.jsonl");
        let b = d.path().join("b.jsonl");
        write_text(
            &a,
            "{\"emb\": [1], \"gt\": [1]}\n\n{\"emb\": [2], \"gt\": [\"x\"]}\n",
        );
        write_text(&b, "{\"emb\": [3], \"gt\": [-1]}\n");
        let spec = queries_spec(&a, None, TruthSource::Field("gt".into()), None);
        let qs = load_queries(&[a, b], &spec, 1).unwrap();
        let ids: Vec<RawId> = qs.iter().map(|q| q.id.clone()).collect();
        assert_eq!(ids, vec![RawId::Int(0), RawId::Int(1), RawId::Int(2)]);
        assert_eq!(qs[2].truth, vec![point_id(&RawId::Int(-1))]);
    }

    #[test]
    fn queries_truth_from_file() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.ndjson");
        let t = d.path().join("truth.jsonl");
        write_text(
            &q,
            "{\"id\": \"a\", \"emb\": [1, 2]}\n{\"id\": 7, \"emb\": [3, 4]}\n",
        );
        write_text(
            &t,
            "{\"query_id\": 7, \"neighbors\": [5, 6]}\n\n{\"query_id\": \"a\", \"neighbors\": [\"z\"]}\n",
        );
        let spec = queries_spec(&q, Some("id"), TruthSource::File(t), None);
        let qs = load_queries(&[q], &spec, 2).unwrap();
        assert_eq!(qs[0].truth, vec![point_id(&RawId::Text("z".into()))]);
        assert_eq!(qs[1].truth, vec![PointId::Num(5), PointId::Num(6)]);
    }

    #[test]
    fn truth_file_matches_numeric_text_ids() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.ndjson");
        let t = d.path().join("truth.jsonl");
        write_text(&q, "{\"emb\": [1]}\n{\"emb\": [2]}\n");
        write_text(
            &t,
            "{\"query_id\": \"0\", \"neighbors\": [1]}\n{\"query_id\": 1, \"neighbors\": [2]}\n",
        );
        let spec = queries_spec(&q, None, TruthSource::File(t), None);
        let qs = load_queries(&[q], &spec, 1).unwrap();
        assert_eq!(qs[0].truth, vec![PointId::Num(1)]);
    }

    #[test]
    fn truth_file_missing_queries_listed() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.ndjson");
        let t = d.path().join("truth.jsonl");
        let lines: String = (0..9)
            .map(|i| format!("{{\"id\": {i}, \"emb\": [1]}}\n"))
            .collect();
        write_text(&q, &lines);
        write_text(&t, "{\"query_id\": 0, \"neighbors\": [1]}\n");
        let spec = queries_spec(&q, Some("id"), TruthSource::File(t.clone()), None);
        let err = load_queries(std::slice::from_ref(&q), &spec, 1)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no neighbors for 8 queries: 1, 2, 3, 4, 5 and 3 more"),
            "{err}"
        );
        assert!(err.contains("truth.jsonl"), "{err}");

        // The limit applies first, so only the first query is needed.
        let spec = queries_spec(&q, Some("id"), TruthSource::File(t), Some(1));
        let qs = load_queries(&[q], &spec, 1).unwrap();
        assert_eq!(qs.len(), 1);
    }

    #[test]
    fn truth_file_errors() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.ndjson");
        write_text(&q, "{\"id\": 1, \"emb\": [1]}\n");
        for (i, (text, msg)) in [
            (
                "{\"query_id\": 1, \"neighbors\": [1]}\n{\"query_id\": 1, \"neighbors\": [1]}\n",
                "more than once",
            ),
            ("{\"neighbors\": [1]}\n", "query_id"),
            ("{\"query_id\": 1, \"neighbors\": 3}\n", "array"),
            ("oops\n", "invalid JSON"),
        ]
        .iter()
        .enumerate()
        {
            let t = d.path().join(format!("t{i}.jsonl"));
            write_text(&t, text);
            let spec = queries_spec(&q, Some("id"), TruthSource::File(t), None);
            let err = load_queries(std::slice::from_ref(&q), &spec, 1)
                .unwrap_err()
                .to_string();
            assert!(err.contains(msg), "case {i}: {err}");
        }
    }

    #[test]
    fn queries_limit_takes_first_in_file_order() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.parquet");
        let b = d.path().join("b.parquet");
        write_parquet(
            &a,
            vec![
                ("id", ints(&[1, 2])),
                ("emb", vecs(&[&[1.0], &[2.0]])),
                ("gt", truth_lists(&[&[1], &[2]])),
            ],
        );
        write_parquet(
            &b,
            vec![
                ("id", ints(&[3])),
                ("emb", vecs(&[&[3.0]])),
                ("gt", truth_lists(&[&[]])),
            ],
        );
        let spec = queries_spec(&a, Some("id"), TruthSource::Field("gt".into()), Some(2));
        let qs = load_queries(&[a.clone(), b.clone()], &spec, 1).unwrap();
        assert_eq!(
            qs.iter().map(|q| q.id.clone()).collect::<Vec<_>>(),
            vec![RawId::Int(1), RawId::Int(2)]
        );

        // Without the limit the third query's empty truth is an error.
        let spec = queries_spec(&a, Some("id"), TruthSource::Field("gt".into()), None);
        let err = load_queries(&[a, b], &spec, 1).unwrap_err().to_string();
        assert!(
            err.contains("b.parquet, row 0") && err.contains("query 3 has no truth"),
            "{err}"
        );
    }

    #[test]
    fn queries_dimension_must_match_corpus() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.jsonl");
        write_text(
            &q,
            "{\"emb\": [1, 2], \"gt\": [1]}\n{\"emb\": [1, 2, 3], \"gt\": [1]}\n",
        );
        let spec = queries_spec(&q, None, TruthSource::Field("gt".into()), None);
        let err = load_queries(std::slice::from_ref(&q), &spec, 2)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("q.jsonl, row 2") && err.contains("dimension 3") && err.contains("has 2"),
            "{err}"
        );
    }

    #[test]
    fn queries_null_truth_list_is_no_truth() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("q.parquet");
        let mut b = ListBuilder::new(Int64Builder::new());
        b.values().append_value(1);
        b.append(true);
        b.append(false);
        write_parquet(
            &p,
            vec![
                ("emb", vecs(&[&[1.0], &[2.0]])),
                ("gt", Arc::new(b.finish())),
            ],
        );
        let spec = queries_spec(&p, None, TruthSource::Field("gt".into()), None);
        let err = load_queries(&[p], &spec, 1).unwrap_err().to_string();
        assert!(err.contains("query 1 has no truth"), "{err}");
    }

    #[test]
    fn no_queries_is_error() {
        let d = tempfile::tempdir().unwrap();
        let q = d.path().join("q.jsonl");
        write_text(&q, "\n");
        let spec = queries_spec(&q, None, TruthSource::Field("gt".into()), None);
        assert!(load_queries(&[q], &spec, 1).is_err());
    }
}
