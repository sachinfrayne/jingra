import numpy as np
import pytest

from metrics import holm, interval, paired_p, pareto, question_scores, resamples


def test_right_article_first_scores_one():
    s = question_scores([7, 1, 2], [7])
    assert all(v == 1 for v in s.values())


def test_ndcg_by_hand():
    # Right articles at ranks 2 and 4 of two: (1/log2(3) + 1/log2(5)) / (1 + 1/log2(3)).
    s = question_scores([9, 1, 8, 2], [1, 2])
    assert s["ndcg10"] == pytest.approx((0.63093 + 0.43068) / 1.63093, abs=1e-4)
    assert (s["hit1"], s["hit5"], s["hit10"], s["recall10"], s["mrr10"]) == (0, 1, 1, 1, 0.5)


def test_only_the_top_ten_counts():
    s = question_scores(list(range(11)), [10])
    assert all(v == 0 for v in s.values())


def test_every_label_counts_at_rank_one_whatever_its_order():
    assert question_scores([3], [1, 2, 3])["hit1"] == 1


def test_label_order_and_duplicates_do_not_matter():
    assert question_scores([5, 6], [6, 5]) == question_scores([5, 6], [5, 6, 6])


def test_resamples_keep_the_mix_and_repeat():
    sets = ["a"] * 3 + ["b"] * 5
    draws = resamples(sets, samples=50)
    assert draws.shape == (50, 8)
    assert ((draws < 3).sum(axis=1) == 3).all()
    assert (draws == resamples(sets, samples=50)).all()


def test_interval_holds_the_mean():
    v = np.random.default_rng(0).random(200)
    low, high = interval(v, resamples(["a"] * 200, samples=2000))
    assert low < v.mean() < high and high - low < 0.12


def test_paired_test_tells_real_from_none():
    a = np.random.default_rng(0).random(200)
    assert paired_p(a, a) == 1
    assert paired_p(a + 0.1, a) < 0.001


def test_holm():
    assert holm([0.01, 0.04, 0.03]) == pytest.approx([0.03, 0.06, 0.06])


def test_pareto_drops_beaten_points():
    assert pareto([(1, 0.5), (2, 0.4), (3, 0.9), (3, 0.8)]) == [True, False, True, False]
