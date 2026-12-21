//! `measure` (SPEC.md section 4.2): run the queries for one build and setting.

use std::future::Future;
use std::time::{Duration, Instant};

use anyhow::anyhow;
use futures::stream::{self, StreamExt, TryStreamExt};

use crate::experiment::{MeasureOptions, Setting};
use crate::ingest::backoff;
use crate::qdrant::{Hits, Qdrant, QdrantError};
use crate::score::Sample;
use crate::source::Query;

#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// Scored samples only, `rounds × queries` of them.
    pub samples: Vec<Sample>,
    /// Wall-clock time of the scored passes together.
    pub wall: Duration,
}

/// Runs `opts.warmup` unscored passes, then `opts.rounds` scored passes, over `queries`, with
/// `opts.workers` queries in flight. Transient query errors are retried with
/// `ingest::backoff` up to `retries` times; any other failure, or retries running out, is an
/// error (no silently missing queries).
pub async fn measure(
    qdrant: &Qdrant,
    collection: &str,
    queries: &[Query],
    setting: &Setting,
    opts: &MeasureOptions,
    retries: u32,
) -> anyhow::Result<Measurement> {
    run_passes(queries.len(), &setting.label(), opts, retries, |i| {
        qdrant.search(collection, &queries[i].vector, setting)
    })
    .await
}

/// The measuring loop with the search as a closure taking the query index, so it can be tested
/// without a server.
pub async fn run_passes<F, Fut>(
    count: usize,
    label: &str,
    opts: &MeasureOptions,
    retries: u32,
    search: F,
) -> anyhow::Result<Measurement>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Hits, QdrantError>>,
{
    for warm in 0..opts.warmup {
        run_pass(count, label, opts, retries, &search)
            .await
            .map_err(|e| e.context(format!("warmup pass {}", warm + 1)))?;
    }
    let mut samples = Vec::with_capacity(count * opts.rounds as usize);
    let started = Instant::now();
    for pass in 0..opts.rounds {
        let results = run_pass(count, label, opts, retries, &search)
            .await
            .map_err(|e| e.context(format!("scored pass {}", pass + 1)))?;
        samples.extend(results.into_iter().map(|(query, hits, client_ms)| Sample {
            query,
            pass,
            ids: hits.ids,
            client_ms,
            server_ms: hits.server_ms,
        }));
    }
    let wall = started.elapsed();
    samples.sort_by_key(|s| (s.pass, s.query));
    Ok(Measurement { samples, wall })
}

/// One pass over all queries with `opts.workers` in flight. Returns (query, hits, client ms).
async fn run_pass<F, Fut>(
    count: usize,
    label: &str,
    opts: &MeasureOptions,
    retries: u32,
    search: &F,
) -> anyhow::Result<Vec<(usize, Hits, f64)>>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Hits, QdrantError>>,
{
    stream::iter(0..count)
        .map(|i| async move {
            one_query(i, opts.timeout, retries, || search(i))
                .await
                .map(|(hits, ms)| (i, hits, ms))
                .map_err(|e| anyhow!("query {i} failed for setting `{label}`: {e}"))
        })
        .buffer_unordered(opts.workers.max(1))
        .try_collect()
        .await
}

/// Runs one query with a timeout, retrying transient errors (a timeout is transient). The
/// client time is that of the successful attempt only.
async fn one_query<F, Fut>(
    index: usize,
    timeout: Duration,
    retries: u32,
    search: F,
) -> Result<(Hits, f64), QdrantError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Hits, QdrantError>>,
{
    let mut attempt = 0;
    loop {
        let start = Instant::now();
        let outcome = tokio::time::timeout(timeout, search()).await;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let err = match outcome {
            Ok(Ok(hits)) => return Ok((hits, ms)),
            Ok(Err(e)) => e,
            Err(_) => {
                QdrantError::Transient(format!("query {index} timed out after {:?}", timeout))
            }
        };
        if !err.is_transient() {
            return Err(err);
        }
        if attempt >= retries {
            return Err(if retries > 0 {
                QdrantError::Permanent(format!("{err}; gave up after {retries} retries"))
            } else {
                err
            });
        }
        attempt += 1;
        tracing::debug!(query = index, attempt, error = %err, "retrying query");
        tokio::time::sleep(backoff(attempt)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::PointId;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

    fn opts(workers: usize, warmup: u32, rounds: u32) -> MeasureOptions {
        MeasureOptions {
            workers,
            warmup,
            rounds,
            keep_per_query: false,
            timeout: Duration::from_secs(1),
        }
    }

    fn hits(i: usize) -> Hits {
        Hits {
            ids: vec![PointId::Num(i as u64)],
            server_ms: Some(0.5),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn passes_and_samples_in_order() {
        let calls = AtomicUsize::new(0);
        let m = run_passes(5, "top_k=10", &opts(3, 2, 3), 0, |i| {
            calls.fetch_add(1, Ordering::SeqCst);
            async move {
                // Later queries finish first, to scramble completion order.
                tokio::time::sleep(Duration::from_millis(10 * (5 - i as u64))).await;
                Ok(hits(i))
            }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 5 * 5);
        assert_eq!(m.samples.len(), 15);
        let order: Vec<(u32, usize)> = m.samples.iter().map(|s| (s.pass, s.query)).collect();
        let expected: Vec<(u32, usize)> =
            (0..3).flat_map(|p| (0..5).map(move |q| (p, q))).collect();
        assert_eq!(order, expected);
        for s in &m.samples {
            assert_eq!(s.ids, vec![PointId::Num(s.query as u64)]);
            assert_eq!(s.server_ms, Some(0.5));
            // Timing uses std::time::Instant (real time), so paused tokio time does not show.
            assert!(s.client_ms >= 0.0, "{s:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn keeps_workers_in_flight() {
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        run_passes(40, "x", &opts(4, 0, 1), 0, |i| {
            let (f, p) = (in_flight.clone(), peak.clone());
            async move {
                let now = f.fetch_add(1, Ordering::SeqCst) + 1;
                p.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                f.fetch_sub(1, Ordering::SeqCst);
                Ok(hits(i))
            }
        })
        .await
        .unwrap();
        assert_eq!(peak.load(Ordering::SeqCst), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn transient_errors_and_timeouts_are_retried() {
        let attempts: Vec<AtomicU32> = (0..3).map(|_| AtomicU32::new(0)).collect();
        let m = run_passes(3, "x", &opts(2, 0, 1), 3, |i| {
            let n = attempts[i].fetch_add(1, Ordering::SeqCst);
            async move {
                match (i, n) {
                    (0, 0) => Err(QdrantError::Transient("unavailable".into())),
                    (1, 0) => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Ok(hits(i))
                    }
                    _ => Ok(hits(i)),
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(m.samples.len(), 3);
        assert_eq!(attempts[0].load(Ordering::SeqCst), 2);
        assert_eq!(attempts[1].load(Ordering::SeqCst), 2);
        // Client time is the successful attempt only, not the timed-out one.
        assert!(m.samples[1].client_ms < 1000.0);
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_error_names_query_and_label() {
        let err = run_passes(
            4,
            "hnsw_ef=64 top_k=10",
            &opts(2, 0, 1),
            5,
            |i| async move {
                if i == 2 {
                    Err(QdrantError::Permanent("bad request".into()))
                } else {
                    Ok(hits(i))
                }
            },
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("query 2"), "{msg}");
        assert!(msg.contains("hnsw_ef=64 top_k=10"), "{msg}");
        assert!(msg.contains("bad request"), "{msg}");
    }

    #[tokio::test(start_paused = true)]
    async fn retries_run_out() {
        let calls = AtomicU32::new(0);
        let err = run_passes(1, "x", &opts(1, 0, 1), 2, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Err(QdrantError::Transient("unavailable".into())) }
        })
        .await
        .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(format!("{err:#}").contains("gave up after 2 retries"));
    }

    #[tokio::test(start_paused = true)]
    async fn zero_rounds_gives_no_samples() {
        let m = run_passes(3, "x", &opts(2, 1, 0), 0, |i| async move { Ok(hits(i)) })
            .await
            .unwrap();
        assert!(m.samples.is_empty());
    }
}
