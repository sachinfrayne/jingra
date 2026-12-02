//! Qdrant engine implementation: gRPC via the official `qdrant-client` crate for everything
//! except collection creation, which goes straight to Qdrant's REST API as a JSON passthrough
//! (see [`QdrantEngine::create_index`]) so new Qdrant schema/quantization options work without
//! code changes here.

use super::{load_query_template, load_schema_template, unwrap_template, BenchmarkEngine, EngineError};
use crate::model::{Document, QueryParams, QueryResponse};
use async_trait::async_trait;
use qdrant_client::qdrant::{
    Condition, CreateFieldIndexCollectionBuilder, FieldType, Filter, PointId, PointStruct,
    QuantizationSearchParams, QueryPointsBuilder, SearchParamsBuilder,
};
use qdrant_client::{Payload, Qdrant, QdrantError};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};
use tonic::Code;
use uuid::Uuid;

const DEFAULT_GRPC_TIMEOUT_SECS: u64 = 30;
/// Collection creation can be slower than a query, and the REST client previously had no
/// timeout at all, so an unresponsive server hung `load` forever.
const DEFAULT_REST_TIMEOUT_SECS: u64 = 120;
const DEFAULT_VECTOR_FIELD: &str = "search_catalog_embedding";
const DEFAULT_POLL_INTERVAL_MS: u64 = 10_000;

pub struct QdrantEngine {
    config: HashMap<String, Value>,
    client: OnceLock<Qdrant>,
    rest_base_url: OnceLock<String>,
    rest_api_key: OnceLock<String>,
    http: OnceLock<reqwest::Client>,
    compiled_templates: RwLock<HashMap<String, Arc<CompiledQueryTemplate>>>,
    grpc_timeout: Duration,
    /// Hook for tests to shrink the awaitIndexReady poll interval; production default is 10s.
    poll_interval_ms: u64,
}

impl QdrantEngine {
    pub fn new(config: HashMap<String, Value>) -> Self {
        let grpc_timeout_secs = config
            .get("grpc_timeout_seconds")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_GRPC_TIMEOUT_SECS);
        Self {
            config,
            client: OnceLock::new(),
            rest_base_url: OnceLock::new(),
            rest_api_key: OnceLock::new(),
            http: OnceLock::new(),
            compiled_templates: RwLock::new(HashMap::new()),
            grpc_timeout: Duration::from_secs(grpc_timeout_secs),
            poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        }
    }

    /// Overrides the `await_index_ready` poll interval (production default: 10s). Exposed for
    /// tests so they don't have to wait out the real interval.
    pub fn with_poll_interval_ms(mut self, ms: u64) -> Self {
        self.poll_interval_ms = ms;
        self
    }

    fn config_string(&self, key: &str, default: &str) -> String {
        self.config
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    fn config_string_opt(&self, key: &str) -> Option<String> {
        self.config.get(key).and_then(Value::as_str).map(str::to_string)
    }

    fn require_client(&self) -> Result<&Qdrant, EngineError> {
        self.client
            .get()
            .ok_or_else(|| EngineError::Message("Qdrant client not initialized".into()))
    }

    fn require_rest(&self) -> Result<(&reqwest::Client, &str, Option<&str>), EngineError> {
        let http = self
            .http
            .get()
            .ok_or_else(|| EngineError::Message("Qdrant client not initialized".into()))?;
        let base = self
            .rest_base_url
            .get()
            .ok_or_else(|| EngineError::Message("Qdrant client not initialized".into()))?;
        let key = self.rest_api_key.get().map(String::as_str).filter(|k| !k.is_empty());
        Ok((http, base, key))
    }

    fn get_or_compile_template(&self, query_name: &str) -> Result<Arc<CompiledQueryTemplate>, EngineError> {
        if let Some(existing) = self.compiled_templates.read().unwrap().get(query_name) {
            return Ok(existing.clone());
        }
        let doc = load_query_template(query_name)?
            .ok_or_else(|| EngineError::Message(format!("Query template '{query_name}' not found")))?;
        let compiled = Arc::new(CompiledQueryTemplate::compile(&doc));
        self.compiled_templates
            .write()
            .unwrap()
            .insert(query_name.to_string(), compiled.clone());
        Ok(compiled)
    }
}

#[async_trait]
impl BenchmarkEngine for QdrantEngine {
    async fn connect(&self) -> Result<(), EngineError> {
        let url = match self.config_string_opt("url") {
            Some(u) => u,
            None => {
                let url_env = self.config_string("url_env", "QDRANT_URL");
                std::env::var(&url_env)
                    .map_err(|_| EngineError::Message(format!("Qdrant URL not set in config or environment: {url_env}")))?
            }
        };
        let api_key = self.config_string_opt("api_key").or_else(|| {
            let api_key_env = self.config_string("api_key_env", "QDRANT_API_KEY");
            std::env::var(&api_key_env).ok()
        });

        let use_tls = url.starts_with("https://");
        let host_port = url.trim_start_matches("https://").trim_start_matches("http://");
        let (host, port) = match host_port.split_once(':') {
            Some((h, p)) => (
                h.to_string(),
                p.parse::<u16>()
                    .map_err(|_| EngineError::Message(format!("Invalid Qdrant port in URL: {url}")))?,
            ),
            None => (host_port.to_string(), 6334),
        };

        let mut builder = Qdrant::from_url(&url).timeout(self.grpc_timeout);
        if let Some(key) = &api_key {
            builder = builder.api_key(key.clone());
        }
        let client = builder
            .build()
            .map_err(|e| EngineError::Message(format!("Failed to connect to Qdrant: {e}")))?;
        client
            .list_collections()
            .await
            .map_err(|e| EngineError::Message(format!("Failed to connect to Qdrant: {e}")))?;

        let rest_base_url = match self.config_string_opt("rest_url") {
            Some(u) => u,
            None => format!("{}://{}:6333", if use_tls { "https" } else { "http" }, host),
        };

        let _ = self.client.set(client);
        let _ = self.rest_base_url.set(rest_base_url.clone());
        let _ = self.rest_api_key.set(api_key.unwrap_or_default());
        let rest_timeout = Duration::from_secs(
            self.config
                .get("rest_timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_REST_TIMEOUT_SECS),
        );
        let mut http = reqwest::Client::builder().timeout(rest_timeout);
        for cert in extra_root_certificates_from(&rest_base_url, std::env::var("SSL_CERT_FILE").ok())? {
            http = http.add_root_certificate(cert);
        }
        let http = http
            .build()
            .map_err(|e| EngineError::Message(format!("Failed to build REST client: {e}")))?;
        let _ = self.http.set(http);
        let _ = port; // parsed for validation; gRPC port itself is embedded in `url` already
        Ok(())
    }

    async fn create_index(&self, index_name: &str, schema_name: &str) -> Result<(), EngineError> {
        let (http, base, api_key) = self.require_rest()?;

        if self.index_exists(index_name).await? {
            return Err(EngineError::Message(format!("Collection '{index_name}' already exists")));
        }

        let doc = load_schema_template(schema_name)?
            .ok_or_else(|| EngineError::Message(format!("Schema template '{schema_name}' not found")))?;
        let template = unwrap_template(&doc);

        let schema_for_rest = if template.get("vectors").is_some() {
            normalize_vector_distance(template)
        } else {
            return Err(EngineError::Message(format!(
                "Schema must have 'vectors' (direct Qdrant format). Schema: {template}"
            )));
        };

        let mut req = http.put(format!("{base}/collections/{index_name}")).json(&schema_for_rest);
        if let Some(key) = api_key {
            req = req.header("api-key", key);
        }
        let response = req
            .send()
            .await
            .map_err(|e| EngineError::Message(format!("Failed to create collection '{index_name}': {e}")))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(EngineError::Message(format!(
                "Qdrant REST PUT /collections/{index_name} returned HTTP {status}: {body}"
            )));
        }

        if let Some(indexes) = template.get("payload_indexes").and_then(Value::as_array) {
            for spec in indexes {
                let field_name = spec
                    .get("field_name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::Message("payload_indexes entry missing field_name".into()))?;
                let field_schema = spec
                    .get("field_schema")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::Message("payload_indexes entry missing field_schema".into()))?;
                self.create_payload_index(index_name, field_name, field_schema).await?;
            }
        }

        Ok(())
    }

    async fn index_exists(&self, index_name: &str) -> Result<bool, EngineError> {
        let client = self.require_client()?;
        client
            .collection_exists(index_name)
            .await
            .map_err(|e| EngineError::Message(format!("Failed to check if collection exists: {e}")))
    }

    async fn delete_index(&self, index_name: &str) -> Result<(), EngineError> {
        let client = self.require_client()?;
        match client.delete_collection(index_name).await {
            Ok(_) => Ok(()),
            Err(qdrant_client::QdrantError::ResponseError { status }) if status.code() == Code::NotFound => Ok(()),
            Err(e) => Err(EngineError::Message(format!("Failed to delete collection '{index_name}': {e}"))),
        }
    }

    async fn ingest(
        &self,
        documents: &[Document],
        index_name: &str,
        id_field: Option<&str>,
    ) -> Result<usize, EngineError> {
        let client = self.require_client()?;
        let vector_field = self.config_string("vector_field", DEFAULT_VECTOR_FIELD);

        let (points, skipped) = build_points(documents, &vector_field, id_field);
        if skipped > 0 {
            // Surfaces again in `load` as an "incomplete load" error, because skipped documents
            // are not counted as ingested; this line says why.
            tracing::warn!("Skipped {skipped} document(s) with no usable '{vector_field}' vector field in this batch");
        }

        let count = points.len();
        if count == 0 {
            // Qdrant rejects an empty upsert ("Empty update request"): nothing to send.
            return Ok(0);
        }
        client
            // `wait(true)`: without it Qdrant acknowledges the upsert before it's actually
            // applied, so an immediately-following document_count()/query() can race ahead of
            // this batch -- exactly what a benchmark harness must not tolerate.
            .upsert_points(qdrant_client::qdrant::UpsertPointsBuilder::new(index_name, points).wait(true))
            .await
            .map_err(|e| classify_qdrant_error("Failed to ingest documents", e))?;
        Ok(count)
    }

    async fn query(
        &self,
        index_name: &str,
        query_name: &str,
        params: &QueryParams,
    ) -> Result<QueryResponse, EngineError> {
        let client = self.require_client()?;
        let compiled = self.get_or_compile_template(query_name)?;

        let query_vector = compiled
            .vector
            .resolve(params)
            .or_else(|| params.get_float_list("query_vector"))
            .ok_or_else(|| EngineError::Message("query_vector is required for Qdrant search".into()))?;
        let limit = compiled
            .limit
            .resolve(params)
            .or_else(|| params.get_integer("size"))
            .unwrap_or(10)
            .max(0) as u64;

        let mut search_params = SearchParamsBuilder::default();
        if compiled.exact {
            search_params = search_params.exact(true);
        } else {
            if let Some(ef) = compiled.hnsw_ef.resolve(params) {
                search_params = search_params.hnsw_ef(ef.max(0) as u64);
            }
            if let Some(quantization) = compiled.quantization_params(params) {
                search_params = search_params.quantization(quantization);
            }
        }

        let mut builder = QueryPointsBuilder::new(index_name)
            .query(query_vector)
            .limit(limit)
            .params(search_params)
            .with_payload(compiled.with_payload)
            .with_vectors(compiled.with_vector);
        if let Some(filter) = compiled.static_filter.clone() {
            builder = builder.filter(filter);
        }

        let start = Instant::now();
        let response = client
            .query(builder)
            .await
            .map_err(|e| EngineError::Message(format!("Query execution failed: {e}")))?;
        let client_latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        // Qdrant reports server time in (fractional) seconds; keep sub-millisecond precision.
        let server_latency_ms = response.time * 1000.0;

        let document_ids = response
            .result
            .iter()
            .map(|p| point_id_to_string(p.id.as_ref()))
            .collect();

        Ok(QueryResponse::new(
            document_ids,
            Some(client_latency_ms),
            Some(server_latency_ms),
        ))
    }

    async fn document_count(&self, index_name: &str) -> Result<u64, EngineError> {
        let client = self.require_client()?;
        let info = client
            .collection_info(index_name)
            .await
            .map_err(|e| EngineError::Message(format!("Failed to get document count: {e}")))?;
        Ok(info.result.and_then(|r| r.points_count).unwrap_or(0))
    }

    fn engine_name(&self) -> &'static str {
        "qdrant"
    }

    fn short_name(&self) -> &'static str {
        "qd"
    }

    async fn version(&self) -> Result<String, EngineError> {
        let client = self.require_client()?;
        let health = client
            .health_check()
            .await
            .map_err(|e| EngineError::Message(format!("Failed to get version: {e}")))?;
        Ok(health.version)
    }

    async fn index_metadata(&self, index_name: &str) -> Result<HashMap<String, String>, EngineError> {
        let client = self.require_client()?;
        let mut metadata = HashMap::new();
        let info = client
            .collection_info(index_name)
            .await
            .map_err(|e| EngineError::Message(format!("Failed to get collection metadata: {e}")))?;
        if let Some(result) = info.result
            && let Some(count) = result.points_count
        {
            metadata.insert("points_count".to_string(), count.to_string());
        }
        Ok(metadata)
    }

    fn schema_template(&self, schema_name: &str) -> Result<Option<HashMap<String, Value>>, EngineError> {
        let Some(doc) = load_schema_template(schema_name)? else {
            return Ok(None);
        };
        let template = unwrap_template(&doc);
        match template {
            Value::Object(map) => Ok(Some(map.clone().into_iter().collect())),
            _ => Ok(None),
        }
    }

    async fn await_index_ready(&self, index_name: &str, timeout: Duration) -> Result<(), EngineError> {
        use qdrant_client::qdrant::CollectionStatus;

        let client = self.require_client()?;
        let started = Instant::now();
        loop {
            let info = match client.collection_info(index_name).await {
                Ok(info) => info,
                Err(e) => {
                    let e = classify_qdrant_error(&format!("Error polling Qdrant optimizer status for collection '{index_name}'"), e);
                    let elapsed = started.elapsed();
                    // Indexing can take hours; one dropped request must not throw that away.
                    if poll_error_action(e.is_transient(), elapsed, timeout) == PollErrorAction::Fail {
                        return Err(e);
                    }
                    tracing::warn!("{e}; will keep waiting ({}s elapsed)", elapsed.as_secs());
                    tokio::time::sleep(Duration::from_millis(self.poll_interval_ms)).await;
                    continue;
                }
            };
            let Some(result) = info.result else {
                return Err(EngineError::Message(format!(
                    "Qdrant returned no collection info for '{index_name}'"
                )));
            };
            let green = result.status == CollectionStatus::Green as i32;
            let ok = result.optimizer_status.as_ref().map(|s| s.ok).unwrap_or(false);
            let elapsed = started.elapsed();
            match index_readiness(green, ok, elapsed, timeout) {
                Readiness::Ready => return Ok(()),
                Readiness::TimedOut => {
                    return Err(EngineError::Message(format!(
                        "Collection '{index_name}' was not ready after {}s (status green: {green}, optimizer ok: {ok}); \
                         raise load.index_ready_timeout_seconds if indexing is just slow",
                        timeout.as_secs()
                    )));
                }
                Readiness::Waiting => {
                    tracing::info!(
                        "Waiting for '{index_name}' to finish indexing ({}s elapsed): status green: {green}, optimizer ok: {ok}, indexed vectors: {}/{}",
                        elapsed.as_secs(),
                        result.indexed_vectors_count.unwrap_or(0),
                        result.points_count.unwrap_or(0),
                    );
                    tokio::time::sleep(Duration::from_millis(self.poll_interval_ms)).await;
                }
            }
        }
    }
}

impl QdrantEngine {
    async fn create_payload_index(&self, index_name: &str, field_name: &str, field_schema: &str) -> Result<(), EngineError> {
        let client = self.require_client()?;
        let field_type = match field_schema.to_lowercase().as_str() {
            "integer" => FieldType::Integer,
            "float" => FieldType::Float,
            "bool" | "boolean" => FieldType::Bool,
            "geo" => FieldType::Geo,
            "text" => FieldType::Text,
            _ => FieldType::Keyword,
        };
        client
            .create_field_index(CreateFieldIndexCollectionBuilder::new(index_name, field_name, field_type))
            .await
            .map_err(|e| EngineError::Message(format!("Failed to create payload index on '{field_name}': {e}")))?;
        Ok(())
    }
}

/// Extra trusted root certificates for the REST client, from the PEM bundle named by
/// `SSL_CERT_FILE`. The gRPC client already honors that variable through the system certificate
/// loader, but the REST client's platform verifier (macOS and Windows) does not, so without
/// this a private CA would work for queries and ingest yet fail when creating the collection.
///
/// Only consulted for `https://` REST URLs: a stale `SSL_CERT_FILE` in the environment must not
/// break a plain-http connection that never uses TLS.
fn extra_root_certificates_from(
    rest_base_url: &str,
    ssl_cert_file: Option<String>,
) -> Result<Vec<reqwest::Certificate>, EngineError> {
    if !rest_base_url.starts_with("https://") {
        return Ok(Vec::new());
    }
    match ssl_cert_file.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        Some(path) => load_pem_bundle(std::path::Path::new(path)),
        None => Ok(Vec::new()),
    }
}

fn load_pem_bundle(path: &std::path::Path) -> Result<Vec<reqwest::Certificate>, EngineError> {
    let pem = std::fs::read(path)
        .map_err(|e| EngineError::Message(format!("Cannot read certificate file {}: {e}", path.display())))?;
    let certs = reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| EngineError::Message(format!("Invalid certificate file {}: {e}", path.display())))?;
    if certs.is_empty() {
        return Err(EngineError::Message(format!("Certificate file {} contains no certificates", path.display())));
    }
    Ok(certs)
}

/// Builds upsert points from documents, returning them plus how many documents were skipped
/// because they had no usable vector in `vector_field`.
fn build_points(documents: &[Document], vector_field: &str, id_field: Option<&str>) -> (Vec<PointStruct>, usize) {
    let mut points = Vec::with_capacity(documents.len());
    let mut skipped = 0usize;
    for doc in documents {
        let Some(vector) = doc.get_float_list(vector_field) else {
            skipped += 1;
            continue;
        };
        let point_id = resolve_point_id(id_field.and_then(|f| doc.get_id_string(f)));
        // Copy only the payload fields: the vector (the bulk of a document) was already
        // converted to a compact Vec<f32> above and is not part of the payload.
        let fields: HashMap<String, Value> = doc
            .fields()
            .iter()
            .filter(|(k, _)| k.as_str() != vector_field)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let payload: Payload = fields.into();
        points.push(PointStruct::new(point_id, vector, payload));
    }
    (points, skipped)
}

/// gRPC status codes that can clear up on retry (server busy, restarting, or unreachable).
/// Everything else (invalid argument, unauthenticated, not found, ...) is a request that will
/// fail identically every time, so retrying it only hides the problem.
fn is_transient_code(code: Code) -> bool {
    matches!(
        code,
        Code::Unavailable
            | Code::DeadlineExceeded
            | Code::ResourceExhausted
            | Code::Aborted
            | Code::Cancelled
            | Code::Unknown
            | Code::Internal
    )
}

/// Wraps a client error with context, marking it [`EngineError::Transient`] when a retry could
/// succeed. Transport failures (connection refused or reset) surface from tonic as `Unavailable`
/// or `Unknown` statuses, so they land in the transient bucket via [`is_transient_code`].
fn classify_qdrant_error(context: &str, err: QdrantError) -> EngineError {
    let transient = match &err {
        QdrantError::ResponseError { status } => is_transient_code(status.code()),
        QdrantError::ResourceExhaustedError { .. } | QdrantError::Io(_) | QdrantError::Reqwest(_) => true,
        _ => false,
    };
    let message = format!("{context}: {err}");
    if transient {
        EngineError::Transient(message)
    } else {
        EngineError::Message(message)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Readiness {
    Ready,
    Waiting,
    TimedOut,
}

#[derive(Debug, PartialEq, Eq)]
enum PollErrorAction {
    Retry,
    Fail,
}

/// What `await_index_ready` does when polling the collection fails: ride out transient errors
/// until the deadline, fail at once on permanent ones.
fn poll_error_action(transient: bool, elapsed: Duration, timeout: Duration) -> PollErrorAction {
    if transient && elapsed <= timeout {
        PollErrorAction::Retry
    } else {
        PollErrorAction::Fail
    }
}

/// Decides what `await_index_ready` does next. Being ready always wins over the deadline.
fn index_readiness(green: bool, optimizer_ok: bool, elapsed: Duration, timeout: Duration) -> Readiness {
    if green && optimizer_ok {
        Readiness::Ready
    } else if elapsed > timeout {
        Readiness::TimedOut
    } else {
        Readiness::Waiting
    }
}

/// Resolves a document's natural id (if present and parseable) into a Qdrant point ID,
/// falling back to a deterministic name-based UUID (stable across re-ingests of the same
/// document) and finally a random UUID when there is no natural id at all.
///
/// `Uuid::new_v5` with a fixed namespace means the same input id string always maps to the
/// same point ID, so re-ingesting a document overwrites rather than duplicates it.
fn resolve_point_id(id_str: Option<String>) -> PointId {
    match id_str {
        Some(s) => {
            if let Ok(num) = s.parse::<u64>() {
                PointId::from(num)
            } else if let Ok(uuid) = Uuid::parse_str(&s) {
                PointId::from(uuid)
            } else {
                PointId::from(Uuid::new_v5(&Uuid::NAMESPACE_OID, s.as_bytes()))
            }
        }
        None => PointId::from(Uuid::new_v4()),
    }
}

fn point_id_to_string(id: Option<&PointId>) -> String {
    use qdrant_client::qdrant::point_id::PointIdOptions;
    match id.and_then(|p| p.point_id_options.as_ref()) {
        Some(PointIdOptions::Num(n)) => n.to_string(),
        Some(PointIdOptions::Uuid(u)) => u.clone(),
        None => String::new(),
    }
}

/// Normalizes `vectors.distance` to Qdrant's capitalized REST form (`"dot"` -> `"Dot"`,
/// `"l2"`/`"euclidean"` -> `"Euclid"`, unknown values default to `"Cosine"`) so schema files can
/// use lowercase aliases.
fn normalize_vector_distance(template: &Value) -> Value {
    let mut copy = template.clone();
    let Some(vectors) = copy.get_mut("vectors") else {
        return copy;
    };
    let Some(raw) = vectors.get("distance").and_then(Value::as_str) else {
        return copy;
    };
    let normalized = normalize_distance_name(raw);
    vectors["distance"] = Value::String(normalized);
    copy
}

fn normalize_distance_name(raw: &str) -> String {
    match raw.to_lowercase().as_str() {
        "cosine" => "Cosine",
        "euclid" | "euclidean" | "l2" => "Euclid",
        "dot" => "Dot",
        "manhattan" => "Manhattan",
        _ => "Cosine",
    }
    .to_string()
}

#[derive(Debug, Clone, PartialEq)]
struct IntExpr {
    literal: Option<i64>,
    param: Option<String>,
}

impl IntExpr {
    fn none() -> Self {
        Self { literal: None, param: None }
    }

    fn resolve(&self, params: &QueryParams) -> Option<i64> {
        self.literal.or_else(|| self.param.as_deref().and_then(|p| params.get_integer(p)))
    }

    fn compile(expr: Option<&str>) -> Self {
        let Some(expr) = expr else { return Self::none() };
        let trimmed = expr.trim();
        if let Some(inner) = trimmed.strip_prefix("{{").and_then(|s| s.strip_suffix("}}")) {
            let name = inner.trim();
            Self {
                literal: None,
                param: if name.is_empty() { None } else { Some(name.to_string()) },
            }
        } else if let Ok(v) = trimmed.parse::<i64>() {
            Self { literal: Some(v), param: None }
        } else {
            Self::none()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct DoubleExpr {
    literal: Option<f64>,
    param: Option<String>,
}

impl DoubleExpr {
    fn none() -> Self {
        Self { literal: None, param: None }
    }

    fn resolve(&self, params: &QueryParams) -> Option<f64> {
        self.literal.or_else(|| self.param.as_deref().and_then(|p| params.get_f64(p)))
    }

    fn compile(expr: Option<&str>) -> Self {
        let Some(expr) = expr else { return Self::none() };
        let trimmed = expr.trim();
        if let Some(inner) = trimmed.strip_prefix("{{").and_then(|s| s.strip_suffix("}}")) {
            let name = inner.trim();
            Self {
                literal: None,
                param: if name.is_empty() { None } else { Some(name.to_string()) },
            }
        } else if let Ok(v) = trimmed.parse::<f64>() {
            Self { literal: Some(v), param: None }
        } else {
            Self::none()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct VectorExpr {
    literal: Option<Vec<f32>>,
    param: Option<String>,
}

impl VectorExpr {
    fn none() -> Self {
        Self { literal: None, param: None }
    }

    fn resolve(&self, params: &QueryParams) -> Option<Vec<f32>> {
        if let Some(v) = &self.literal {
            return Some(v.clone());
        }
        self.param.as_deref().and_then(|p| params.get_float_list(p))
    }

    fn compile(node: Option<&Value>) -> Self {
        match node {
            None | Some(Value::Null) => Self::none(),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                match trimmed.strip_prefix("{{").and_then(|x| x.strip_suffix("}}")) {
                    Some(inner) => {
                        let name = inner.trim();
                        Self {
                            literal: None,
                            param: if name.is_empty() { None } else { Some(name.to_string()) },
                        }
                    }
                    None => Self::none(),
                }
            }
            Some(Value::Array(arr)) => {
                let mut v = Vec::with_capacity(arr.len());
                for e in arr {
                    match e.as_f64() {
                        Some(f) => v.push(f as f32),
                        None => return Self::none(),
                    }
                }
                Self { literal: Some(v), param: None }
            }
            _ => Self::none(),
        }
    }
}

/// A boolean that is either fixed in the template (`true`, `false`, or the strings `"true"` /
/// `"false"`) or taken from a `{{param}}` placeholder, so it can be swept like `hnsw_ef`.
#[derive(Debug, Clone, PartialEq)]
struct BoolExpr {
    literal: Option<bool>,
    param: Option<String>,
}

impl BoolExpr {
    fn none() -> Self {
        Self { literal: None, param: None }
    }

    fn literal(value: bool) -> Self {
        Self { literal: Some(value), param: None }
    }

    fn resolve(&self, params: &QueryParams) -> Option<bool> {
        self.literal.or_else(|| self.param.as_deref().and_then(|p| params.get_bool(p)))
    }

    fn compile(node: Option<&Value>) -> Self {
        match node {
            Some(Value::Bool(b)) => Self::literal(*b),
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if let Some(inner) = trimmed.strip_prefix("{{").and_then(|x| x.strip_suffix("}}")) {
                    let name = inner.trim();
                    Self {
                        literal: None,
                        param: if name.is_empty() { None } else { Some(name.to_string()) },
                    }
                } else {
                    match trimmed {
                        "true" => Self::literal(true),
                        "false" => Self::literal(false),
                        _ => Self::none(),
                    }
                }
            }
            _ => Self::none(),
        }
    }
}

/// Turns a JSON scalar into the `{{param}}`-or-literal expression text `IntExpr`/`DoubleExpr`
/// compile from. Numbers and strings are both accepted.
fn json_scalar_to_text(node: Option<&Value>) -> Option<String> {
    match node {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct CompiledQueryTemplate {
    vector: VectorExpr,
    limit: IntExpr,
    hnsw_ef: IntExpr,
    exact: bool,
    quant_rescore: BoolExpr,
    /// True when the template has a `quantization` block but no `rescore` key.
    quant_rescore_implicit: bool,
    quant_ignore: BoolExpr,
    quant_oversampling: DoubleExpr,
    static_filter: Option<Filter>,
    with_payload: bool,
    with_vector: bool,
}

impl CompiledQueryTemplate {
    fn compile(doc: &Value) -> Self {
        let template = unwrap_template(doc);

        let vector = VectorExpr::compile(template.get("vector"));
        let limit = IntExpr::compile(json_scalar_to_text(template.get("limit")).as_deref());

        let params = template.get("params");
        let exact = params.and_then(|p| p.get("exact")).and_then(Value::as_bool).unwrap_or(false);

        let mut hnsw_ef = IntExpr::none();
        let mut quant_rescore = BoolExpr::none();
        let mut quant_rescore_implicit = false;
        let mut quant_ignore = BoolExpr::none();
        let mut quant_oversampling = DoubleExpr::none();
        if !exact
            && let Some(p) = params
        {
            hnsw_ef = IntExpr::compile(json_scalar_to_text(p.get("hnsw_ef")).as_deref());
            if let Some(q) = p.get("quantization") {
                quant_rescore_implicit = q.get("rescore").is_none();
                quant_rescore = BoolExpr::compile(q.get("rescore"));
                quant_ignore = BoolExpr::compile(q.get("ignore"));
                quant_oversampling = DoubleExpr::compile(json_scalar_to_text(q.get("oversampling")).as_deref());
            }
        }

        let static_filter = template.get("filter").and_then(parse_filter);
        let with_payload = template.get("with_payload").and_then(Value::as_bool).unwrap_or(false);
        let with_vector = template.get("with_vector").and_then(Value::as_bool).unwrap_or(false);

        Self {
            vector,
            limit,
            hnsw_ef,
            exact,
            quant_rescore,
            quant_rescore_implicit,
            quant_ignore,
            quant_oversampling,
            static_filter,
            with_payload,
            with_vector,
        }
    }
}

impl CompiledQueryTemplate {
    /// The quantization search settings for one query, or `None` when nothing resolves, which
    /// leaves Qdrant's defaults in place. Settings that do not resolve stay unset, so one
    /// template serves both quantized and unquantized variants of a sweep.
    ///
    /// Without a `rescore` key, rescoring is switched on whenever other quantization settings
    /// are sent, exactly as before this was configurable; it never sends settings on its own.
    fn quantization_params(&self, params: &QueryParams) -> Option<QuantizationSearchParams> {
        let explicit_rescore = if self.quant_rescore_implicit { None } else { self.quant_rescore.resolve(params) };
        let ignore = self.quant_ignore.resolve(params);
        let oversampling = self.quant_oversampling.resolve(params);
        if explicit_rescore.is_none() && ignore.is_none() && oversampling.is_none() {
            return None;
        }
        let rescore = if self.quant_rescore_implicit { Some(true) } else { explicit_rescore };
        Some(QuantizationSearchParams { ignore, rescore, oversampling })
    }
}

/// Parses `{must: [{key, match: {value}}]}` into a Qdrant `Filter`. Returns `None` if there are
/// no valid `must` conditions.
fn parse_filter(filter_node: &Value) -> Option<Filter> {
    let must = filter_node.get("must")?.as_array()?;
    let mut conditions = Vec::new();
    for condition in must {
        let key = condition.get("key")?.as_str()?;
        let value = condition.get("match")?.get("value")?;
        let match_value = build_match_value(value)?;
        conditions.push(Condition::matches(key, match_value));
    }
    if conditions.is_empty() {
        None
    } else {
        Some(Filter::must(conditions))
    }
}

fn build_match_value(value: &Value) -> Option<qdrant_client::qdrant::r#match::MatchValue> {
    use qdrant_client::qdrant::r#match::MatchValue;
    match value {
        Value::Bool(b) => Some(MatchValue::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(MatchValue::from(i))
            } else {
                n.as_f64().map(|f| {
                    if f == f.floor() {
                        MatchValue::from(f as i64)
                    } else {
                        MatchValue::from(f.to_string())
                    }
                })
            }
        }
        Value::String(s) => Some(MatchValue::from(s.clone())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params_with(pairs: &[(&str, Value)]) -> QueryParams {
        let mut p = QueryParams::default();
        for (k, v) in pairs {
            p.put(k.to_string(), v.clone());
        }
        p
    }

    #[test]
    fn int_expr_literal() {
        let e = IntExpr::compile(Some("42"));
        assert_eq!(e.resolve(&QueryParams::default()), Some(42));
    }

    #[test]
    fn int_expr_param_placeholder() {
        let e = IntExpr::compile(Some("{{hnsw_ef}}"));
        let params = params_with(&[("hnsw_ef", json!(128))]);
        assert_eq!(e.resolve(&params), Some(128));
        assert_eq!(e.resolve(&QueryParams::default()), None);
    }

    #[test]
    fn int_expr_empty_placeholder_and_garbage_resolve_to_none() {
        assert_eq!(IntExpr::compile(Some("{{}}")).resolve(&QueryParams::default()), None);
        assert_eq!(IntExpr::compile(Some("not-a-number")).resolve(&QueryParams::default()), None);
        assert_eq!(IntExpr::compile(None).resolve(&QueryParams::default()), None);
    }

    #[test]
    fn double_expr_literal_and_param() {
        let literal = DoubleExpr::compile(Some("1.5"));
        assert_eq!(literal.resolve(&QueryParams::default()), Some(1.5));

        let param = DoubleExpr::compile(Some("{{oversampling}}"));
        let params = params_with(&[("oversampling", json!(2.4))]);
        assert_eq!(param.resolve(&params), Some(2.4));
    }

    #[test]
    fn vector_expr_literal_array() {
        let e = VectorExpr::compile(Some(&json!([1.0, 2.0, 3.0])));
        assert_eq!(e.resolve(&QueryParams::default()), Some(vec![1.0, 2.0, 3.0]));
    }

    #[test]
    fn vector_expr_non_numeric_array_is_none() {
        let e = VectorExpr::compile(Some(&json!([1.0, "oops"])));
        assert_eq!(e.resolve(&QueryParams::default()), None);
    }

    #[test]
    fn vector_expr_param_placeholder() {
        let e = VectorExpr::compile(Some(&json!("{{query_vector}}")));
        let params = params_with(&[("query_vector", json!([4.0, 5.0]))]);
        assert_eq!(e.resolve(&params), Some(vec![4.0, 5.0]));
    }

    #[test]
    fn compiled_query_template_from_demo_style_json() {
        let doc = json!({
            "vector": "{{query_vector}}",
            "limit": "{{size}}",
            "with_payload": false,
            "with_vector": false,
            "params": {
                "hnsw_ef": "{{hnsw_ef}}",
                "quantization": {"rescore": true, "oversampling": "{{oversampling}}"}
            }
        });
        let compiled = CompiledQueryTemplate::compile(&doc);
        let params = params_with(&[
            ("query_vector", json!([1.0, 2.0])),
            ("size", json!(10)),
            ("hnsw_ef", json!(64)),
            ("oversampling", json!(2.0)),
        ]);
        assert_eq!(compiled.vector.resolve(&params), Some(vec![1.0, 2.0]));
        assert_eq!(compiled.limit.resolve(&params), Some(10));
        assert!(!compiled.exact);
        assert_eq!(compiled.hnsw_ef.resolve(&params), Some(64));
        assert_eq!(compiled.quant_rescore.resolve(&params), Some(true));
        assert_eq!(compiled.quant_oversampling.resolve(&params), Some(2.0));
        assert!(!compiled.with_payload);
        assert!(!compiled.with_vector);
    }

    #[test]
    fn rescore_and_ignore_can_be_swept_as_params() {
        let doc = json!({"vector": "{{query_vector}}", "params": {"quantization": {
            "rescore": "{{rescore}}", "ignore": "{{ignore}}", "oversampling": "{{oversampling}}"}}});
        let compiled = CompiledQueryTemplate::compile(&doc);

        let on = params_with(&[("rescore", json!(true)), ("ignore", json!(false)), ("oversampling", json!(2.0))]);
        let q = compiled.quantization_params(&on).expect("quantization params");
        assert_eq!((q.rescore, q.ignore, q.oversampling), (Some(true), Some(false), Some(2.0)));

        let off = params_with(&[("rescore", json!(false))]);
        let q = compiled.quantization_params(&off).expect("rescore alone must still be sent");
        assert_eq!((q.rescore, q.ignore, q.oversampling), (Some(false), None, None));
    }

    #[test]
    fn quantization_params_are_omitted_when_nothing_resolves() {
        // A template with only placeholders, run without those params (for example the
        // unquantized baseline in a sweep), must not send any quantization settings.
        let doc = json!({"params": {"quantization": {"rescore": "{{rescore}}", "oversampling": "{{oversampling}}"}}});
        assert!(CompiledQueryTemplate::compile(&doc).quantization_params(&QueryParams::default()).is_none());

        let no_block = json!({"params": {"hnsw_ef": 64}});
        assert!(CompiledQueryTemplate::compile(&no_block).quantization_params(&QueryParams::default()).is_none());
    }

    #[test]
    fn rescore_literals_and_the_backward_compatible_default() {
        let literal = json!({"params": {"quantization": {"rescore": false, "oversampling": 3.0}}});
        let q = CompiledQueryTemplate::compile(&literal).quantization_params(&QueryParams::default()).unwrap();
        assert_eq!((q.rescore, q.oversampling), (Some(false), Some(3.0)));

        // Existing templates without a rescore key keep the old behavior: rescore on.
        let legacy = json!({"params": {"quantization": {"oversampling": "{{oversampling}}"}}});
        let q = CompiledQueryTemplate::compile(&legacy)
            .quantization_params(&params_with(&[("oversampling", json!(2.0))]))
            .unwrap();
        assert_eq!((q.rescore, q.oversampling), (Some(true), Some(2.0)));
    }

    #[test]
    fn bool_expr_compiles_literals_strings_and_placeholders() {
        let none = QueryParams::default();
        assert_eq!(BoolExpr::compile(Some(&json!(true))).resolve(&none), Some(true));
        assert_eq!(BoolExpr::compile(Some(&json!("false"))).resolve(&none), Some(false));
        assert_eq!(BoolExpr::compile(Some(&json!("{{r}}"))).resolve(&params_with(&[("r", json!(true))])), Some(true));
        assert_eq!(BoolExpr::compile(Some(&json!("{{r}}"))).resolve(&none), None);
        assert_eq!(BoolExpr::compile(Some(&json!("maybe"))).resolve(&none), None);
        assert_eq!(BoolExpr::compile(None).resolve(&none), None);
    }

    #[test]
    fn compiled_query_template_exact_skips_hnsw_and_quantization() {
        let doc = json!({"vector": [1.0], "limit": 5, "params": {"exact": true, "hnsw_ef": "10"}});
        let compiled = CompiledQueryTemplate::compile(&doc);
        assert!(compiled.exact);
        assert_eq!(compiled.hnsw_ef.resolve(&QueryParams::default()), None);
    }

    #[test]
    fn distance_normalization_covers_all_known_aliases_and_defaults_unknown_to_cosine() {
        assert_eq!(normalize_distance_name("cosine"), "Cosine");
        assert_eq!(normalize_distance_name("Cosine"), "Cosine");
        assert_eq!(normalize_distance_name("dot"), "Dot");
        assert_eq!(normalize_distance_name("l2"), "Euclid");
        assert_eq!(normalize_distance_name("euclidean"), "Euclid");
        assert_eq!(normalize_distance_name("euclid"), "Euclid");
        assert_eq!(normalize_distance_name("manhattan"), "Manhattan");
        assert_eq!(normalize_distance_name("something-else"), "Cosine");
    }

    #[test]
    fn normalize_vector_distance_rewrites_only_the_distance_field() {
        let template = json!({"vectors": {"size": 384, "distance": "l2"}, "payload_indexes": []});
        let normalized = normalize_vector_distance(&template);
        assert_eq!(normalized["vectors"]["distance"], json!("Euclid"));
        assert_eq!(normalized["vectors"]["size"], json!(384));
        assert_eq!(normalized["payload_indexes"], json!([]));
    }

    #[test]
    fn normalize_vector_distance_no_op_without_vectors_field() {
        let template = json!({"mappings": {}});
        assert_eq!(normalize_vector_distance(&template), template);
    }

    #[test]
    fn parse_filter_builds_must_conditions() {
        let filter_node = json!({
            "must": [
                {"key": "category", "match": {"value": "shoes"}},
                {"key": "in_stock", "match": {"value": true}},
                {"key": "rating", "match": {"value": 5}}
            ]
        });
        let filter = parse_filter(&filter_node).unwrap();
        assert_eq!(filter.must.len(), 3);
    }

    #[test]
    fn parse_filter_returns_none_without_must() {
        assert!(parse_filter(&json!({})).is_none());
        assert!(parse_filter(&json!({"must": []})).is_none());
    }

    #[test]
    fn parse_filter_skips_malformed_conditions_entirely_when_key_missing() {
        // A condition missing `key` fails to parse; the whole filter parse bails via `?`,
        // so a filter is only ever emitted when every condition in it is well-formed.
        let filter_node = json!({"must": [{"match": {"value": "x"}}]});
        assert!(parse_filter(&filter_node).is_none());
    }

    #[test]
    fn resolve_point_id_prefers_numeric_then_uuid_then_deterministic_then_random() {
        use qdrant_client::qdrant::point_id::PointIdOptions;

        let numeric = resolve_point_id(Some("42".to_string()));
        assert_eq!(numeric.point_id_options, Some(PointIdOptions::Num(42)));

        let uuid_str = "550e8400-e29b-41d4-a716-446655440000";
        let uuid = resolve_point_id(Some(uuid_str.to_string()));
        assert_eq!(uuid.point_id_options, Some(PointIdOptions::Uuid(uuid_str.to_string())));

        let deterministic_a = resolve_point_id(Some("catalog-123".to_string()));
        let deterministic_b = resolve_point_id(Some("catalog-123".to_string()));
        assert_eq!(deterministic_a.point_id_options, deterministic_b.point_id_options);
        assert!(matches!(deterministic_a.point_id_options, Some(PointIdOptions::Uuid(_))));

        let random_a = resolve_point_id(None);
        let random_b = resolve_point_id(None);
        assert_ne!(random_a.point_id_options, random_b.point_id_options);
    }

    #[test]
    fn point_id_to_string_handles_both_variants_and_missing() {
        assert_eq!(point_id_to_string(Some(&PointId::from(7u64))), "7");
        assert_eq!(
            point_id_to_string(Some(&PointId::from(Uuid::nil()))),
            Uuid::nil().to_string()
        );
        assert_eq!(point_id_to_string(None), "");
    }

    #[test]
    fn grpc_codes_that_clear_up_on_their_own_are_transient() {
        for code in [Code::Unavailable, Code::DeadlineExceeded, Code::ResourceExhausted, Code::Aborted, Code::Cancelled, Code::Unknown, Code::Internal] {
            assert!(is_transient_code(code), "{code:?} should be retried");
        }
    }

    #[test]
    fn grpc_codes_that_will_never_succeed_are_permanent() {
        for code in [Code::InvalidArgument, Code::Unauthenticated, Code::PermissionDenied, Code::NotFound, Code::AlreadyExists, Code::FailedPrecondition, Code::Unimplemented, Code::OutOfRange] {
            assert!(!is_transient_code(code), "{code:?} must not be retried");
        }
    }

    #[test]
    fn classify_qdrant_error_keeps_context_and_picks_the_right_kind() {
        let permanent = QdrantError::ResponseError { status: tonic::Status::invalid_argument("Vector dimension error") };
        let e = classify_qdrant_error("Failed to ingest documents", permanent);
        assert!(!e.is_transient());
        assert!(e.to_string().starts_with("Failed to ingest documents: "), "{e}");
        assert!(e.to_string().contains("Vector dimension error"), "{e}");

        let transient = QdrantError::ResponseError { status: tonic::Status::unavailable("connection refused") };
        assert!(classify_qdrant_error("x", transient).is_transient());

        let exhausted = QdrantError::ResourceExhaustedError { status: tonic::Status::resource_exhausted("slow down"), retry_after_seconds: 3 };
        assert!(classify_qdrant_error("x", exhausted).is_transient());

        assert!(classify_qdrant_error("x", QdrantError::Io(std::io::Error::other("reset"))).is_transient());
        assert!(!classify_qdrant_error("x", QdrantError::ConversionError("bad".into())).is_transient());
    }

    #[test]
    fn index_readiness_waits_until_green_and_optimizer_ok() {
        let timeout = Duration::from_secs(60);
        let soon = Duration::from_secs(1);
        assert_eq!(index_readiness(true, true, soon, timeout), Readiness::Ready);
        assert_eq!(index_readiness(true, false, soon, timeout), Readiness::Waiting);
        assert_eq!(index_readiness(false, true, soon, timeout), Readiness::Waiting);
    }

    #[test]
    fn index_readiness_gives_up_only_after_the_timeout() {
        let timeout = Duration::from_secs(60);
        assert_eq!(index_readiness(false, false, Duration::from_secs(60), timeout), Readiness::Waiting);
        assert_eq!(index_readiness(false, false, Duration::from_secs(61), timeout), Readiness::TimedOut);
        // Being ready always wins, even past the deadline.
        assert_eq!(index_readiness(true, true, Duration::from_secs(999), timeout), Readiness::Ready);
    }

    #[test]
    fn missing_vector_fields_are_counted_not_silently_dropped() {
        let with = Document::new(HashMap::from([("id".to_string(), json!(1)), ("embedding".to_string(), json!([1.0, 2.0]))]));
        let without = Document::new(HashMap::from([("id".to_string(), json!(2))]));
        let (points, skipped) = build_points(&[with, without], "embedding", Some("id"));
        assert_eq!(points.len(), 1);
        assert_eq!(skipped, 1);
    }

    /// A throwaway self-signed CA certificate, used only to check PEM parsing (expiry is not
    /// examined when loading).
    const TEST_CA_PEM: &str = r#"-----BEGIN CERTIFICATE-----
MIIC8jCCAdqgAwIBAgIUaGRvI8xN4YF7QiszuDO6wV0Iu1kwDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwOamluZ3JhLXRlc3QtY2EwHhcNMjYxMTE3MTM1MDI2WhcN
MjYxMTE5MTM1MDI2WjAZMRcwFQYDVQQDDA5qaW5ncmEtdGVzdC1jYTCCASIwDQYJ
KoZIhvcNAQEBBQADggEPADCCAQoCggEBAL1dtr5wD0A+Eoa2YSEantFQ1X7O9nHH
GPEcKZQnafXwpJWARS2ZD2AE5neEWAwcrzFbxy6d7VLE4jER0VvysdLtWUAdctB1
H4BiAiR4f02hjQD2gzsiiNBZ9tWorbMTy+HTov2RGR5jfkycBp7qoeq6X68X3PNl
Lrzfdv8YpOR70Hutw32UAwegV/fzmqqd4Zy5SPTyZKn+JgajUBUSWKerx3oWWeOe
n+Bd3kzRvAa4IwSxwqHj6avbDMlkytUI4bokuxxzzO6+dowUVSn+Grv1BKIqZlKJ
4gulfGUj+CjePKzifUMM7R18B63oOhlFU9AAkQeSh13c7CXfdD7758kCAwEAAaMy
MDAwHQYDVR0OBBYEFKu0SmhpS5QIqKpDBlc67drUZ/7lMA8GA1UdEwEB/wQFMAMB
Af8wDQYJKoZIhvcNAQELBQADggEBABxDTbfnnKliSmAwnn6BxrW2ALVoBQKerNop
6QIVG9Z6BToNnpbY7t/K7DZ9LWdY/obZXMHC9XKtdHPkMZ4y4HoTcdgquLimKhvT
Th5WEEZDLbtCs285ZpACqLQBmoGVmQiISfVqo9qTTpJ/8wNbA5FhKxpg2d7yqciy
u0Ro1cyh2qpidgZ6deWyahgMJyi8i91cy5PxHjtt9JvqT6LrZ+/Zf+mmNaVOi9IW
OcVgREOhvwjBlZX22pVyHb9cXH7BX52zF3Ex8NVvX5vtT4SzAklquHYKPt/cJFVZ
6dKnmisgywh7tQn2KpYhtWsibSXxYm2C1KpnUFb6wV7W/ejXd68=
-----END CERTIFICATE-----
"#;

    #[test]
    fn pem_bundle_loading_reads_one_or_many_certificates() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one.pem");
        std::fs::write(&one, TEST_CA_PEM).unwrap();
        assert_eq!(load_pem_bundle(&one).unwrap().len(), 1);

        let two = dir.path().join("two.pem");
        std::fs::write(&two, format!("{TEST_CA_PEM}{TEST_CA_PEM}")).unwrap();
        assert_eq!(load_pem_bundle(&two).unwrap().len(), 2);
    }

    #[test]
    fn pem_bundle_loading_rejects_files_without_certificates_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.pem");
        std::fs::write(&empty, "nothing to see here").unwrap();
        let err = load_pem_bundle(&empty).unwrap_err().to_string();
        assert!(err.contains("no certificates"), "{err}");

        let err = load_pem_bundle(&dir.path().join("missing.pem")).unwrap_err().to_string();
        assert!(err.contains("missing.pem"), "{err}");
    }

    #[test]
    fn blank_or_unset_ssl_cert_file_adds_no_extra_roots() {
        assert!(extra_root_certificates_from("https://h:6333", None).unwrap().is_empty());
        assert!(extra_root_certificates_from("https://h:6333", Some("  ".to_string())).unwrap().is_empty());
    }

    #[test]
    fn a_bad_ssl_cert_file_only_matters_for_https() {
        // A stale SSL_CERT_FILE (common in CI images) must not break plain-http connections.
        let bogus = Some("/no/such/ca.pem".to_string());
        assert!(extra_root_certificates_from("http://qdrant:6333", bogus.clone()).unwrap().is_empty());
        assert!(extra_root_certificates_from("https://qdrant:6333", bogus).is_err());
    }

    #[test]
    fn transient_poll_errors_are_tolerated_until_the_deadline() {
        let timeout = Duration::from_secs(60);
        assert_eq!(poll_error_action(true, Duration::from_secs(10), timeout), PollErrorAction::Retry);
        assert_eq!(poll_error_action(true, Duration::from_secs(61), timeout), PollErrorAction::Fail);
        assert_eq!(poll_error_action(false, Duration::from_secs(1), timeout), PollErrorAction::Fail);
    }

    #[test]
    fn engine_name_and_short_name() {
        let engine = QdrantEngine::new(HashMap::new());
        assert_eq!(engine.engine_name(), "qdrant");
        assert_eq!(engine.short_name(), "qd");
    }
}
