import json

import numpy as np
import pytest

from golden import GoldenError, brute_force_topk, fingerprint, resolve_golden


def naive_topk(data, queries, distance, k):
    """Obviously-correct reference: score every pair in float64 with plain Python ordering."""
    data = data.astype(np.float64)
    queries = queries.astype(np.float64)
    out = []
    for q in queries:
        scores = []
        for i, d in enumerate(data):
            if distance == "cosine":
                s = float(q @ d / (np.linalg.norm(q) * np.linalg.norm(d)))
            elif distance == "dot":
                s = float(q @ d)
            else:
                s = -float(np.sum((q - d) ** 2))
            scores.append((-s, i))
        out.append([i for _, i in sorted(scores)[:k]])
    return out


@pytest.mark.parametrize("distance", ["cosine", "dot", "euclid"])
def test_brute_force_matches_a_naive_reference(distance):
    rng = np.random.default_rng(42)
    data = rng.normal(size=(300, 16)).astype(np.float32)
    queries = rng.normal(size=(20, 16)).astype(np.float32)

    # A tiny chunk size forces the chunked path to be exercised.
    idx, _ = brute_force_topk(data, queries, distance, k=10, chunk_rows=7)

    assert idx.tolist() == naive_topk(data, queries, distance, 10)


def test_ties_are_broken_by_lower_index_for_determinism():
    data = np.array([[1.0, 0.0]] * 5, dtype=np.float32)
    idx, _ = brute_force_topk(data, np.array([[1.0, 0.0]], dtype=np.float32), "dot", k=3)
    assert idx.tolist() == [[0, 1, 2]]


def test_k_larger_than_the_dataset_is_an_error():
    with pytest.raises(GoldenError, match="top_k"):
        brute_force_topk(np.zeros((3, 2), np.float32) + 1, np.ones((1, 2), np.float32), "dot", k=5)


def test_cosine_rejects_zero_vectors():
    data = np.array([[0.0, 0.0], [1.0, 0.0]], dtype=np.float32)
    with pytest.raises(GoldenError, match="zero"):
        brute_force_topk(data, np.ones((1, 2), np.float32), "cosine", k=1)


def test_fingerprint_changes_with_any_input():
    d = np.ones((2, 2), np.float32)
    q = np.ones((1, 2), np.float32)
    base = fingerprint(["a", "b"], d, ["q"], q, "cosine", 10)
    assert base == fingerprint(["a", "b"], d.copy(), ["q"], q.copy(), "cosine", 10)
    assert base != fingerprint(["a", "c"], d, ["q"], q, "cosine", 10)
    assert base != fingerprint(["a", "b"], d * 2, ["q"], q, "cosine", 10)
    assert base != fingerprint(["a", "b"], d, ["q"], q, "dot", 10)
    assert base != fingerprint(["a", "b"], d, ["q"], q, "cosine", 5)


def make_inputs():
    rng = np.random.default_rng(1)
    data = rng.normal(size=(50, 8)).astype(np.float32)
    queries = rng.normal(size=(4, 8)).astype(np.float32)
    data_ids = [f"doc-{i}" for i in range(50)]
    query_ids = [f"q-{i}" for i in range(4)]
    return data_ids, data, query_ids, queries


def test_resolve_golden_computes_writes_then_reuses(tmp_path):
    data_ids, data, query_ids, queries = make_inputs()

    first = resolve_golden(tmp_path, data_ids, data, query_ids, queries, "cosine", 5)
    assert first.source == "computed"
    assert (tmp_path / "golden.jsonl").exists() and (tmp_path / "fingerprint.json").exists()
    lines = [json.loads(l) for l in (tmp_path / "golden.jsonl").read_text().splitlines()]
    assert lines[0]["query_id"] == "q-0" and len(lines[0]["neighbors"]) == 5
    assert all(n.startswith("doc-") for n in lines[0]["neighbors"]), "golden uses the user's own ids"

    second = resolve_golden(tmp_path, data_ids, data, query_ids, queries, "cosine", 5)
    assert second.source == "reused"
    assert second.neighbors == first.neighbors


def test_resolve_golden_recomputes_when_its_own_answers_are_stale(tmp_path):
    data_ids, data, query_ids, queries = make_inputs()
    resolve_golden(tmp_path, data_ids, data, query_ids, queries, "cosine", 5)
    again = resolve_golden(tmp_path, data_ids, data, query_ids, queries, "dot", 5)
    assert again.source == "computed"


def test_user_supplied_golden_answers_are_used_as_is(tmp_path):
    data_ids, data, query_ids, queries = make_inputs()
    with open(tmp_path / "labels.jsonl", "w") as f:
        for q in query_ids:
            f.write(json.dumps({"query_id": q, "neighbors": ["doc-1", "doc-2"]}) + "\n")

    golden = resolve_golden(tmp_path, data_ids, data, query_ids, queries, "cosine", 5)

    assert golden.source == "user"
    assert golden.neighbors == [["doc-1", "doc-2"]] * 4
    assert not (tmp_path / "fingerprint.json").exists(), "user files are never overwritten"


def test_user_golden_referencing_unknown_ids_or_missing_queries_is_an_error(tmp_path):
    data_ids, data, query_ids, queries = make_inputs()
    with open(tmp_path / "labels.jsonl", "w") as f:
        f.write(json.dumps({"query_id": "q-0", "neighbors": ["nope"]}) + "\n")
    with pytest.raises(GoldenError, match="unknown|missing"):
        resolve_golden(tmp_path, data_ids, data, query_ids, queries, "cosine", 5)
