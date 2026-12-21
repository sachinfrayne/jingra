//! End-to-end tests against a real Qdrant. Run with `make integration`, which starts a
//! throwaway container and sets QDRANT_URL and QDRANT_GRPC_URL. Without QDRANT_URL, every test
//! here is skipped.

use std::path::Path;
use std::process::{Command, Output};

fn qdrant_url() -> Option<String> {
    std::env::var("QDRANT_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
}

fn jingra(dir: &Path, args: &[&str]) -> Output {
    let out = Command::new(env!("CARGO_BIN_EXE_jingra"))
        .args(args)
        .current_dir(dir)
        .env("RUST_LOG", "info")
        .output()
        .expect("run jingra");
    eprintln!(
        "jingra {}: {}\n{}",
        args.join(" "),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

/// Writes a small clustered dataset: `n` points of `dim` dimensions, ids as strings, and
/// `q` queries whose truth is exact cosine search done here.
fn write_dataset(dir: &Path, n: usize, q: usize, dim: usize) {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    let unit = |v: Vec<f64>| {
        let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
        v.into_iter().map(|x| x / norm).collect::<Vec<f64>>()
    };
    let centers: Vec<Vec<f64>> = (0..8).map(|_| (0..dim).map(|_| next()).collect()).collect();
    let mut sample = |i: usize| -> Vec<f64> {
        let c = &centers[i % centers.len()];
        unit(c.iter().map(|x| x + 0.5 * next()).collect())
    };
    let points: Vec<Vec<f64>> = (0..n).map(&mut sample).collect();
    let queries: Vec<Vec<f64>> = (0..q).map(|i| sample(i * 7 + 3)).collect();

    let mut corpus = String::new();
    for (i, p) in points.iter().enumerate() {
        corpus.push_str(&serde_json::json!({ "id": format!("doc-{i}"), "v": p }).to_string());
        corpus.push('\n');
    }
    std::fs::write(dir.join("corpus.jsonl"), corpus).unwrap();

    let mut qs = String::new();
    for (i, v) in queries.iter().enumerate() {
        let mut scored: Vec<(f64, usize)> = points
            .iter()
            .enumerate()
            .map(|(j, p)| (p.iter().zip(v).map(|(a, b)| a * b).sum::<f64>(), j))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let truth: Vec<String> = scored
            .iter()
            .take(10)
            .map(|(_, j)| format!("doc-{j}"))
            .collect();
        qs.push_str(&serde_json::json!({ "id": i, "v": v, "truth": truth }).to_string());
        qs.push('\n');
    }
    std::fs::write(dir.join("queries.jsonl"), qs).unwrap();
}

fn experiment(dir: &Path, name: &str, extra: &str) {
    let text = format!(
        "name: {name}\n\
         qdrant: {{ collection_prefix: jingra-it }}\n\
         distance: cosine\n\
         top_k: [1, 10]\n\
         corpus:  {{ path: corpus.jsonl, id: id, vector: v }}\n\
         queries: {{ path: queries.jsonl, id: id, vector: v, truth: truth }}\n\
         builds:\n\
         \x20 - {{ name: plain, collection: {{ optimizers_config: {{ indexing_threshold: 1 }} }} }}\n\
         \x20 - {{ name: sq, group: quantized, quantization: {{ scalar: {{ type: int8, always_ram: true }} }}, collection: {{ optimizers_config: {{ indexing_threshold: 1 }} }} }}\n\
         sweep: {{ hnsw_ef: [16, 128], oversampling: [2.0], rescore: [true, false], exact: [false, true] }}\n\
         ingest: {{ clients: 2, batch: 200, wait_indexed: 5m }}\n\
         measure: {{ workers: 2, warmup: 1, rounds: 2, keep_per_query: true }}\n\
         results: file://./results\n\
         report: {{ out: ./report, target_recall: 0.9 }}\n\
         {extra}"
    );
    std::fs::write(dir.join("experiment.yaml"), text).unwrap();
}

fn read_csv(path: &Path) -> Vec<std::collections::HashMap<String, String>> {
    let mut reader = csv::Reader::from_path(path).unwrap();
    let headers = reader.headers().unwrap().clone();
    reader
        .records()
        .map(|r| {
            let r = r.unwrap();
            headers
                .iter()
                .map(String::from)
                .zip(r.iter().map(String::from))
                .collect()
        })
        .collect()
}

#[test]
fn run_and_report_end_to_end() {
    let Some(_) = qdrant_url() else {
        eprintln!("QDRANT_URL not set: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write_dataset(dir.path(), 3000, 40, 32);
    experiment(dir.path(), "e2e", "");

    assert!(
        jingra(dir.path(), &["run", "experiment.yaml"])
            .status
            .success()
    );
    assert!(
        jingra(dir.path(), &["report", "experiment.yaml"])
            .status
            .success()
    );

    let rows = read_csv(&dir.path().join("report/results.csv"));
    // plain: 2 top_k x (2 hnsw_ef + exact) = 6; sq: 2 top_k x (2 hnsw_ef x 2 rescore + exact x 2 rescore) = 12
    assert_eq!(
        rows.iter().filter(|r| r["build"] == "plain").count(),
        6,
        "{rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|r| r["build"] == "sq").count(),
        12,
        "{rows:?}"
    );
    for r in &rows {
        assert_eq!(r["points"], "3000");
        assert_eq!(r["queries"], "40");
        let qps: f64 = r["qps"].parse().unwrap();
        assert!(qps > 0.0, "{r:?}");
        // Exact search on full-precision vectors must reproduce the truth computed here.
        if r["build"] == "plain" && r["label"].contains("exact") {
            let recall: f64 = r["recall"].parse().unwrap();
            assert!(recall > 0.999, "exact search recall {recall}: {r:?}");
        }
    }
    for f in [
        "summary.md",
        "recall_vs_qps.svg",
        "recall_vs_p99.svg",
        "quantized/recall_vs_qps.svg",
    ] {
        assert!(dir.path().join("report").join(f).exists(), "missing {f}");
    }
    let per_query = walk(&dir.path().join("results"))
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with(".queries.jsonl"))
        .count();
    assert_eq!(per_query, 18);

    // Measuring again adds records; the report keeps the newest per build and setting.
    assert!(
        jingra(
            dir.path(),
            &["measure", "experiment.yaml", "--build", "plain"]
        )
        .status
        .success()
    );
    let out = jingra(dir.path(), &["report", "experiment.yaml"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("6 older result(s) replaced"));
    assert_eq!(read_csv(&dir.path().join("report/results.csv")).len(), 18);
}

#[test]
fn replace_false_refuses_existing_collection() {
    let Some(_) = qdrant_url() else {
        eprintln!("QDRANT_URL not set: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write_dataset(dir.path(), 300, 5, 8);
    experiment(dir.path(), "keep", "");
    assert!(
        jingra(
            dir.path(),
            &["ingest", "experiment.yaml", "--build", "plain"]
        )
        .status
        .success()
    );

    experiment(dir.path(), "keep", "");
    let text = std::fs::read_to_string(dir.path().join("experiment.yaml"))
        .unwrap()
        .replace("wait_indexed: 5m }", "wait_indexed: 5m, replace: false }");
    std::fs::write(dir.path().join("experiment.yaml"), text).unwrap();
    let out = jingra(
        dir.path(),
        &["ingest", "experiment.yaml", "--build", "plain"],
    );
    assert_eq!(out.status.code(), Some(1));
    // The existing collection is still there and still measurable.
    assert!(
        jingra(
            dir.path(),
            &["measure", "experiment.yaml", "--build", "plain"]
        )
        .status
        .success()
    );
}

#[test]
fn measure_without_ingest_fails_clearly() {
    let Some(_) = qdrant_url() else {
        eprintln!("QDRANT_URL not set: skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    write_dataset(dir.path(), 50, 2, 4);
    experiment(dir.path(), "never-ingested", "");
    let out = jingra(
        dir.path(),
        &["measure", "experiment.yaml", "--build", "plain"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}
