//! Records (SPEC.md section 6): appending to and reading from any object_store location.

use std::collections::HashMap;
use std::sync::Arc;

use futures::TryStreamExt;
use object_store::local::LocalFileSystem;
use object_store::path::Path as ObjectPath;
use object_store::{
    ObjectStore, ObjectStoreExt, ObjectStoreScheme, PutMode, PutOptions, PutPayload,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One build × setting result. Field order is the JSONL key order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub run: String,
    pub build: String,
    pub group: Option<String>,
    pub label: String,
    pub params: serde_json::Map<String, Value>,
    pub top_k: u64,
    pub points: u64,
    pub queries: u64,
    pub rounds: u32,
    pub workers: u32,
    pub recall: f64,
    pub precision: f64,
    pub f1: f64,
    pub mrr: f64,
    pub qps: f64,
    pub qps_latency_model: f64,
    pub client_ms_mean: f64,
    pub client_ms_p50: f64,
    pub client_ms_p90: f64,
    pub client_ms_p95: f64,
    pub client_ms_p99: f64,
    pub server_ms_mean: Option<f64>,
    pub server_ms_p50: Option<f64>,
    pub server_ms_p90: Option<f64>,
    pub server_ms_p95: Option<f64>,
    pub server_ms_p99: Option<f64>,
    pub qdrant_version: Option<String>,
    pub jingra_version: String,
    /// RFC 3339, UTC.
    pub measured_at: String,
}

/// One line of the optional per-query file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryLine {
    pub label: String,
    pub pass: u32,
    pub query_id: String,
    pub ids: Vec<String>,
    pub client_ms: f64,
    pub server_ms: Option<f64>,
}

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error("results location {uri}: {message}")]
    Location { uri: String, message: String },
    #[error("results store: {0}")]
    Store(String),
    #[error("{path}: line {line}: {message}")]
    Parse {
        path: String,
        line: usize,
        message: String,
    },
}

/// Records read back for a report, newest per (build, label) kept.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub records: Vec<Record>,
    /// How many older duplicates were dropped.
    pub superseded: usize,
}

/// A results location: `file://` (absolute, or relative like `file://./results`, resolved
/// against `base_dir`), `s3://`, `gs://`, `az://`.
pub struct Ledger {
    store: Arc<dyn ObjectStore>,
    /// Prefix inside the store (bucket path part); empty for local folders.
    prefix: ObjectPath,
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ledger")
            .field("store", &self.store.to_string())
            .field("prefix", &self.prefix.as_ref())
            .finish()
    }
}

impl Ledger {
    pub fn open(uri: &str, base_dir: &std::path::Path) -> Result<Ledger, LedgerError> {
        let location = |message: String| LedgerError::Location {
            uri: uri.to_string(),
            message,
        };
        if let Some(rest) = uri.strip_prefix("file://") {
            if rest.is_empty() {
                return Err(location("empty path".into()));
            }
            let path = std::path::Path::new(rest);
            let dir = if path.is_absolute() {
                path.to_path_buf()
            } else {
                base_dir.join(path)
            };
            std::fs::create_dir_all(&dir)
                .map_err(|e| location(format!("cannot create {}: {e}", dir.display())))?;
            let store =
                LocalFileSystem::new_with_prefix(&dir).map_err(|e| location(e.to_string()))?;
            return Ok(Ledger {
                store: Arc::new(store),
                prefix: ObjectPath::default(),
            });
        }
        let url = url::Url::parse(uri).map_err(|e| location(e.to_string()))?;
        let (scheme, path) = ObjectStoreScheme::parse(&url).map_err(|e| location(e.to_string()))?;
        let store: Arc<dyn ObjectStore> = match scheme {
            ObjectStoreScheme::AmazonS3 => Arc::new(
                object_store::aws::AmazonS3Builder::from_env()
                    .with_url(uri)
                    .build()
                    .map_err(|e| location(e.to_string()))?,
            ),
            ObjectStoreScheme::GoogleCloudStorage => Arc::new(
                object_store::gcp::GoogleCloudStorageBuilder::from_env()
                    .with_url(uri)
                    .build()
                    .map_err(|e| location(e.to_string()))?,
            ),
            ObjectStoreScheme::MicrosoftAzure => Arc::new(
                object_store::azure::MicrosoftAzureBuilder::from_env()
                    .with_url(uri)
                    .build()
                    .map_err(|e| location(e.to_string()))?,
            ),
            _ => {
                return Err(location(
                    "unsupported scheme; use file://, s3://, gs:// or az://".into(),
                ));
            }
        };
        Ok(Ledger {
            store,
            prefix: path,
        })
    }

    /// Writes `record` as a new object `<run>/<build>/<timestamp>-<random>.jsonl` (never
    /// overwriting), and `per_query` lines, if any, next to it with suffix `.queries.jsonl`.
    /// Returns the object path written.
    pub async fn append(
        &self,
        record: &Record,
        per_query: Option<&[QueryLine]>,
    ) -> Result<String, LedgerError> {
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.6fZ");
        let random: u32 = rand::random();
        let stem = format!("{stamp}-{random:08x}");
        let dir = [segment(&record.run), segment(&record.build)];

        let mut body =
            serde_json::to_string(record).map_err(|e| LedgerError::Store(e.to_string()))?;
        body.push('\n');
        let path = self.path(&dir, &format!("{stem}.jsonl"));
        self.create(&path, body).await?;

        if let Some(lines) = per_query.filter(|l| !l.is_empty()) {
            let mut body = String::new();
            for line in lines {
                body.push_str(
                    &serde_json::to_string(line).map_err(|e| LedgerError::Store(e.to_string()))?,
                );
                body.push('\n');
            }
            let qpath = self.path(&dir, &format!("{stem}.queries.jsonl"));
            self.create(&qpath, body).await?;
        }
        Ok(path.to_string())
    }

    /// Reads every record for `run` (only `builds` if not empty), skipping `.queries.jsonl`,
    /// and keeps the newest (by `measured_at`, then object path) per (build, label).
    pub async fn load(&self, run: &str, builds: &[String]) -> Result<Loaded, LedgerError> {
        let run = segment(run);
        let prefixes: Vec<ObjectPath> = if builds.is_empty() {
            vec![self.dir(&[run])]
        } else {
            let mut b: Vec<String> = builds.iter().map(|b| segment(b)).collect();
            b.sort();
            b.dedup();
            b.into_iter().map(|b| self.dir(&[run.clone(), b])).collect()
        };

        let mut paths = Vec::new();
        for prefix in &prefixes {
            let metas: Vec<_> = self
                .store
                .list(Some(prefix))
                .try_collect()
                .await
                .map_err(|e| LedgerError::Store(e.to_string()))?;
            paths.extend(metas.into_iter().map(|m| m.location).filter(|p| {
                p.as_ref().ends_with(".jsonl") && !p.as_ref().ends_with(".queries.jsonl")
            }));
        }
        paths.sort();

        let mut newest: HashMap<(String, String), (Record, String)> = HashMap::new();
        let mut total = 0usize;
        for path in paths {
            let bytes = self
                .store
                .get(&path)
                .await
                .map_err(|e| LedgerError::Store(e.to_string()))?
                .bytes()
                .await
                .map_err(|e| LedgerError::Store(e.to_string()))?;
            let name = path.to_string();
            let text = std::str::from_utf8(&bytes).map_err(|e| LedgerError::Parse {
                path: name.clone(),
                line: 0,
                message: e.to_string(),
            })?;
            for (i, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let record: Record =
                    serde_json::from_str(line).map_err(|e| LedgerError::Parse {
                        path: name.clone(),
                        line: i + 1,
                        message: e.to_string(),
                    })?;
                total += 1;
                let key = (record.build.clone(), record.label.clone());
                match newest.get(&key) {
                    Some((old, old_path)) if !is_newer(&record, &name, old, old_path) => {}
                    _ => {
                        newest.insert(key, (record, name.clone()));
                    }
                }
            }
        }

        let mut records: Vec<Record> = newest.into_values().map(|(r, _)| r).collect();
        records.sort_by(|a, b| (&a.build, &a.label).cmp(&(&b.build, &b.label)));
        let superseded = total - records.len();
        Ok(Loaded {
            records,
            superseded,
        })
    }

    fn dir(&self, parts: &[String]) -> ObjectPath {
        let mut path = self.prefix.clone();
        for part in parts {
            path = path.join(part.as_str());
        }
        path
    }

    fn path(&self, dir: &[String], file: &str) -> ObjectPath {
        self.dir(dir).join(file)
    }

    async fn create(&self, path: &ObjectPath, body: String) -> Result<(), LedgerError> {
        let opts = PutOptions {
            mode: PutMode::Create,
            ..Default::default()
        };
        self.store
            .put_opts(path, PutPayload::from(body), opts)
            .await
            .map_err(|e| LedgerError::Store(format!("{path}: {e}")))?;
        Ok(())
    }
}

/// Makes a run or build name safe as one object path segment.
fn segment(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.=+,@".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s == "." || s == ".." {
        "_".repeat(s.len().max(1))
    } else {
        s
    }
}

/// True if `a` (stored at `a_path`) should replace `b` (stored at `b_path`).
fn is_newer(a: &Record, a_path: &str, b: &Record, b_path: &str) -> bool {
    let by_time = match (
        chrono::DateTime::parse_from_rfc3339(&a.measured_at),
        chrono::DateTime::parse_from_rfc3339(&b.measured_at),
    ) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        _ => a.measured_at.cmp(&b.measured_at),
    };
    by_time.then_with(|| a_path.cmp(b_path)).is_gt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(build: &str, label: &str, measured_at: &str, recall: f64) -> Record {
        let mut params = serde_json::Map::new();
        params.insert("ef".into(), Value::from(64));
        Record {
            run: "demo".into(),
            build: build.into(),
            group: None,
            label: label.into(),
            params,
            top_k: 10,
            points: 1000,
            queries: 100,
            rounds: 1,
            workers: 1,
            recall,
            precision: recall,
            f1: recall,
            mrr: 1.0,
            qps: 500.0,
            qps_latency_model: 400.0,
            client_ms_mean: 2.5,
            client_ms_p50: 2.0,
            client_ms_p90: 3.0,
            client_ms_p95: 3.5,
            client_ms_p99: 4.0,
            server_ms_mean: None,
            server_ms_p50: None,
            server_ms_p90: None,
            server_ms_p95: None,
            server_ms_p99: None,
            qdrant_version: Some("1.15.0".into()),
            jingra_version: "1.0.0".into(),
            measured_at: measured_at.into(),
        }
    }

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.push(p)
            }
        }
    }

    #[tokio::test]
    async fn relative_uri_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./results", tmp.path()).unwrap();
        assert!(tmp.path().join("results").is_dir());
        let r = record("hnsw-16", "ef=64", "2026-01-01T00:00:00Z", 0.9);
        let path = ledger.append(&r, None).await.unwrap();
        assert!(path.starts_with("demo/hnsw-16/"), "{path}");
        assert!(path.ends_with(".jsonl"));
        // <timestamp>-<8 hex>.jsonl
        let file = path.rsplit('/').next().unwrap().trim_end_matches(".jsonl");
        let (stamp, random) = file.rsplit_once('-').unwrap();
        assert_eq!(random.len(), 8);
        assert!(random.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(
            chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S%.6fZ").is_ok(),
            "{stamp}"
        );
        assert_eq!(stamp.len(), "20260101T000000.000000Z".len());

        let text = std::fs::read_to_string(tmp.path().join("results").join(&path)).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().count(), 1);
        assert!(
            text.starts_with("{\"run\":\"demo\",\"build\":\"hnsw-16\",\"group\":null,\"label\"")
        );
        assert!(
            text.trim_end()
                .ends_with("\"measured_at\":\"2026-01-01T00:00:00Z\"}")
        );

        let loaded = ledger.load("demo", &[]).await.unwrap();
        assert_eq!(
            loaded,
            Loaded {
                records: vec![r],
                superseded: 0
            }
        );
    }

    #[tokio::test]
    async fn bare_relative_and_absolute_uris() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://out/nested", tmp.path()).unwrap();
        assert!(tmp.path().join("out/nested").is_dir());
        ledger
            .append(&record("b", "l", "2026-01-01T00:00:00Z", 0.5), None)
            .await
            .unwrap();

        let abs = tempfile::tempdir().unwrap();
        let dir = abs.path().join("abs-results");
        let uri = format!("file://{}", dir.display());
        let elsewhere = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(&uri, elsewhere.path()).unwrap();
        assert!(dir.is_dir());
        ledger
            .append(&record("b", "l", "2026-01-01T00:00:00Z", 0.5), None)
            .await
            .unwrap();
        let mut files = Vec::new();
        walk(&dir, &mut files);
        assert_eq!(files.len(), 1);
        assert_eq!(ledger.load("demo", &[]).await.unwrap().records.len(), 1);
    }

    #[tokio::test]
    async fn newest_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        let old = record("b1", "ef=64", "2026-01-01T00:00:00Z", 0.5);
        let new = record("b1", "ef=64", "2026-01-02T00:00:00+00:00", 0.9);
        // Written newest first, so object path order alone would pick the wrong one.
        ledger.append(&new, None).await.unwrap();
        ledger.append(&old, None).await.unwrap();
        let other = record("b1", "ef=128", "2025-01-01T00:00:00Z", 0.7);
        ledger.append(&other, None).await.unwrap();
        let loaded = ledger.load("demo", &[]).await.unwrap();
        assert_eq!(loaded.superseded, 1);
        assert_eq!(loaded.records, vec![other, new]);
    }

    #[tokio::test]
    async fn same_time_tie_goes_to_later_path() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        let a = record("b", "l", "2026-01-01T00:00:00Z", 0.1);
        let b = record("b", "l", "2026-01-01T00:00:00Z", 0.2);
        ledger.append(&a, None).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        ledger.append(&b, None).await.unwrap();
        let loaded = ledger.load("demo", &[]).await.unwrap();
        assert_eq!(loaded.superseded, 1);
        assert_eq!(loaded.records, vec![b]);
    }

    #[tokio::test]
    async fn per_query_file_written_and_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        let lines = vec![
            QueryLine {
                label: "l".into(),
                pass: 0,
                query_id: "q1".into(),
                ids: vec!["1".into(), "2".into()],
                client_ms: 1.5,
                server_ms: Some(0.5),
            },
            QueryLine {
                label: "l".into(),
                pass: 1,
                query_id: "q1".into(),
                ids: vec![],
                client_ms: 2.0,
                server_ms: None,
            },
        ];
        let r = record("b", "l", "2026-01-01T00:00:00Z", 0.5);
        let path = ledger.append(&r, Some(&lines)).await.unwrap();
        let qpath = tmp
            .path()
            .join("r")
            .join(path.replace(".jsonl", ".queries.jsonl"));
        let text = std::fs::read_to_string(&qpath).unwrap();
        let back: Vec<QueryLine> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back, lines);
        assert!(text.ends_with('\n'));

        // Empty per-query list writes no second file.
        ledger
            .append(&record("b", "m", "2026-01-01T00:00:00Z", 0.5), Some(&[]))
            .await
            .unwrap();
        let mut files = Vec::new();
        walk(&tmp.path().join("r"), &mut files);
        assert_eq!(files.len(), 3);

        let loaded = ledger.load("demo", &[]).await.unwrap();
        assert_eq!(loaded.records.len(), 2);
        assert_eq!(loaded.superseded, 0);
    }

    #[tokio::test]
    async fn builds_filter_and_sort() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        for (b, l) in [("zeta", "b"), ("alpha", "z"), ("alpha", "a"), ("mid", "x")] {
            ledger
                .append(&record(b, l, "2026-01-01T00:00:00Z", 0.5), None)
                .await
                .unwrap();
        }
        let all = ledger.load("demo", &[]).await.unwrap();
        let keys: Vec<_> = all
            .records
            .iter()
            .map(|r| (r.build.as_str(), r.label.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![("alpha", "a"), ("alpha", "z"), ("mid", "x"), ("zeta", "b")]
        );

        let some = ledger
            .load("demo", &["zeta".into(), "alpha".into(), "missing".into()])
            .await
            .unwrap();
        let keys: Vec<_> = some
            .records
            .iter()
            .map(|r| (r.build.as_str(), r.label.as_str()))
            .collect();
        assert_eq!(keys, vec![("alpha", "a"), ("alpha", "z"), ("zeta", "b")]);

        assert!(
            ledger
                .load("other-run", &[])
                .await
                .unwrap()
                .records
                .is_empty()
        );
    }

    #[tokio::test]
    async fn unsafe_names_become_safe_segments() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        let mut r = record("m/16 ef#64", "l", "2026-01-01T00:00:00Z", 0.5);
        r.run = "my run/1".into();
        let path = ledger.append(&r, None).await.unwrap();
        assert!(path.starts_with("my_run_1/m_16_ef_64/"), "{path}");
        let loaded = ledger
            .load("my run/1", &["m/16 ef#64".into()])
            .await
            .unwrap();
        assert_eq!(loaded.records, vec![r]);
        assert_eq!(segment(".."), "__");
        assert_eq!(segment(""), "_");
        assert_eq!(segment("ok-1.2_x"), "ok-1.2_x");
    }

    #[tokio::test]
    async fn corrupted_line_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("file://./r", tmp.path()).unwrap();
        let path = ledger
            .append(&record("b", "l", "2026-01-01T00:00:00Z", 0.5), None)
            .await
            .unwrap();
        let file = tmp.path().join("r").join(&path);
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("\n{not json\n");
        std::fs::write(&file, text).unwrap();
        match ledger.load("demo", &[]).await {
            Err(LedgerError::Parse { path: p, line, .. }) => {
                assert_eq!(p, path);
                assert_eq!(line, 3);
            }
            other => panic!("expected parse error, got {other:?}"),
        }
    }

    #[test]
    fn bad_locations() {
        let tmp = tempfile::tempdir().unwrap();
        for uri in [
            "ftp://host/x",
            "http://example.com/x",
            "results",
            "file://",
            "memory:///x",
        ] {
            assert!(
                matches!(
                    Ledger::open(uri, tmp.path()),
                    Err(LedgerError::Location { .. })
                ),
                "{uri}"
            );
        }
    }

    #[test]
    fn cloud_prefix_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = Ledger::open("s3://bucket/some/prefix", tmp.path()).unwrap();
        assert_eq!(ledger.prefix.as_ref(), "some/prefix");
        assert_eq!(
            ledger.path(&["run".into(), "b".into()], "x.jsonl").as_ref(),
            "some/prefix/run/b/x.jsonl"
        );
        let ledger = Ledger::open("gs://bucket", tmp.path()).unwrap();
        assert_eq!(ledger.prefix.as_ref(), "");
    }

    #[test]
    fn newer_falls_back_to_string_compare() {
        let a = record("b", "l", "zzz", 0.0);
        let b = record("b", "l", "aaa", 0.0);
        assert!(is_newer(&a, "1", &b, "2"));
        let c = record("b", "l", "2026-01-01T01:00:00+01:00", 0.0);
        let d = record("b", "l", "2026-01-01T00:00:00Z", 0.0);
        // Same instant: the path decides.
        assert!(!is_newer(&c, "a", &d, "b"));
        assert!(is_newer(&c, "b", &d, "a"));
    }
}
