"""Golden (correct) answers: the exact top-k neighbors of every query, by brute force.

Answers written here carry a fingerprint of the inputs, so they are reused while the data,
queries, distance and top_k are unchanged and recomputed when any of them changes. Answer
files without a fingerprint are treated as the user's own labels and used as they are; they
are never overwritten.
"""

import hashlib
import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np

GOLDEN_FILE = "golden.jsonl"
FINGERPRINT_FILE = "fingerprint.json"
# Scores are computed in float32 for speed, then the best candidates are re-scored in float64,
# so near-ties are ordered exactly. This many extra candidates per query are kept for that.
RESCORE_MARGIN = 32


class GoldenError(ValueError):
    """Golden answers cannot be computed or do not match the data and queries."""


@dataclass
class Golden:
    neighbors: list  # per query, the data ids of its correct neighbors, best first
    source: str  # "computed", "reused" or "user"


def _scores(queries, data, distance):
    """Higher is better for every distance (euclid is negated squared distance)."""
    if distance == "euclid":
        return 2.0 * queries @ data.T - (queries**2).sum(axis=1)[:, None] - (data**2).sum(axis=1)[None, :]
    return queries @ data.T


def _normalized(x, what):
    norms = np.linalg.norm(x, axis=1, keepdims=True)
    if (norms == 0).any():
        raise GoldenError(f"{what} contains a zero vector, which has no direction for cosine distance")
    return x / norms


def brute_force_topk(data, queries, distance, k, chunk_rows=1024):
    n = data.shape[0]
    if k > n:
        raise GoldenError(f"top_k ({k}) is larger than the number of data vectors ({n})")
    if distance == "cosine":
        data = _normalized(data, "data")
        queries = _normalized(queries, "queries")
    data32 = data.astype(np.float32)
    data64 = data.astype(np.float64)
    candidates = min(n, k + RESCORE_MARGIN)
    # Bound each block of scores to roughly 256 MB.
    rows = max(1, min(chunk_rows, int(64_000_000 // max(n, 1))))

    out_idx = np.empty((queries.shape[0], k), dtype=np.int64)
    out_scores = np.empty((queries.shape[0], k), dtype=np.float64)
    for start in range(0, queries.shape[0], rows):
        q = queries[start : start + rows]
        rough = _scores(q.astype(np.float32), data32, distance)
        cand = np.argpartition(-rough, candidates - 1, axis=1)[:, :candidates]
        for row, ids in enumerate(cand):
            exact = _scores(q[row : row + 1].astype(np.float64), data64[ids], distance)[0]
            # Best score first; equal scores in ascending index order, for determinism.
            order = np.lexsort((ids, -exact))[:k]
            out_idx[start + row] = ids[order]
            out_scores[start + row] = exact[order]
    return out_idx, out_scores


def fingerprint(data_ids, data, query_ids, queries, distance, top_k):
    h = hashlib.sha256()
    h.update(f"{distance}|{top_k}|{len(data_ids)}|{len(query_ids)}".encode())
    for ids, vectors in ((data_ids, data), (query_ids, queries)):
        h.update("\x00".join(ids).encode())
        h.update(np.ascontiguousarray(vectors, dtype=np.float32).tobytes())
    return h.hexdigest()


def _read_user_golden(folder, names):
    answers = {}
    for name in names:
        with open(Path(folder) / name) as fh:
            for n, line in enumerate(fh, start=1):
                if not line.strip():
                    continue
                record = json.loads(line)
                if "query_id" not in record or "neighbors" not in record:
                    raise GoldenError(f"{name} line {n}: needs 'query_id' and 'neighbors'")
                answers[str(record["query_id"])] = [str(x) for x in record["neighbors"]]
    return answers


MIXED_MESSAGE = (
    "golden/ holds both your labels and the benchmark's own answers; "
    "delete golden/golden.jsonl and golden/fingerprint.json to use your labels"
)
RESERVED_MESSAGE = (
    "golden/golden.jsonl is the name the benchmark writes its own answers to: rename your labels "
    "file (for example to labels.jsonl), or delete golden/golden.jsonl and golden/fingerprint.json "
    "if you no longer need them"
)


def resolve_golden(folder, data_ids, data, query_ids, queries, distance, top_k):
    """Settles the golden answers for one run. The folder must be in exactly one state:

    - empty: the answers are computed and saved with a fingerprint;
    - only the benchmark's own pair (golden.jsonl and fingerprint.json): reused while the inputs
      match, recomputed when they changed;
    - only your label files (*.jsonl): used as they are and never written to.

    Anything else stops with a message, so a file is never overwritten and labels are never
    silently ignored.
    """
    folder = Path(folder)
    folder.mkdir(parents=True, exist_ok=True)
    fp_path = folder / FINGERPRINT_FILE
    golden_path = folder / GOLDEN_FILE
    expected = fingerprint(data_ids, data, query_ids, queries, distance, top_k)
    jsonl = sorted(
        f.name for f in folder.iterdir() if f.is_file() and f.suffix.lower() in {".jsonl", ".ndjson"}
    )
    user_files = [name for name in jsonl if name != GOLDEN_FILE]

    if golden_path.exists() and not fp_path.exists():
        raise GoldenError(RESERVED_MESSAGE)
    ours = golden_path.exists() and fp_path.exists()

    if user_files:
        if ours or fp_path.exists():
            raise GoldenError(MIXED_MESSAGE)
        answers = _read_user_golden(folder, user_files)
        _check_user_answers(answers, data_ids, query_ids, top_k)
        print(f"Using your own golden answers from {folder} (not recomputed, never overwritten).")
        return Golden([answers[q] for q in query_ids], "user")

    if ours:
        recorded = json.loads(fp_path.read_text()).get("sha256")
        if recorded == expected:
            answers = _read_user_golden(folder, [GOLDEN_FILE])
            return Golden([answers[q] for q in query_ids], "reused")
        print("Golden answers are out of date (data, queries, distance or top_k changed): recomputing.")

    print(f"Computing exact top-{top_k} answers by brute force ({len(query_ids)} queries x {len(data_ids)} vectors)...")
    idx, scores = brute_force_topk(data, queries, distance, top_k)
    neighbors = [[data_ids[i] for i in row] for row in idx]
    with open(golden_path, "w") as f:
        for qid, ns, ss in zip(query_ids, neighbors, scores):
            f.write(json.dumps({"query_id": qid, "neighbors": ns, "scores": [round(float(s), 6) for s in ss]}) + "\n")
    fp_path.write_text(
        json.dumps(
            {
                "sha256": expected,
                "generated_by": "brute force (jingra benchmarks/quantization)",
                "distance": distance,
                "top_k": top_k,
                "data_vectors": len(data_ids),
                "queries": len(query_ids),
            },
            indent=2,
        )
        + "\n"
    )
    return Golden(neighbors, "computed")


def _check_user_answers(answers, data_ids, query_ids, top_k):
    missing = [q for q in query_ids if q not in answers]
    if missing:
        raise GoldenError(f"golden answers are missing for {len(missing)} queries, e.g. {missing[:3]}")
    empty = [q for q in query_ids if not answers[q]]
    if empty:
        raise GoldenError(f"golden answers are empty for {len(empty)} queries, e.g. {empty[:3]}; every query needs at least one id")
    known = set(data_ids)
    for q in query_ids:
        unknown = [n for n in answers[q] if n not in known]
        if unknown:
            raise GoldenError(f"golden answers for query {q!r} name unknown data ids, e.g. {unknown[:3]}")
    longest = max(len(answers[q]) for q in query_ids)
    if longest > top_k:
        print(
            f"Note: some golden lists have {longest} ids but top_k is {top_k}; "
            "jingra scores only the first top_k ids of each list, best first."
        )
