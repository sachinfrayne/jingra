"""Scores and statistics. Pure functions, no files."""
import numpy as np

SAMPLES = 10_000
SEED = 20261230


def question_scores(ids, right, k=10):
    """One question's scores. `ids` is the ranking, `right` the articles experts marked."""
    right = set(right)
    hits = [i for i, a in enumerate(ids[:k]) if a in right]
    best = sum(1 / np.log2(i + 2) for i in range(min(len(right), k)))
    first = hits[0] if hits else None
    return {
        "ndcg10": sum(1 / np.log2(i + 2) for i in hits) / best,
        "hit1": float(first == 0),
        "hit5": float(first is not None and first < 5),
        "hit10": float(first is not None),
        "recall10": len(hits) / len(right),
        "mrr10": 1 / (first + 1) if hits else 0.0,
    }


def resamples(sets, samples=SAMPLES, seed=SEED):
    """Row numbers for each bootstrap sample, drawn within each question set so that every
    sample keeps the same mix. Shape (samples, questions)."""
    rng = np.random.default_rng(seed)
    sets = np.asarray(sets)
    parts = []
    for s in dict.fromkeys(sets.tolist()):
        rows = np.flatnonzero(sets == s)
        parts.append(rows[rng.integers(0, len(rows), (samples, len(rows)))])
    return np.concatenate(parts, axis=1)


def interval(values, draws):
    """95% percentile bootstrap interval of the mean."""
    low, high = np.percentile(np.asarray(values)[draws].mean(axis=1), [2.5, 97.5])
    return float(low), float(high)


def paired_p(a, b, samples=SAMPLES, seed=SEED):
    """Two-sided paired test: how often does flipping the sign of each question's difference at
    random give a mean difference at least as large as the real one?"""
    d = np.asarray(a) - np.asarray(b)
    signs = np.random.default_rng(seed).choice([-1.0, 1.0], (samples, len(d)))
    flipped = np.abs((signs * d).mean(axis=1))
    return float((1 + (flipped >= abs(d.mean()) - 1e-12).sum()) / (samples + 1))


def holm(ps):
    """Holm's correction for making several comparisons."""
    order = np.argsort(ps)
    out, running = np.zeros(len(ps)), 0.0
    for i, at in enumerate(order):
        running = max(running, min(1.0, (len(ps) - i) * ps[at]))
        out[at] = running
    return out.tolist()


def pareto(points):
    """Which (cost, score) points no other point beats: lower cost and higher score are better."""
    return [
        not any((c2 <= c and s2 >= s) and (c2 < c or s2 > s) for c2, s2 in points) for c, s in points
    ]
