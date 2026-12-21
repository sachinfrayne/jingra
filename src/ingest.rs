//! `ingest` (SPEC.md section 4.1): create one build's collection and upload the corpus.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use rand::Rng;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;

use crate::experiment::{Build, Experiment};
use crate::qdrant::{Point, Qdrant, QdrantError};
use crate::source::{self, CorpusInfo, Row};

#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub collection: String,
    pub points: u64,
    pub upload: Duration,
    pub indexing: Duration,
}

/// Steps 2 to 7 of SPEC 4.1 for one build. `files` and `info` come from
/// `source::resolve` and `source::inspect_corpus`, done by the caller before this (step 1).
pub async fn ingest(
    exp: &Experiment,
    build: &Build,
    qdrant: &Qdrant,
    files: &[PathBuf],
    info: &CorpusInfo,
) -> anyhow::Result<Loaded> {
    let opts = &exp.ingest;
    let collection = exp.collection_name(build);

    // Step 2.
    if retry(opts.retries, || qdrant.collection_exists(&collection)).await? {
        if !opts.replace {
            bail!(
                "collection {collection} exists and ingest.replace is false; nothing was deleted"
            );
        }
        tracing::info!(collection = %collection, "deleting existing collection");
        retry(opts.retries, || qdrant.delete_collection(&collection)).await?;
    }

    // Step 3.
    retry(opts.retries, || {
        qdrant.create_collection(&collection, exp, build, info.dimension)
    })
    .await?;
    tracing::info!(collection = %collection, build = %build.name, dimension = info.dimension, "created collection");

    // Steps 4 and 5.
    let started = Instant::now();
    let files = files.to_vec();
    let spec = exp.corpus.clone();
    let batch = opts.batch.max(1);
    let open = move || -> anyhow::Result<PointBatches> {
        let rows = source::read_corpus(&files, &spec, batch)?;
        Ok(Box::new(rows.map(|r| {
            r.map(rows_to_points).map_err(anyhow::Error::from)
        })))
    };
    let client = qdrant.clone();
    let name = collection.clone();
    let upload = move |points: Vec<Point>| {
        let client = client.clone();
        let name = name.clone();
        async move { client.upsert(&name, points).await }
    };
    let pipeline = Pipeline {
        clients: opts.clients,
        queue: opts.queue,
        retries: opts.retries,
        total: info.rows,
    };
    let uploaded = upload_all(open, &pipeline, upload)
        .await
        .with_context(|| format!("uploading to collection {collection}"))?;
    let upload_time = started.elapsed();
    if uploaded != info.rows {
        bail!(
            "uploaded {uploaded} points to {collection} but the corpus had {} rows when inspected",
            info.rows
        );
    }
    tracing::info!(
        collection = %collection,
        points = uploaded,
        secs = format_args!("{:.1}", upload_time.as_secs_f64()),
        points_per_sec = format_args!("{:.0}", rate(uploaded, upload_time)),
        "upload done"
    );

    // Step 6.
    let index_start = Instant::now();
    let state = if opts.wait_indexed > Duration::ZERO {
        let state = wait_indexed(qdrant, &collection, opts.wait_indexed).await?;
        if state.points < info.rows {
            bail!(
                "collection {collection} holds {} points after indexing, expected {}",
                state.points,
                info.rows
            );
        }
        state
    } else {
        let state = retry(opts.retries, || qdrant.state(&collection)).await?;
        if state.points < info.rows {
            tracing::warn!(collection = %collection, points = state.points, expected = info.rows, "point count not yet complete (not waiting for indexing)");
        }
        state
    };
    let indexing = index_start.elapsed();

    // Step 7.
    tracing::info!(
        collection = %collection,
        points = state.points,
        upload_secs = format_args!("{:.1}", upload_time.as_secs_f64()),
        indexing_secs = format_args!("{:.1}", indexing.as_secs_f64()),
        status = %state.status,
        "ingest done"
    );
    Ok(Loaded {
        collection,
        points: state.points,
        upload: upload_time,
        indexing,
    })
}

/// Delay before retry number `attempt` (1-based): exponential from 200 ms, capped at 30 s, with
/// up to 25% random jitter.
pub fn backoff(attempt: u32) -> Duration {
    let base = backoff_base(attempt);
    let jitter = rand::rng().random_range(0.0..=0.25);
    base.mul_f64(1.0 + jitter)
}

fn backoff_base(attempt: u32) -> Duration {
    const START_MS: u64 = 200;
    const CAP: Duration = Duration::from_secs(30);
    let exp = attempt.saturating_sub(1).min(20);
    Duration::from_millis(START_MS.saturating_mul(1u64 << exp)).min(CAP)
}

/// Runs `op`, retrying transient errors up to `retries` times with [`backoff`].
pub async fn retry<T, F, Fut>(retries: u32, mut op: F) -> Result<T, QdrantError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, QdrantError>>,
{
    let mut attempt = 0;
    loop {
        match op().await {
            Ok(v) => return Ok(v),
            Err(e) if e.is_transient() && attempt < retries => {
                attempt += 1;
                let delay = backoff(attempt);
                tracing::debug!(error = %e, attempt, delay_ms = delay.as_millis() as u64, "retrying");
                tokio::time::sleep(delay).await;
            }
            Err(e) if e.is_transient() && retries > 0 => {
                return Err(QdrantError::Permanent(format!(
                    "{e}; gave up after {retries} retries"
                )));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Converts corpus rows to points (id mapping per SPEC 3.2, original id kept for the payload).
pub fn rows_to_points(rows: Vec<Row>) -> Vec<Point> {
    rows.into_iter()
        .map(|row| Point {
            id: source::point_id(&row.id),
            original_id: row.id.to_string(),
            vector: row.vector,
        })
        .collect()
}

/// Polls the collection every 2 s until it is indexed; an error after `limit`.
async fn wait_indexed(
    qdrant: &Qdrant,
    collection: &str,
    limit: Duration,
) -> anyhow::Result<crate::qdrant::CollectionState> {
    let deadline = Instant::now() + limit;
    let mut last_status = String::from("unknown");
    let mut failures = 0u32;
    tracing::info!(
        collection,
        limit_secs = limit.as_secs(),
        "waiting for indexing"
    );
    loop {
        match qdrant.state(collection).await {
            Ok(state) if state.indexed => return Ok(state),
            Ok(state) => {
                failures = 0;
                if state.status != last_status {
                    tracing::info!(collection, status = %state.status, points = state.points, "indexing");
                    last_status = state.status;
                }
            }
            Err(e) if e.is_transient() => {
                failures += 1;
                tracing::warn!(collection, error = %e, failures, "collection state not available, will retry");
            }
            Err(e) => return Err(anyhow!(e)),
        }
        let now = Instant::now();
        if now >= deadline {
            bail!(
                "collection {collection} not indexed within {}s (status {last_status}); raise ingest.wait_indexed",
                limit.as_secs()
            );
        }
        let pause = if failures > 0 {
            backoff(failures).max(Duration::from_secs(2))
        } else {
            Duration::from_secs(2)
        };
        tokio::time::sleep(pause.min(deadline - now)).await;
    }
}

type PointBatches = Box<dyn Iterator<Item = anyhow::Result<Vec<Point>>> + Send>;

/// Upload pipeline settings.
#[derive(Debug, Clone)]
struct Pipeline {
    clients: usize,
    queue: usize,
    retries: u32,
    /// Expected number of points, for progress logs only.
    total: u64,
}

/// Reads batches on a blocking thread (`open` makes the iterator there) into a channel of
/// `queue` batches; `clients` tasks upload from it. Any permanent error, or retries running
/// out, stops everything. Returns the number of points uploaded.
async fn upload_all<O, F, Fut>(open: O, p: &Pipeline, upload: F) -> anyhow::Result<u64>
where
    O: FnOnce() -> anyhow::Result<PointBatches> + Send + 'static,
    F: Fn(Vec<Point>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), QdrantError>> + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<Vec<Point>>(p.queue.max(1));
    let reader = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        for batch in open()? {
            let batch = batch?;
            if batch.is_empty() {
                continue;
            }
            if tx.blocking_send(batch).is_err() {
                // Uploaders stopped; their error is reported instead.
                return Ok(());
            }
        }
        Ok(())
    });

    let rx = Arc::new(Mutex::new(rx));
    let upload = Arc::new(upload);
    let done = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let mut uploaders = JoinSet::new();
    for _ in 0..p.clients.max(1) {
        let rx = rx.clone();
        let upload = upload.clone();
        let done = done.clone();
        let (retries, total) = (p.retries, p.total);
        uploaders.spawn(async move {
            loop {
                let next = rx.lock().await.recv().await;
                let Some(batch) = next else {
                    return Ok::<(), anyhow::Error>(());
                };
                let n = batch.len() as u64;
                retry(retries, || upload(batch.clone())).await?;
                let before = done.fetch_add(n, Ordering::Relaxed);
                log_progress(before, before + n, total, started.elapsed());
            }
        });
    }
    drop(rx);

    while let Some(joined) = uploaders.join_next().await {
        let result = joined
            .map_err(|e| anyhow!("upload task failed: {e}"))
            .and_then(|r| r);
        if let Err(e) = result {
            uploaders.abort_all();
            // Receiver is gone once the tasks are dropped, so the reader stops at its next send.
            return Err(e);
        }
    }
    reader
        .await
        .map_err(|e| anyhow!("corpus reader failed: {e}"))??;
    Ok(done.load(Ordering::Relaxed))
}

/// Logs when progress crosses a 10% step.
fn log_progress(before: u64, after: u64, total: u64, elapsed: Duration) {
    if total == 0 {
        return;
    }
    let step = |n: u64| (n.min(total) * 10) / total;
    if step(after) > step(before) {
        tracing::info!(
            points = after,
            total,
            percent = step(after) * 10,
            points_per_sec = format_args!("{:.0}", rate(after, elapsed)),
            "uploading"
        );
    }
}

fn rate(n: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs > 0.0 { n as f64 / secs } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::{PointId, RawId};
    use std::sync::atomic::AtomicU32;

    #[test]
    fn backoff_bounds() {
        for attempt in 1..=40 {
            let base = backoff_base(attempt);
            let d = backoff(attempt);
            assert!(d >= base, "attempt {attempt}: {d:?} < {base:?}");
            assert!(d <= base.mul_f64(1.25), "attempt {attempt}: {d:?} too big");
        }
        assert_eq!(backoff_base(1), Duration::from_millis(200));
        assert_eq!(backoff_base(2), Duration::from_millis(400));
        assert_eq!(backoff_base(4), Duration::from_millis(1600));
        assert_eq!(backoff_base(9), Duration::from_secs(30));
        assert_eq!(backoff_base(1000), Duration::from_secs(30));
        assert_eq!(backoff_base(0), Duration::from_millis(200));
        assert!(backoff(100) <= Duration::from_millis(37_500));
    }

    #[test]
    fn rows_become_points() {
        let rows = vec![
            Row {
                id: RawId::Int(5),
                vector: vec![1.0, 2.0],
            },
            Row {
                id: RawId::Text("abc".into()),
                vector: vec![3.0, 4.0],
            },
        ];
        let points = rows_to_points(rows.clone());
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].original_id, "5");
        assert_eq!(points[0].vector, vec![1.0, 2.0]);
        assert_eq!(points[1].original_id, "abc");
        assert_eq!(points[0].id, source::point_id(&rows[0].id));
        assert!(matches!(points[1].id, PointId::Uuid(_)));
    }

    fn batches(
        n: usize,
        size: usize,
    ) -> impl FnOnce() -> anyhow::Result<PointBatches> + Send + 'static {
        move || {
            let it = (0..n).map(move |b| {
                Ok((0..size)
                    .map(|i| Point {
                        id: PointId::Num((b * size + i) as u64),
                        vector: vec![0.0],
                        original_id: String::new(),
                    })
                    .collect())
            });
            Ok(Box::new(it) as PointBatches)
        }
    }

    fn pipeline(clients: usize) -> Pipeline {
        Pipeline {
            clients,
            queue: 2,
            retries: 3,
            total: 100,
        }
    }

    // Real time: a blocked spawn_blocking reader stops paused time from auto-advancing.
    #[tokio::test]
    async fn pipeline_uploads_everything_with_retries() {
        let calls = Arc::new(AtomicU32::new(0));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (c, s) = (calls.clone(), seen.clone());
        let upload = move |points: Vec<Point>| {
            let c = c.clone();
            let s = s.clone();
            async move {
                // Some calls fail with a transient error and are retried.
                if c.fetch_add(1, Ordering::SeqCst) % 4 == 1 {
                    return Err(QdrantError::Transient("busy".into()));
                }
                s.lock().unwrap().extend(points.into_iter().map(|p| p.id));
                Ok(())
            }
        };
        let n = upload_all(batches(10, 10), &pipeline(3), upload)
            .await
            .unwrap();
        assert_eq!(n, 100);
        let mut ids = seen.lock().unwrap().clone();
        ids.sort();
        assert_eq!(ids, (0..100).map(PointId::Num).collect::<Vec<_>>());
    }

    #[tokio::test(start_paused = true)]
    async fn pipeline_stops_on_permanent_error() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let upload = move |_points: Vec<Point>| {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>(QdrantError::Permanent("wrong dimension".into()))
            }
        };
        let err = upload_all(batches(1000, 1), &pipeline(2), upload)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("wrong dimension"), "{err}");
        assert!(calls.load(Ordering::SeqCst) < 1000);
    }

    #[tokio::test(start_paused = true)]
    async fn pipeline_gives_up_after_retries() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let upload = move |_points: Vec<Point>| {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>(QdrantError::Transient("unavailable".into()))
            }
        };
        let err = upload_all(batches(1, 1), &pipeline(1), upload)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("gave up after 3 retries"), "{err}");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn pipeline_reports_reader_error() {
        let open = || -> anyhow::Result<PointBatches> {
            let it = vec![
                Ok(vec![Point {
                    id: PointId::Num(1),
                    vector: vec![0.0],
                    original_id: "1".into(),
                }]),
                Err(anyhow!("file.parquet, row 7: bad vector")),
            ];
            Ok(Box::new(it.into_iter()))
        };
        let upload = |_points: Vec<Point>| async { Ok(()) };
        let err = upload_all(open, &pipeline(2), upload).await.unwrap_err();
        assert!(err.to_string().contains("row 7"), "{err}");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_does_not_retry_permanent() {
        let calls = AtomicU32::new(0);
        let r: Result<(), _> = retry(5, || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(QdrantError::Permanent("no".into())) }
        })
        .await;
        assert!(r.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
