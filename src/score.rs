//! Scoring one setting's samples (SPEC.md section 5). Pure functions, no I/O.

use crate::source::PointId;

/// One query's answer in one scored pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Index into the queries list.
    pub query: usize,
    /// Scored pass number, from 0.
    pub pass: u32,
    /// Returned ids in rank order.
    pub ids: Vec<PointId>,
    pub client_ms: f64,
    /// Time Qdrant reported for the request, if it did.
    pub server_ms: Option<f64>,
}

/// Latency summary in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Latency {
    pub mean: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scores {
    pub queries: usize,
    pub recall: f64,
    pub precision: f64,
    pub f1: f64,
    pub mrr: f64,
    pub qps: f64,
    pub qps_latency_model: f64,
    pub client: Latency,
    /// None when no sample had a server time.
    pub server: Option<Latency>,
}

/// Scores `samples` at `k` against `truth[sample.query]` (first k entries), with `wall_secs` the
/// wall-clock duration of the scored passes. `samples` must not be empty.
pub fn score(samples: &[Sample], truth: &[&[PointId]], k: usize, wall_secs: f64) -> Scores {
    let n = samples.len();
    let (mut recall, mut precision, mut f1, mut mrr) = (0.0, 0.0, 0.0, 0.0);
    for sample in samples {
        let q = quality(
            &sample.ids,
            truth.get(sample.query).copied().unwrap_or(&[]),
            k,
        );
        recall += q.recall;
        precision += q.precision;
        f1 += q.f1;
        mrr += q.mrr;
    }
    let div = n.max(1) as f64;
    let client_ms: Vec<f64> = samples.iter().map(|s| s.client_ms).collect();
    let server_ms: Vec<f64> = samples.iter().filter_map(|s| s.server_ms).collect();
    let client = latency(&client_ms);
    let qps = if wall_secs > 0.0 {
        n as f64 / wall_secs
    } else {
        0.0
    };
    let qps_latency_model = if client.mean > 0.0 {
        1000.0 / client.mean
    } else {
        0.0
    };
    Scores {
        queries: n,
        recall: recall / div,
        precision: precision / div,
        f1: f1 / div,
        mrr: mrr / div,
        qps,
        qps_latency_model,
        client,
        server: if server_ms.is_empty() {
            None
        } else {
            Some(latency(&server_ms))
        },
    }
}

/// Per-query quality numbers.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Quality {
    recall: f64,
    precision: f64,
    f1: f64,
    mrr: f64,
}

/// Quality of one answer: T is the first k truth ids, R the first k returned ids. Each truth id
/// counts at most once, so duplicates in R do not inflate the hit count.
fn quality(returned: &[PointId], truth: &[PointId], k: usize) -> Quality {
    let t = &truth[..k.min(truth.len())];
    let r = &returned[..k.min(returned.len())];
    let mut seen: std::collections::HashSet<PointId> = std::collections::HashSet::new();
    let mut first_rank = None;
    for (i, id) in r.iter().enumerate() {
        if t.contains(id) {
            seen.insert(*id);
            if first_rank.is_none() {
                first_rank = Some(i + 1);
            }
        }
    }
    let hits = seen.len() as f64;
    let recall = if t.is_empty() {
        0.0
    } else {
        hits / t.len() as f64
    };
    let precision = if r.is_empty() {
        0.0
    } else {
        hits / r.len() as f64
    };
    let f1 = if recall + precision > 0.0 {
        2.0 * recall * precision / (recall + precision)
    } else {
        0.0
    };
    let mrr = first_rank.map_or(0.0, |rank| 1.0 / rank as f64);
    Quality {
        recall,
        precision,
        f1,
        mrr,
    }
}

/// Percentile `p` (0 to 100) by linear interpolation between closest ranks (the same as
/// numpy's default). `values` need not be sorted; empty gives 0.
pub fn percentile(values: &[f64], p: f64) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted_percentile(&sorted, p)
}

fn sorted_percentile(sorted: &[f64], p: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        1 => sorted[0],
        n => {
            let h = (n - 1) as f64 * p.clamp(0.0, 100.0) / 100.0;
            let lo = h.floor() as usize;
            let hi = h.ceil() as usize;
            sorted[lo] + (h - lo as f64) * (sorted[hi] - sorted[lo])
        }
    }
}

/// Mean, p50, p90, p95, p99 of `values`.
pub fn latency(values: &[f64]) -> Latency {
    if values.is_empty() {
        return Latency::default();
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Latency {
        mean: sorted.iter().sum::<f64>() / sorted.len() as f64,
        p50: sorted_percentile(&sorted, 50.0),
        p90: sorted_percentile(&sorted, 90.0),
        p95: sorted_percentile(&sorted, 95.0),
        p99: sorted_percentile(&sorted, 99.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(ids: &[u64]) -> Vec<PointId> {
        ids.iter().map(|&i| PointId::Num(i)).collect()
    }

    fn sample(
        query: usize,
        pass: u32,
        ids: &[u64],
        client_ms: f64,
        server_ms: Option<f64>,
    ) -> Sample {
        Sample {
            query,
            pass,
            ids: n(ids),
            client_ms,
            server_ms,
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn percentile_matches_numpy() {
        let v = [1.0, 2.0, 3.0, 4.0];
        assert!(close(percentile(&v, 90.0), 3.7));
        assert!(close(percentile(&v, 50.0), 2.5));
        assert!(close(percentile(&v, 0.0), 1.0));
        assert!(close(percentile(&v, 100.0), 4.0));
        assert!(close(percentile(&v, 95.0), 3.85));
        assert!(close(percentile(&v, 99.0), 3.97));
        // Unsorted input; numpy.percentile([10, 1, 7, 3, 5], 25) == 3.0, p75 == 7.0, p90 == 8.8
        let u = [10.0, 1.0, 7.0, 3.0, 5.0];
        assert!(close(percentile(&u, 25.0), 3.0));
        assert!(close(percentile(&u, 75.0), 7.0));
        assert!(close(percentile(&u, 90.0), 8.8));
    }

    #[test]
    fn percentile_edges() {
        assert_eq!(percentile(&[], 50.0), 0.0);
        assert_eq!(percentile(&[4.2], 99.0), 4.2);
        assert_eq!(percentile(&[4.2], 0.0), 4.2);
        assert!(close(percentile(&[2.0, 2.0, 2.0], 37.0), 2.0));
    }

    #[test]
    fn latency_summary() {
        let l = latency(&[4.0, 1.0, 3.0, 2.0]);
        assert!(close(l.mean, 2.5));
        assert!(close(l.p50, 2.5));
        assert!(close(l.p90, 3.7));
        assert!(close(l.p95, 3.85));
        assert!(close(l.p99, 3.97));
        assert_eq!(latency(&[]), Latency::default());
    }

    #[test]
    fn quality_basic() {
        // T = {1,2,3}, R = [9,2,3]: 2 hits, first hit at rank 2.
        let q = quality(&n(&[9, 2, 3]), &n(&[1, 2, 3]), 3);
        assert!(close(q.recall, 2.0 / 3.0));
        assert!(close(q.precision, 2.0 / 3.0));
        assert!(close(q.f1, 2.0 / 3.0));
        assert!(close(q.mrr, 0.5));
    }

    #[test]
    fn quality_uses_first_k_of_truth_and_returned() {
        // k = 2: T = {1,2}, R = [2,5]; id 1 at rank 3 is ignored.
        let q = quality(&n(&[2, 5, 1]), &n(&[1, 2, 3, 4]), 2);
        assert!(close(q.recall, 0.5));
        assert!(close(q.precision, 0.5));
        assert!(close(q.f1, 0.5));
        assert!(close(q.mrr, 1.0));
    }

    #[test]
    fn quality_duplicates_count_once() {
        // T = {1,2}, R = [1,1]: one distinct hit.
        let q = quality(&n(&[1, 1]), &n(&[1, 2]), 2);
        assert!(close(q.recall, 0.5));
        assert!(close(q.precision, 0.5));
        assert!(close(q.mrr, 1.0));
    }

    #[test]
    fn quality_k_larger_than_truth() {
        // k = 10, truth has 2: T = {1,2}; R = [3,1,2,4] has 4 entries.
        let q = quality(&n(&[3, 1, 2, 4]), &n(&[1, 2]), 10);
        assert!(close(q.recall, 1.0));
        assert!(close(q.precision, 0.5));
        assert!(close(q.f1, 2.0 * 0.5 / 1.5));
        assert!(close(q.mrr, 0.5));
    }

    #[test]
    fn quality_empty_and_no_hits() {
        let q = quality(&[], &n(&[1, 2]), 2);
        assert_eq!(
            q,
            Quality {
                recall: 0.0,
                precision: 0.0,
                f1: 0.0,
                mrr: 0.0
            }
        );
        let q = quality(&n(&[7, 8]), &n(&[1, 2]), 2);
        assert_eq!(
            q,
            Quality {
                recall: 0.0,
                precision: 0.0,
                f1: 0.0,
                mrr: 0.0
            }
        );
        let q = quality(&n(&[7]), &[], 2);
        assert_eq!(
            q,
            Quality {
                recall: 0.0,
                precision: 0.0,
                f1: 0.0,
                mrr: 0.0
            }
        );
    }

    #[test]
    fn quality_uuid_ids() {
        let a = PointId::Uuid(uuid::Uuid::from_u128(1));
        let b = PointId::Uuid(uuid::Uuid::from_u128(2));
        let q = quality(&[b, a], &[a, b], 2);
        assert!(close(q.recall, 1.0));
        assert!(close(q.mrr, 1.0));
    }

    #[test]
    fn score_averages_over_all_samples() {
        let t0 = n(&[1, 2]);
        let t1 = n(&[3, 4]);
        let truth: Vec<&[PointId]> = vec![&t0, &t1];
        let samples = vec![
            sample(0, 0, &[1, 2], 2.0, Some(1.0)), // recall 1, precision 1, f1 1, mrr 1
            sample(1, 0, &[9, 3], 4.0, None),      // 0.5, 0.5, 0.5, 0.5
            sample(0, 1, &[], 6.0, Some(3.0)),     // all 0
            sample(1, 1, &[4, 9], 8.0, None),      // 0.5, 0.5, 0.5, 1
        ];
        let s = score(&samples, &truth, 2, 2.0);
        assert_eq!(s.queries, 4);
        assert!(close(s.recall, 2.0 / 4.0));
        assert!(close(s.precision, 2.0 / 4.0));
        assert!(close(s.f1, 2.0 / 4.0));
        assert!(close(s.mrr, 2.5 / 4.0));
        assert!(close(s.qps, 2.0));
        assert!(close(s.client.mean, 5.0));
        assert!(close(s.qps_latency_model, 200.0));
        assert!(close(s.client.p50, 5.0));
        let server = s.server.expect("server times");
        assert!(close(server.mean, 2.0));
        assert!(close(server.p50, 2.0));
        assert!(close(server.p90, 2.8));
    }

    #[test]
    fn score_without_server_times() {
        let t0 = n(&[1]);
        let truth: Vec<&[PointId]> = vec![&t0];
        let samples = vec![sample(0, 0, &[1], 10.0, None)];
        let s = score(&samples, &truth, 1, 0.5);
        assert_eq!(s.server, None);
        assert!(close(s.recall, 1.0));
        assert!(close(s.qps, 2.0));
        assert!(close(s.qps_latency_model, 100.0));
        assert!(close(s.client.p99, 10.0));
    }
}
