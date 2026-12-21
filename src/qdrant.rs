//! A small Qdrant client: REST for collection management (so build options pass through as JSON,
//! unchanged), gRPC for upload and search (speed). SPEC.md sections 4 and 7.

use std::sync::Arc;
use std::time::Duration;

use qdrant_client::qdrant::point_id::PointIdOptions;
use qdrant_client::qdrant::{
    PointStruct, QuantizationSearchParamsBuilder, SearchParamsBuilder, SearchPointsBuilder,
    UpdateStatus, UpsertPointsBuilder,
};
use serde_json::{Map, Value, json};

use crate::experiment::{Build, Experiment, Hnsw, QdrantTarget, Setting};
use crate::source::PointId;

#[derive(Debug, thiserror::Error)]
pub enum QdrantError {
    /// Worth retrying: timeouts, connection errors, HTTP 429/5xx, gRPC Unavailable,
    /// DeadlineExceeded, ResourceExhausted, Aborted.
    #[error("{0} (transient)")]
    Transient(String),
    /// Not worth retrying.
    #[error("{0}")]
    Permanent(String),
    #[error("configuration: {0}")]
    Config(String),
}

impl QdrantError {
    pub fn is_transient(&self) -> bool {
        matches!(self, QdrantError::Transient(_))
    }
}

/// Connection details read from the environment (SPEC 7). Never logged with the key.
#[derive(Clone)]
pub struct Endpoint {
    /// REST base URL, e.g. `http://localhost:6333`.
    pub rest_url: String,
    /// gRPC URL, e.g. `http://localhost:6334`: from `grpc_url_env` if set, else the REST URL
    /// with port 6333 (or no port) replaced by 6334.
    pub grpc_url: String,
    pub api_key: Option<String>,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("rest_url", &self.rest_url)
            .field("grpc_url", &self.grpc_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .finish()
    }
}

impl Endpoint {
    /// Reads the variables named in `exp.qdrant`. A missing URL variable is a Config error that
    /// names the variable.
    pub fn from_env(exp: &Experiment) -> Result<Endpoint, QdrantError> {
        endpoint_from(&exp.qdrant, |name| std::env::var(name).ok())
    }
}

/// [`Endpoint::from_env`] with the environment as a closure, so it can be tested.
fn endpoint_from(
    target: &QdrantTarget,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Endpoint, QdrantError> {
    let get = |name: &str| {
        lookup(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let rest = get(&target.url_env).ok_or_else(|| {
        QdrantError::Config(format!(
            "environment variable {} (qdrant.url_env) is not set; it must hold the Qdrant REST URL",
            target.url_env
        ))
    })?;
    let rest_url = rest.trim_end_matches('/').to_string();
    let grpc_url = match get(&target.grpc_url_env) {
        Some(g) => g.trim_end_matches('/').to_string(),
        None => derive_grpc_url(&rest_url).map_err(|e| {
            QdrantError::Config(format!(
                "{} is not a valid URL ({e}); set {} to the gRPC URL",
                target.url_env, target.grpc_url_env
            ))
        })?,
    };
    Ok(Endpoint {
        rest_url,
        grpc_url,
        api_key: get(&target.api_key_env),
    })
}

/// The REST URL with port 6333 (or no explicit port) replaced by 6334; other ports are kept.
fn derive_grpc_url(rest_url: &str) -> Result<String, String> {
    let mut url = url::Url::parse(rest_url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("scheme {} is not http or https", url.scheme()));
    }
    if matches!(url.port(), None | Some(6333)) {
        url.set_port(Some(6334))
            .map_err(|_| "cannot set a port".to_string())?;
    }
    Ok(url.to_string().trim_end_matches('/').to_string())
}

/// One point to upload.
#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub id: PointId,
    pub vector: Vec<f32>,
    /// Stored in the payload as `id` (SPEC 3.2).
    pub original_id: String,
}

/// One search answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Hits {
    pub ids: Vec<PointId>,
    /// Server-reported time in milliseconds, if any.
    pub server_ms: Option<f64>,
}

/// Collection state as far as jingra cares.
#[derive(Debug, Clone, PartialEq)]
pub struct CollectionState {
    pub points: u64,
    /// Green status and no pending optimizations.
    pub indexed: bool,
    pub status: String,
    /// Vectors in an HNSW index (`indexed_vectors_count`). Lower than `points` when some
    /// segments are below the indexing threshold and are searched by brute force.
    pub indexed_vectors: u64,
}

#[derive(Clone)]
pub struct Qdrant {
    http: reqwest::Client,
    rest_url: String,
    grpc: Arc<qdrant_client::Qdrant>,
}

impl Qdrant {
    /// Connects both clients. HTTPS uses the OS trust store plus `SSL_CERT_FILE` if set.
    pub async fn connect(endpoint: &Endpoint, timeout: Duration) -> Result<Qdrant, QdrantError> {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(key) = &endpoint.api_key {
            let mut value = reqwest::header::HeaderValue::from_str(key).map_err(|_| {
                QdrantError::Config(
                    "the API key contains characters not allowed in a header".into(),
                )
            })?;
            value.set_sensitive(true);
            headers.insert("api-key", value);
        }
        // rustls with the platform verifier (OS trust store); SSL_CERT_FILE certificates merged in.
        let mut builder = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .user_agent(concat!("jingra/", env!("CARGO_PKG_VERSION")));
        let extra = extra_certificates()?;
        if !extra.is_empty() {
            builder = builder.tls_certs_merge(extra);
        }
        let http = builder
            .build()
            .map_err(|e| QdrantError::Config(format!("HTTP client: {e}")))?;

        let mut config = qdrant_client::Qdrant::from_url(&endpoint.grpc_url)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .keep_alive_while_idle()
            .skip_compatibility_check();
        if let Some(key) = &endpoint.api_key {
            config = config.api_key(key.clone());
        }
        let grpc = config.build().map_err(|e| {
            QdrantError::Config(format!("gRPC client for {}: {e}", endpoint.grpc_url))
        })?;
        Ok(Qdrant {
            http,
            rest_url: endpoint.rest_url.clone(),
            grpc: Arc::new(grpc),
        })
    }

    /// Server version from the REST root endpoint.
    pub async fn version(&self) -> Result<String, QdrantError> {
        let body = self
            .rest(reqwest::Method::GET, "/", None, "get server version")
            .await?;
        body.get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                QdrantError::Permanent("get server version: no `version` in the response".into())
            })
    }

    pub async fn collection_exists(&self, name: &str) -> Result<bool, QdrantError> {
        let op = format!("check collection {name}");
        let body = self
            .rest(
                reqwest::Method::GET,
                &format!("/collections/{name}/exists"),
                None,
                &op,
            )
            .await?;
        body.pointer("/result/exists")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                QdrantError::Permanent(format!("{op}: no `result.exists` in the response"))
            })
    }

    pub async fn delete_collection(&self, name: &str) -> Result<(), QdrantError> {
        let op = format!("delete collection {name}");
        self.rest(
            reqwest::Method::DELETE,
            &format!("/collections/{name}"),
            None,
            &op,
        )
        .await?;
        Ok(())
    }

    /// Creates `name` with one unnamed vector of `dimension`, the experiment's distance, and the
    /// build's options (see [`create_body`]).
    pub async fn create_collection(
        &self,
        name: &str,
        exp: &Experiment,
        build: &Build,
        dimension: usize,
    ) -> Result<(), QdrantError> {
        let op = format!("create collection {name}");
        let body = create_body(exp, build, dimension);
        self.rest(
            reqwest::Method::PUT,
            &format!("/collections/{name}"),
            Some(&body),
            &op,
        )
        .await?;
        Ok(())
    }

    pub async fn state(&self, name: &str) -> Result<CollectionState, QdrantError> {
        let op = format!("get collection {name}");
        let body = self
            .rest(
                reqwest::Method::GET,
                &format!("/collections/{name}"),
                None,
                &op,
            )
            .await?;
        let result = body
            .get("result")
            .ok_or_else(|| QdrantError::Permanent(format!("{op}: no `result` in the response")))?;
        Ok(state_from_info(result))
    }

    /// Upserts with `wait=true`, so a returned Ok means the points are stored.
    pub async fn upsert(&self, name: &str, points: Vec<Point>) -> Result<(), QdrantError> {
        let structs: Vec<PointStruct> = points.into_iter().map(point_struct).collect();
        let request = UpsertPointsBuilder::new(name, structs).wait(true);
        let response = self
            .grpc
            .upsert_points(request)
            .await
            .map_err(|e| grpc_error(&format!("upsert into {name}"), e))?;
        if let Some(result) = response.result {
            match UpdateStatus::try_from(result.status) {
                Ok(UpdateStatus::Completed | UpdateStatus::Acknowledged) => {}
                Ok(s @ (UpdateStatus::WaitTimeout | UpdateStatus::ClockRejected)) => {
                    return Err(QdrantError::Transient(format!(
                        "upsert into {name}: server answered {}",
                        s.as_str_name()
                    )));
                }
                _ => {
                    return Err(QdrantError::Permanent(format!(
                        "upsert into {name}: unexpected update status {}",
                        result.status
                    )));
                }
            }
        }
        Ok(())
    }

    /// Searches with the setting's parameters (limit = top_k), returning ids only (no payload,
    /// no vectors).
    pub async fn search(
        &self,
        name: &str,
        vector: &[f32],
        setting: &Setting,
    ) -> Result<Hits, QdrantError> {
        let request = SearchPointsBuilder::new(name, vector.to_vec(), setting.top_k)
            .with_payload(false)
            .with_vectors(false)
            .params(search_params(setting));
        let response = self
            .grpc
            .search_points(request)
            .await
            .map_err(|e| grpc_error(&format!("search in {name}"), e))?;
        let mut ids = Vec::with_capacity(response.result.len());
        for point in response.result {
            let id = point.id.and_then(|id| id.point_id_options).ok_or_else(|| {
                QdrantError::Permanent(format!("search in {name}: a result has no id"))
            })?;
            ids.push(
                from_grpc_id(id)
                    .map_err(|e| QdrantError::Permanent(format!("search in {name}: {e}")))?,
            );
        }
        let server_ms = (response.time > 0.0).then_some(response.time * 1000.0);
        Ok(Hits { ids, server_ms })
    }

    /// One REST call; returns the JSON body. Errors carry `op` and the server's message.
    async fn rest(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        op: &str,
    ) -> Result<Value, QdrantError> {
        let url = format!("{}{}", self.rest_url, path);
        let mut request = self.http.request(method, &url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| reqwest_error(op, &e))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| reqwest_error(op, &e))?;
        if !status.is_success() {
            let msg = format!("{op}: HTTP {}: {}", status.as_u16(), server_message(&text));
            return Err(if http_status_transient(status.as_u16()) {
                QdrantError::Transient(msg)
            } else {
                QdrantError::Permanent(msg)
            });
        }
        serde_json::from_str(&text)
            .map_err(|e| QdrantError::Permanent(format!("{op}: response is not JSON: {e}")))
    }
}

/// Reads certificates from `SSL_CERT_FILE` (PEM bundle) if set.
fn extra_certificates() -> Result<Vec<reqwest::Certificate>, QdrantError> {
    let Some(path) = std::env::var_os("SSL_CERT_FILE").filter(|p| !p.is_empty()) else {
        return Ok(Vec::new());
    };
    let shown = std::path::PathBuf::from(&path);
    let pem = std::fs::read(&path)
        .map_err(|e| QdrantError::Config(format!("SSL_CERT_FILE {}: {e}", shown.display())))?;
    reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| QdrantError::Config(format!("SSL_CERT_FILE {}: {e}", shown.display())))
}

fn point_struct(point: Point) -> PointStruct {
    let id: qdrant_client::qdrant::PointId = match point.id {
        PointId::Num(n) => n.into(),
        PointId::Uuid(u) => u.to_string().into(),
    };
    let mut payload = Map::new();
    payload.insert("id".into(), Value::String(point.original_id));
    PointStruct::new(id, point.vector, qdrant_client::Payload::from(payload))
}

fn from_grpc_id(id: PointIdOptions) -> Result<PointId, String> {
    match id {
        PointIdOptions::Num(n) => Ok(PointId::Num(n)),
        PointIdOptions::Uuid(s) => uuid::Uuid::parse_str(&s)
            .map(PointId::Uuid)
            .map_err(|e| format!("returned id {s:?} is not a UUID: {e}")),
    }
}

fn search_params(setting: &Setting) -> qdrant_client::qdrant::SearchParams {
    let mut params = SearchParamsBuilder::default();
    if let Some(ef) = setting.hnsw_ef {
        params = params.hnsw_ef(ef);
    }
    if let Some(exact) = setting.exact {
        params = params.exact(exact);
    }
    if let Some(indexed_only) = setting.indexed_only {
        params = params.indexed_only(indexed_only);
    }
    if setting.ignore.is_some() || setting.rescore.is_some() || setting.oversampling.is_some() {
        let mut q = QuantizationSearchParamsBuilder::default();
        if let Some(ignore) = setting.ignore {
            q = q.ignore(ignore);
        }
        if let Some(rescore) = setting.rescore {
            q = q.rescore(rescore);
        }
        if let Some(oversampling) = setting.oversampling {
            q = q.oversampling(oversampling);
        }
        params = params.quantization(q.build());
    }
    params.build()
}

/// Collection info (`result` of GET /collections/{name}) to state. Indexed means status green,
/// optimizer status ok, and an empty update queue when the server reports one.
fn state_from_info(result: &Value) -> CollectionState {
    let status = result
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let optimizer_ok = result.get("optimizer_status").and_then(Value::as_str) == Some("ok");
    let queue_empty = result
        .pointer("/update_queue/length")
        .and_then(Value::as_u64)
        .is_none_or(|n| n == 0);
    let points = result
        .get("points_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let indexed_vectors = result
        .get("indexed_vectors_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    CollectionState {
        points,
        indexed: status == "green" && optimizer_ok && queue_empty,
        status,
        indexed_vectors,
    }
}

/// The REST create-collection body for a build: `vectors: {size, distance, datatype?, on_disk?}`,
/// `hnsw_config` from [`Experiment::hnsw_for`], `quantization_config` unchanged, then the build's
/// `collection` object merged in last (deep merge, its keys win).
pub fn create_body(exp: &Experiment, build: &Build, dimension: usize) -> Value {
    create_body_with(exp, build, exp.hnsw_for(build), dimension)
}

fn create_body_with(exp: &Experiment, build: &Build, hnsw: Hnsw, dimension: usize) -> Value {
    let mut vectors = Map::new();
    vectors.insert("size".into(), json!(dimension));
    vectors.insert("distance".into(), json!(exp.distance.qdrant_name()));
    if let Some(datatype) = &build.datatype {
        vectors.insert("datatype".into(), json!(datatype));
    }
    if let Some(on_disk) = build.on_disk {
        vectors.insert("on_disk".into(), json!(on_disk));
    }
    let mut body = Map::new();
    body.insert("vectors".into(), Value::Object(vectors));
    let mut hnsw_config = Map::new();
    if let Some(m) = hnsw.m {
        hnsw_config.insert("m".into(), json!(m));
    }
    if let Some(ef) = hnsw.ef_construct {
        hnsw_config.insert("ef_construct".into(), json!(ef));
    }
    if !hnsw_config.is_empty() {
        body.insert("hnsw_config".into(), Value::Object(hnsw_config));
    }
    if let Some(q) = &build.quantization {
        body.insert("quantization_config".into(), q.clone());
    }
    let mut body = Value::Object(body);
    if let Some(extra) = &build.collection {
        deep_merge(&mut body, extra);
    }
    body
}

/// Objects merge key by key, recursively; any other value replaces.
fn deep_merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// HTTP 429 and 5xx are worth retrying.
fn http_status_transient(code: u16) -> bool {
    code == 429 || (500..600).contains(&code)
}

/// The `status.error` field of a Qdrant error body, else the body itself (shortened).
fn server_message(text: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(msg) = v.pointer("/status/error").and_then(Value::as_str)
    {
        return msg.to_string();
    }
    let t = text.trim();
    if t.is_empty() {
        return "(empty body)".into();
    }
    let mut s: String = t.chars().take(500).collect();
    if s.len() < t.len() {
        s.push_str("...");
    }
    s
}

/// A reqwest error as a jingra error. The message names the kind and the causes, not the URL.
fn reqwest_error(op: &str, e: &reqwest::Error) -> QdrantError {
    let kind = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else if e.is_decode() || e.is_body() {
        "reading the response failed"
    } else {
        "request failed"
    };
    let mut msg = format!("{op}: {kind}");
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    if e.is_timeout() || e.is_connect() || (e.is_request() && e.status().is_none()) {
        QdrantError::Transient(msg)
    } else {
        QdrantError::Permanent(msg)
    }
}

// gRPC status codes (tonic::Code discriminants; tonic is not a direct dependency).
const CODE_CANCELLED: i32 = 1;
const CODE_UNKNOWN: i32 = 2;
const CODE_DEADLINE_EXCEEDED: i32 = 4;
const CODE_RESOURCE_EXHAUSTED: i32 = 8;
const CODE_ABORTED: i32 = 10;
const CODE_INTERNAL: i32 = 13;
const CODE_UNAVAILABLE: i32 = 14;

/// Whether a gRPC status is worth retrying. Unknown, Internal and Cancelled count only when the
/// message points at the transport (the client reports connect failures and timeouts that way).
fn grpc_code_transient(code: i32, message: &str) -> bool {
    match code {
        CODE_UNAVAILABLE | CODE_DEADLINE_EXCEEDED | CODE_RESOURCE_EXHAUSTED | CODE_ABORTED => true,
        CODE_UNKNOWN | CODE_INTERNAL | CODE_CANCELLED => looks_like_transport(message),
        _ => false,
    }
}

fn looks_like_transport(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "transport",
        "failed to connect",
        "connection",
        "broken pipe",
        "timeout expired",
        "timed out",
        "h2 protocol",
        "goaway",
        "dns error",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

fn grpc_error(op: &str, e: qdrant_client::QdrantError) -> QdrantError {
    use qdrant_client::QdrantError as E;
    match e {
        E::ResponseError { status } => {
            let msg = format!("{op}: gRPC {}: {}", status.code(), status.message());
            if grpc_code_transient(status.code() as i32, status.message()) {
                QdrantError::Transient(msg)
            } else {
                QdrantError::Permanent(msg)
            }
        }
        E::ResourceExhaustedError { status, .. } => QdrantError::Transient(format!(
            "{op}: gRPC {}: {}",
            status.code(),
            status.message()
        )),
        E::Io(io) => QdrantError::Transient(format!("{op}: {io}")),
        other => QdrantError::Permanent(format!("{op}: {other}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::experiment::*;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn target() -> QdrantTarget {
        QdrantTarget {
            url_env: "QDRANT_URL".into(),
            grpc_url_env: "QDRANT_GRPC_URL".into(),
            api_key_env: "QDRANT_API_KEY".into(),
            version: None,
            collection_prefix: "jingra".into(),
        }
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    pub(crate) fn exp() -> Experiment {
        Experiment {
            name: "t".into(),
            base_dir: PathBuf::from("."),
            qdrant: target(),
            distance: Distance::Cosine,
            top_k: vec![10],
            corpus: CorpusSpec {
                location: Location::File("c.parquet".into()),
                id_field: "id".into(),
                vector_field: "vector".into(),
            },
            queries: QueriesSpec {
                location: Location::File("q.parquet".into()),
                id_field: None,
                vector_field: "vector".into(),
                truth: TruthSource::Field("neighbors".into()),
                limit: None,
            },
            hnsw: None,
            builds: vec![],
            sweep: Sweep::default(),
            ingest: IngestOptions {
                clients: 4,
                batch: 1000,
                queue: 8,
                retries: 10,
                wait_indexed: Duration::from_secs(60),
                replace: true,
            },
            measure: MeasureOptions {
                workers: 4,
                warmup: 1,
                rounds: 3,
                keep_per_query: false,
                timeout: Duration::from_secs(30),
            },
            results: "file://./results".into(),
            report: ReportOptions {
                out: "report".into(),
                title: None,
                target_recall: 0.95,
                charts: true,
            },
        }
    }

    fn build() -> Build {
        Build {
            name: "b".into(),
            group: None,
            hnsw: None,
            quantization: None,
            datatype: None,
            on_disk: None,
            collection: None,
        }
    }

    #[test]
    fn create_body_plain() {
        let body = create_body_with(&exp(), &build(), Hnsw::default(), 100);
        assert_eq!(
            body,
            json!({"vectors": {"size": 100, "distance": "Cosine"}})
        );
    }

    #[test]
    fn create_body_quantization_passes_through() {
        let q = json!({"scalar": {"type": "int8", "quantile": 0.99, "always_ram": true}});
        let b = Build {
            quantization: Some(q.clone()),
            ..build()
        };
        let body = create_body_with(&exp(), &b, Hnsw::default(), 8);
        assert_eq!(body["quantization_config"], q);
    }

    #[test]
    fn create_body_datatype_and_on_disk() {
        let b = Build {
            datatype: Some("float16".into()),
            on_disk: Some(true),
            ..build()
        };
        let body = create_body_with(&exp(), &b, Hnsw::default(), 8);
        assert_eq!(
            body["vectors"],
            json!({"size": 8, "distance": "Cosine", "datatype": "float16", "on_disk": true})
        );
        let b = Build {
            on_disk: Some(false),
            ..build()
        };
        assert_eq!(
            create_body_with(&exp(), &b, Hnsw::default(), 8)["vectors"]["on_disk"],
            json!(false)
        );
    }

    #[test]
    fn create_body_hnsw_only_set_keys() {
        let body = create_body_with(
            &exp(),
            &build(),
            Hnsw {
                m: Some(32),
                ef_construct: None,
            },
            8,
        );
        assert_eq!(body["hnsw_config"], json!({"m": 32}));
        let body = create_body_with(
            &exp(),
            &build(),
            Hnsw {
                m: Some(32),
                ef_construct: Some(200),
            },
            8,
        );
        assert_eq!(body["hnsw_config"], json!({"m": 32, "ef_construct": 200}));
    }

    #[test]
    fn create_body_collection_deep_merge() {
        let b = Build {
            datatype: Some("float16".into()),
            collection: Some(json!({
                "vectors": {"on_disk": true},
                "hnsw_config": {"full_scan_threshold": 5000, "m": 64},
                "optimizers_config": {"indexing_threshold": 0},
                "shard_number": 2
            })),
            ..build()
        };
        let body = create_body_with(
            &exp(),
            &b,
            Hnsw {
                m: Some(16),
                ef_construct: Some(100),
            },
            8,
        );
        assert_eq!(
            body,
            json!({
                "vectors": {"size": 8, "distance": "Cosine", "datatype": "float16", "on_disk": true},
                "hnsw_config": {"m": 64, "ef_construct": 100, "full_scan_threshold": 5000},
                "optimizers_config": {"indexing_threshold": 0},
                "shard_number": 2
            })
        );
    }

    #[test]
    fn deep_merge_non_objects_replace() {
        let mut a = json!({"x": {"y": [1, 2]}, "z": 1});
        deep_merge(&mut a, &json!({"x": {"y": [3]}, "z": {"w": true}}));
        assert_eq!(a, json!({"x": {"y": [3]}, "z": {"w": true}}));
    }

    #[test]
    fn create_body_uses_hnsw_for() {
        // Goes through Experiment::hnsw_for (implemented in experiment.rs).
        let mut e = exp();
        e.hnsw = Some(Hnsw {
            m: Some(16),
            ef_construct: Some(100),
        });
        let b = Build {
            hnsw: Some(Hnsw {
                m: Some(32),
                ef_construct: None,
            }),
            ..build()
        };
        assert_eq!(
            create_body(&e, &b, 4)["hnsw_config"],
            json!({"m": 32, "ef_construct": 100})
        );
    }

    #[test]
    fn endpoint_derives_grpc_port() {
        let e = endpoint_from(&target(), env(&[("QDRANT_URL", "http://localhost:6333/")])).unwrap();
        assert_eq!(e.rest_url, "http://localhost:6333");
        assert_eq!(e.grpc_url, "http://localhost:6334");
        assert_eq!(e.api_key, None);

        let e = endpoint_from(&target(), env(&[("QDRANT_URL", "https://q.example.com")])).unwrap();
        assert_eq!(e.grpc_url, "https://q.example.com:6334");

        let e = endpoint_from(&target(), env(&[("QDRANT_URL", "http://h:8080")])).unwrap();
        assert_eq!(e.grpc_url, "http://h:8080");
    }

    #[test]
    fn endpoint_explicit_grpc_and_key() {
        let e = endpoint_from(
            &target(),
            env(&[
                ("QDRANT_URL", "http://h:6333"),
                ("QDRANT_GRPC_URL", "http://g:7000/"),
                ("QDRANT_API_KEY", "secret-key"),
            ]),
        )
        .unwrap();
        assert_eq!(e.grpc_url, "http://g:7000");
        assert_eq!(e.api_key.as_deref(), Some("secret-key"));
        let shown = format!("{e:?}");
        assert!(!shown.contains("secret-key"), "{shown}");
        assert!(shown.contains("<set>"));
    }

    #[test]
    fn endpoint_blank_values_count_as_unset() {
        let e = endpoint_from(
            &target(),
            env(&[
                ("QDRANT_URL", "http://h:6333"),
                ("QDRANT_GRPC_URL", " "),
                ("QDRANT_API_KEY", ""),
            ]),
        )
        .unwrap();
        assert_eq!(e.grpc_url, "http://h:6334");
        assert_eq!(e.api_key, None);
    }

    #[test]
    fn endpoint_missing_url_names_variable() {
        let mut t = target();
        t.url_env = "MY_QDRANT".into();
        for pairs in [&[][..], &[("MY_QDRANT", "  ")][..]] {
            match endpoint_from(&t, env(pairs)) {
                Err(QdrantError::Config(m)) => assert!(m.contains("MY_QDRANT"), "{m}"),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn endpoint_bad_url_is_config_error() {
        assert!(matches!(
            endpoint_from(&target(), env(&[("QDRANT_URL", "not a url")])),
            Err(QdrantError::Config(_))
        ));
    }

    #[test]
    fn http_classification() {
        assert!(http_status_transient(429));
        assert!(http_status_transient(500));
        assert!(http_status_transient(503));
        assert!(!http_status_transient(400));
        assert!(!http_status_transient(401));
        assert!(!http_status_transient(404));
    }

    #[test]
    fn grpc_classification() {
        assert!(grpc_code_transient(CODE_UNAVAILABLE, "x"));
        assert!(grpc_code_transient(CODE_DEADLINE_EXCEEDED, "x"));
        assert!(grpc_code_transient(CODE_RESOURCE_EXHAUSTED, "x"));
        assert!(grpc_code_transient(CODE_ABORTED, "x"));
        assert!(grpc_code_transient(CODE_UNKNOWN, "transport error"));
        assert!(grpc_code_transient(
            CODE_INTERNAL,
            "Failed to connect to http://h:6334/"
        ));
        assert!(grpc_code_transient(CODE_CANCELLED, "Timeout expired"));
        assert!(!grpc_code_transient(CODE_UNKNOWN, "bad vector"));
        assert!(!grpc_code_transient(
            3,
            "Wrong input: Vector dimension error"
        ));
        assert!(!grpc_code_transient(16, "Invalid api-key"));
        assert!(!grpc_code_transient(
            5,
            "Not found: Collection `x` doesn't exist!"
        ));
    }

    #[test]
    fn server_message_extracts_error() {
        assert_eq!(
            server_message(r#"{"status":{"error":"Wrong input"},"time":0.1}"#),
            "Wrong input"
        );
        assert_eq!(server_message("  "), "(empty body)");
        assert_eq!(server_message("plain"), "plain");
    }

    #[test]
    fn state_indexed_rules() {
        let s = state_from_info(
            &json!({"status": "green", "optimizer_status": "ok", "points_count": 10, "indexed_vectors_count": 7}),
        );
        assert_eq!(
            s,
            CollectionState {
                points: 10,
                indexed: true,
                status: "green".into(),
                indexed_vectors: 7,
            }
        );
        assert!(!state_from_info(&json!({"status": "yellow", "optimizer_status": "ok"})).indexed);
        assert!(
            !state_from_info(&json!({"status": "green", "optimizer_status": {"error": "x"}}))
                .indexed
        );
        assert!(
            !state_from_info(
                &json!({"status": "green", "optimizer_status": "ok", "update_queue": {"length": 3}})
            )
            .indexed
        );
    }

    #[test]
    fn ids_round_trip() {
        let u = uuid::Uuid::from_u128(42);
        assert_eq!(
            from_grpc_id(PointIdOptions::Num(7)).unwrap(),
            PointId::Num(7)
        );
        assert_eq!(
            from_grpc_id(PointIdOptions::Uuid(u.to_string())).unwrap(),
            PointId::Uuid(u)
        );
        assert!(from_grpc_id(PointIdOptions::Uuid("nope".into())).is_err());
        let p = point_struct(Point {
            id: PointId::Uuid(u),
            vector: vec![1.0],
            original_id: "abc".into(),
        });
        assert_eq!(
            p.id.unwrap().point_id_options,
            Some(PointIdOptions::Uuid(u.to_string()))
        );
        assert!(p.payload.contains_key("id"));
    }

    #[test]
    fn search_params_quantization_only_when_set() {
        let s = Setting {
            top_k: 10,
            hnsw_ef: Some(64),
            oversampling: None,
            rescore: None,
            ignore: None,
            exact: None,
            indexed_only: None,
        };
        let p = search_params(&s);
        assert_eq!(p.hnsw_ef, Some(64));
        assert!(p.quantization.is_none());
        let p = search_params(&Setting {
            rescore: Some(true),
            oversampling: Some(2.0),
            ..s
        });
        let q = p.quantization.unwrap();
        assert_eq!(
            (q.rescore, q.oversampling, q.ignore),
            (Some(true), Some(2.0), None)
        );
    }
}
