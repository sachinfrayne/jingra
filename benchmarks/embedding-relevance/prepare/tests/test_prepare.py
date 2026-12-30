import numpy as np
import pytest

from bm25 import length_from
from common import models
from data import convert
from embed import batches, checked
import charts
from experiments import nearest
from judge import pick, tally
from memory import collection, searches
from score import misses, overlap, rankings, with_timing


def article(i):
    return {"id": f"a{i}", "title": "t", "url": "u", "contents": "c"}


def test_convert_maps_labels_to_rows():
    q = {"question": "q", "article_ids": ["a2", "a0", "a2"]}
    docs, asked = convert([article(i) for i in range(3)], {"expertwritten": [q], "simulated": [q]})
    assert [d["id"] for d in docs] == [0, 1, 2]
    assert [(a["id"], a["set"], a["right"]) for a in asked] == [(0, "expertwritten", [0, 2]), (1, "simulated", [0, 2])]


def test_convert_refuses_unknown_and_missing_labels():
    with pytest.raises(KeyError):
        convert([article(0)], {"s": [{"question": "q", "article_ids": ["nope"]}]})
    with pytest.raises(ValueError):
        convert([article(0)], {"s": [{"question": "q", "article_ids": []}]})


def test_batches_cover_every_row_within_the_budget():
    lengths = [5, 5, 10, 60, 300]
    found = batches(lengths, tokens_per_batch=100, max_batch=2)
    assert [i for b in found for i in b] == list(range(5))
    assert found == [[0, 1], [2], [3], [4]]


def test_checked_normalizes_and_refuses_nan():
    assert np.linalg.norm(checked([[3, 4]], 1)) == pytest.approx(1)
    for bad in ([[np.nan, 1]], [[0, 0]]):
        with pytest.raises(RuntimeError):
            checked(bad, 1)


def test_nearest_is_brute_force():
    docs = np.eye(12, dtype=np.float32)
    asked = np.array([docs[3] * 0.9 + docs[7] * 0.4])
    assert nearest(docs, asked, k=2).tolist() == [[3, 7]]


def test_bm25_length_comes_back_from_the_weights():
    counts, avg, k, b = np.array([3, 1, 1, 7]), 256.0, 1.2, 0.75
    length = counts.sum()
    weights = counts * (k + 1) / (counts + k * (1 - b + b * length / avg))
    assert length_from(weights, avg) == pytest.approx(length)


def test_rankings_need_every_question():
    line = {"query_id": "0", "pass": 0, "ids": ["4", "2"]}
    assert rankings([line, {**line, "pass": 1, "ids": ["9"]}], 1) == [[4, 2]]
    with pytest.raises(ValueError):
        rankings([line], 2)


def test_misses_are_perfect_agreement_without_a_right_article():
    f = {"agree": overlap([[1, 2], [1, 2], [1, 9]], [[1, 2]] * 3), "ids": [[1, 2]] * 3}
    assert misses(f, [{"right": [5]}, {"right": [2]}, {"right": [5]}]) == [0]


def test_model_list_is_pinned_and_licensed():
    for m in models():
        assert len(m["revision"]) == 40 and m["license"] in {"MIT", "Apache-2.0", "OpenMDW-1.1"}
        assert {"query_prompt", "doc_prompt", "max_tokens"} <= m.keys()
    with pytest.raises(SystemExit):
        models(["nope"])


def test_searches_are_summed_over_segments():
    segment = {"vector_index_searches": [{"unfiltered_hnsw": {"count": 3}, "unfiltered_plain": {"count": 0}, "index_name": "x"}]}
    telemetry = {"collections": {"collections": [{"id": "c", "shards": [{"local": {"segments": [segment, segment]}}, {"local": None}]}]}}
    assert searches(telemetry) == {"c": {"unfiltered_hnsw": 6}}


def test_judge_sheet_mixes_misses_with_known_answers():
    asked = [{"right": [1]} for _ in range(100)]
    ids = [[1 if i < 30 else 2] for i in range(100)]
    pairs = pick(ids, asked)
    assert len(pairs) == len({q for q, _, _ in pairs}) == 60
    assert sum(m for _, _, m in pairs) == 50
    assert all((a == 2) == m for _, a, m in pairs)
    key = {"pairs": {"1": {"miss": True}, "2": {"miss": True}, "3": {"miss": False}}}
    assert tally(key, {"1": "yes", "3": "yes"}) == {"misses": {"yes": 1, "not judged": 1}, "known_answers": {"yes": 1}}


def test_collection_names_match_jingra():
    assert collection("bge-small-en-v1.5") == "jingra-embedding-relevance-bge-small-en-v1-5"


def test_time_chart_finds_room_for_crowded_labels(tmp_path):
    rows = [{"model": f"some-model-name-{i}", "ndcg10": 0.55 + i % 4 / 500, "embed_ms_per_article": 40.0 + i} for i in range(12)]
    charts.cost(rows, tmp_path)
    assert (tmp_path / "relevance_vs_time.png").exists()


def test_hosted_times_come_only_from_the_timing_test(tmp_path):
    slow = {"source": "hosted", "embed_ms_per_article": 500, "embed_ms_per_question": 500}
    assert with_timing({**slow, "source": "local"}, tmp_path)["embed_ms_per_article"] == 500
    assert with_timing(slow, tmp_path)["embed_ms_per_article"] is None
    (tmp_path / "timing.json").write_text('{"embed_ms_per_article": 40, "embed_ms_per_question": 300}')
    assert with_timing(slow, tmp_path) == {"source": "hosted", "embed_ms_per_article": 40, "embed_ms_per_question": 300}
