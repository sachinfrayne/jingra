//! Checks every variant in `benchmarks/quantization/experiment.yaml` against a real Qdrant
//! container of the version that file pins: each collection must be accepted, take data, and
//! answer searches with the quantization settings the experiment sweeps (`rescore` on and off,
//! `oversampling`, and `ignore`). A misspelt option in the YAML fails here, not halfway through
//! someone's experiment.
//!
//! Requires Docker (or podman with `DOCKER_HOST` pointed at its API socket).

use jingra::engine::qdrant::QdrantEngine;
use jingra::engine::BenchmarkEngine;
use jingra::model::{Document, QueryParams};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers::runners::AsyncRunner;
use testcontainers::GenericImage;

const DIMS: usize = 64;
const POINTS: u64 = 40;

fn experiment() -> serde_yaml::Value {
    serde_yaml::from_str(include_str!("../benchmarks/quantization/experiment.yaml")).expect("experiment.yaml parses")
}

fn write_template(subdir: &str, name: &str, contents: &Value) {
    let dir = std::path::Path::new("jingra-config").join(subdir);
    std::fs::create_dir_all(&dir).expect("create jingra-config dir");
    std::fs::write(dir.join(format!("{name}.json")), serde_json::to_string_pretty(contents).unwrap()).unwrap();
}

/// Deterministic, non-degenerate vectors (no randomness, so failures reproduce).
fn vector(i: u64) -> Vec<f64> {
    (0..DIMS).map(|d| (((i + 1) * (d as u64 + 3)) % 17) as f64 - 8.0).collect()
}

#[tokio::test]
async fn every_experiment_variant_is_accepted_and_searchable() {
    let experiment = experiment();
    let version = experiment["qdrant_version"].as_str().expect("qdrant_version").to_string();
    let variants = experiment["variants"].as_sequence().expect("variants").clone();
    assert!(!variants.is_empty());

    let container = GenericImage::new("qdrant/qdrant".to_string(), format!("v{version}"))
        .with_exposed_port(6333.tcp())
        .with_exposed_port(6334.tcp())
        .with_wait_for(WaitFor::message_on_stdout("Qdrant HTTP listening on 6333"))
        .with_wait_for(WaitFor::message_on_stdout("Qdrant gRPC listening on 6334"))
        .start()
        .await
        .expect("qdrant container starts");
    let grpc_port = container.get_host_port_ipv4(6334).await.unwrap();
    let rest_port = container.get_host_port_ipv4(6333).await.unwrap();

    let engine = QdrantEngine::new(HashMap::from([
        ("url".to_string(), json!(format!("http://127.0.0.1:{grpc_port}"))),
        ("rest_url".to_string(), json!(format!("http://127.0.0.1:{rest_port}"))),
        ("vector_field".to_string(), json!("vector")),
    ]))
    .with_poll_interval_ms(200);
    engine.connect().await.expect("connect");
    assert_eq!(engine.version().await.unwrap(), version, "the container runs the pinned version");

    let query_name = "quantization-variants-it-query";
    write_template(
        "queries",
        query_name,
        &json!({"template": {
            "vector": "{{query_vector}}",
            "limit": "{{size}}",
            "params": {"hnsw_ef": "{{hnsw_ef}}", "quantization": {
                "rescore": "{{rescore}}", "oversampling": "{{oversampling}}", "ignore": "{{ignore}}"}}
        }}),
    );

    let docs: Vec<Document> = (0..POINTS)
        .map(|i| Document::new(HashMap::from([("id".to_string(), json!(i)), ("vector".to_string(), json!(vector(i)))])))
        .collect();

    for variant in &variants {
        let name = variant["name"].as_str().expect("variant name").to_string();
        let index = format!("qv-it-{}", name.replace('.', "-"));
        let schema_name = format!("quantization-variants-it-{name}");

        let mut vectors = json!({"size": DIMS, "distance": "cosine"});
        if let Some(datatype) = variant.get("datatype").and_then(|d| d.as_str()) {
            vectors["datatype"] = json!(datatype);
        }
        let mut template = json!({"vectors": vectors, "optimizers_config": {"indexing_threshold": 1}});
        if let Some(q) = variant.get("quantization") {
            template["quantization_config"] = serde_json::to_value(q).unwrap();
        }
        write_template("schemas", &schema_name, &json!({"template": template}));

        engine
            .create_index(&index, &schema_name)
            .await
            .unwrap_or_else(|e| panic!("variant {name}: Qdrant rejected the collection settings: {e}"));
        let ingested = engine.ingest(&docs, &index, Some("id")).await.unwrap_or_else(|e| panic!("variant {name}: ingest: {e}"));
        assert_eq!(ingested as u64, POINTS, "variant {name}");
        engine
            .await_index_ready(&index, Duration::from_secs(120))
            .await
            .unwrap_or_else(|e| panic!("variant {name}: index never became ready: {e}"));

        let mut sweeps = vec![HashMap::<&str, Value>::new()];
        if variant.get("quantization").is_some() {
            sweeps = vec![
                HashMap::from([("rescore", json!(true)), ("oversampling", json!(2.0))]),
                HashMap::from([("rescore", json!(false))]),
                HashMap::from([("ignore", json!(true))]),
            ];
        }
        for sweep in sweeps {
            let mut params = QueryParams::default();
            params.put("query_vector", json!(vector(5)));
            params.put("size", 5);
            params.put("hnsw_ef", 32);
            for (k, v) in &sweep {
                params.put(*k, v.clone());
            }
            let response = engine
                .query(&index, query_name, &params)
                .await
                .unwrap_or_else(|e| panic!("variant {name}, settings {sweep:?}: search failed: {e}"));
            assert_eq!(response.document_ids.len(), 5, "variant {name}, settings {sweep:?}");
        }

        engine.delete_index(&index).await.unwrap();
    }
}
