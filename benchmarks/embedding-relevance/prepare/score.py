"""Scores every model from the saved rankings and writes OUT/report.

results.csv     one row per model: scores, intervals, comparisons, agreement, cost, timing
rankings.jsonl  the ids each model returned for each question, which every score comes from
summary.md      the tables
examples.md     real questions with perfect agreement and no right article in the top 10
*.svg, *.png    the three charts
"""
import csv
import json

import numpy as np

import charts
from common import KEYWORDS, OUT, QUESTION_SETS, TOP_K, articles, embedded, questions, read_jsonl, write_json, write_jsonl
from metrics import holm, interval, paired_p, question_scores, resamples

SCORES = ["ndcg10", "hit1", "hit5", "hit10", "recall10", "mrr10"]
EXACT, HNSW = "exact=true", "exact=false"


def newest(run, model):
    """jingra's newest record per setting for one model, and its per-question lines."""
    found = {}
    folder = OUT / "jingra" / "results" / run / model
    for path in sorted(folder.glob("*.jsonl")):
        if path.name.endswith(".queries.jsonl"):
            continue
        for record in read_jsonl(path):
            old = found.get(record["label"])
            if old is None or record["measured_at"] > old[0]["measured_at"]:
                found[record["label"]] = (record, path.with_name(path.stem + ".queries.jsonl"))
    out = {}
    for label, (record, path) in found.items():
        lines = [x for x in read_jsonl(path) if x["label"] == label]
        out[EXACT if EXACT in label.split() else HNSW] = (record, lines)
    return out


def rankings(lines, count):
    """Each question's ids, from the first pass. Every question must be there exactly once."""
    first = {int(x["query_id"]): [int(i) for i in x["ids"]] for x in lines if x["pass"] == 0}
    if sorted(first) != list(range(count)):
        raise ValueError(f"{len(first)} questions answered, expected {count}")
    return [first[i] for i in range(count)]


def overlap(ids, truth):
    return [len(set(a[:TOP_K]) & set(b)) / len(b) for a, b in zip(ids, truth)]


def load_model(name, folder, asked):
    meta = with_timing(json.loads((folder / "meta.json").read_text()), folder)
    relevance = newest("relevance", name)[EXACT]
    agreement = newest("agreement", name)
    ids = rankings(relevance[1], len(asked))
    truth = rankings(agreement[EXACT][1], len(asked))
    agree = overlap(rankings(agreement[HNSW][1], len(asked)), truth)
    own = np.mean([question_scores(i, q["right"])["recall10"] for i, q in zip(ids, asked)])
    if abs(own - relevance[0]["recall"]) > 1e-9:
        raise ValueError(f"{name}: recall {own} here, {relevance[0]['recall']} in jingra")
    if agreement[EXACT][0]["recall"] < 0.999:
        raise ValueError(f"{name}: exact search only matches brute force at {agreement[EXACT][0]['recall']}")
    return {
        "meta": meta, "ids": ids, "agree": agree,
        "exact_check": agreement[EXACT][0]["recall"],
        "agreement": agreement[HNSW][0]["recall"],
        "qps_hnsw": agreement[HNSW][0]["qps"],
        "search_ms_p50_hnsw": agreement[HNSW][0]["client_ms_p50"],
        "search_ms_p99_hnsw": agreement[HNSW][0]["client_ms_p99"],
    }


def load_keywords(asked):
    folder = OUT / "bm25"
    return {
        "meta": json.loads((folder / "meta.json").read_text()),
        "ids": rankings(read_jsonl(folder / "results.jsonl"), len(asked)),
        "agree": None,
    }


def score(found, asked):
    """One result row per model, best nDCG@10 first, with ties to the next model marked."""
    sets = np.array([q["set"] for q in asked])
    draws = resamples(sets)
    rows, per_question = [], {}
    for name, f in found.items():
        each = [question_scores(ids, q["right"]) for ids, q in zip(f["ids"], asked)]
        values = {s: np.array([e[s] for e in each]) for s in SCORES}
        per_question[name] = values["ndcg10"]
        row = {"model": name}
        for s in SCORES:
            row[s] = values[s].mean()
        row["ndcg10_low"], row["ndcg10_high"] = interval(values["ndcg10"], draws)
        for qs in QUESTION_SETS:
            mask = sets == qs
            inside = resamples(sets[mask])
            for s in SCORES:
                row[f"{qs}_{s}"] = values[s][mask].mean()
            row[f"{qs}_ndcg10_low"], row[f"{qs}_ndcg10_high"] = interval(values["ndcg10"][mask], inside)
        rows.append(row)
    rows.sort(key=lambda r: -r["ndcg10"])
    ps = [paired_p(per_question[a["model"]], per_question[b["model"]]) for a, b in zip(rows, rows[1:])]
    for i, p in enumerate(holm(ps) if ps else []):
        d = per_question[rows[i]["model"]] - per_question[rows[i + 1]["model"]]
        rows[i]["next_diff"] = d.mean()
        rows[i]["next_diff_low"], rows[i]["next_diff_high"] = interval(d, draws)
        rows[i]["next_p"] = p
        rows[i]["tied_with_next"] = p >= 0.05
    for i, row in enumerate(rows):
        row["rank"] = i + 1
    return rows


def with_timing(meta, folder):
    """A hosted model's times come only from the shared timing test. In the full run, the models
    got different numbers of articles per call."""
    if meta.get("source") != "hosted":
        return meta
    path = folder / "timing.json"
    found = json.loads(path.read_text()) if path.exists() else {}
    return {**meta, **{k: found.get(k) for k in ["embed_ms_per_article", "embed_ms_per_question"]}}


def add_costs(row, f, memory):
    m = f["meta"]
    for key in ["source", "hf", "revision", "license", "params_m", "dims", "max_tokens", "tokens", "articles_cut",
                "device", "dtype", "embed_ms_per_article", "embed_ms_per_question"]:
        row[key] = m.get(key)
    for key in ["agreement", "exact_check", "qps_hnsw", "search_ms_p50_hnsw", "search_ms_p99_hnsw"]:
        row[key] = f.get(key)
    if m.get("dims"):
        row["vector_bytes"] = 4 * m["dims"]
    seen = memory[row["model"]]
    total = seen["memory"]["total"]
    row["collection_ram_mb"] = (total["ram_bytes"] + total["expected_cache_bytes"]) / 1e6
    row["indexed_vectors"] = seen["indexed_vectors"]


def cell(v, digits=3):
    return "" if v is None else f"{v:.{digits}f}"


def summary(rows, asked):
    lines = [
        "# Results", "",
        "Relevance is scored against expert labels with exact search. Agreement is recall@10 of HNSW",
        "search against exact search on the same vectors. `=` means the model cannot be told apart",
        "from the one below it (paired test, Holm-corrected, 0.05).", "",
        f"Every model answered the same {asked} questions. \"Right article first\" and \"in top 5\" or \"in top 10\" are",
        f"percentages of those {asked} questions.", "",
        "| # | Model | nDCG@10 | 95% interval | Right article first | In top 5 | In top 10 | Recall@10 | MRR | Agreement |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for r in rows:
        tie = " =" if r.get("tied_with_next") else ""
        lines.append(
            f"| {r['rank']}{tie} | {r['model']} | {r['ndcg10']:.3f} | {r['ndcg10_low']:.3f} to {r['ndcg10_high']:.3f} "
            f"| {r['hit1']:.1%} | {r['hit5']:.1%} | {r['hit10']:.1%} | {r['recall10']:.3f} | {r['mrr10']:.3f} "
            f"| {cell(r.get('agreement'), 4)} |")
    lines += ["", "## By question set (nDCG@10)", "", "| Model | Expert-written | Simulated |", "|---|---|---|"]
    for r in rows:
        parts = [f"{r[f'{s}_ndcg10']:.3f} ({r[f'{s}_ndcg10_low']:.3f} to {r[f'{s}_ndcg10_high']:.3f})" for s in QUESTION_SETS]
        lines.append(f"| {r['model']} | {parts[0]} | {parts[1]} |")
    lines += ["", "## Cost", "",
              "Hosted times include the network and are not comparable with local ones. They come from a separate test: "
              "the same 200 articles, 20 per call, and 50 questions, one per call.", "",
              "| Model | Runs | Dimensions | Bytes per vector | Collection MB | Input limit | Articles cut | ms per article | ms per question |",
              "|---|---|---|---|---|---|---|---|---|"]
    for r in rows:
        lines.append(
            f"| {r['model']} | {r['source'] or 'in Qdrant'} | {r['dims'] or ''} | {r.get('vector_bytes', '')} | {r['collection_ram_mb']:.0f} "
            f"| {r['max_tokens'] or 'none'} | {r['articles_cut'] if r['articles_cut'] is not None else 0} "
            f"| {cell(r['embed_ms_per_article'], 2)} | {cell(r['embed_ms_per_question'], 1)} |")
    return "\n".join(lines) + "\n"


def misses(f, asked):
    """Questions where HNSW returned exactly the brute-force top 10, and no right article."""
    return [i for i, q in enumerate(asked)
            if f["agree"] and f["agree"][i] == 1 and not set(f["ids"][i]) & set(q["right"])]


def examples(name, f, asked, docs, count=10):
    rng = np.random.default_rng(1)
    rows = misses(f, asked)
    chosen = sorted(rng.permutation(rows)[:count].tolist())
    link = lambda i: f"[{docs[i]['title'].strip()}]({docs[i]['url']})"
    lines = ["# Perfect agreement, wrong articles", "",
             f"Drawn at random from the {len(rows)} questions where {name}, the best model, returned the same",
             "10 articles with HNSW as with brute force, and none of them was marked as an answer.", ""]
    for n, i in enumerate(chosen, 1):
        q = asked[i]
        lines += [f"## {n}. {' '.join(q['text'].split())}", "",
                  f"Question {q['id']}, {q['set']}. Marked as the answer: " + ", ".join(link(a) for a in q["right"]) + ".", "",
                  "Came back instead:", ""]
        lines += [f"{k}. {link(a)}" for k, a in enumerate(f["ids"][i][:5], 1)] + [""]
    return "\n".join(lines)


def main():
    asked, docs = questions(), articles()
    names = (OUT / "jingra" / "models.txt").read_text().split()
    folders = dict(embedded())
    found = {n: load_model(n, folders[n], asked) for n in names} | {KEYWORDS: load_keywords(asked)}
    memory = json.loads((OUT / "memory.json").read_text())
    rows = score(found, asked)
    for row in rows:
        add_costs(row, found[row["model"]], memory)
    report = OUT / "report"
    report.mkdir(parents=True, exist_ok=True)
    columns = list(dict.fromkeys(["rank", "model"] + [k for r in rows for k in r]))
    with open(report / "results.csv", "w", newline="") as f:
        w = csv.DictWriter(f, columns, lineterminator="\n")
        w.writeheader()
        w.writerows({k: f"{v:.6g}" if isinstance(v, float) else v for k, v in r.items()} for r in rows)
    write_jsonl(report / "rankings.jsonl", [
        {"model": n, "question": i, "ids": ids} for n, f in found.items() for i, ids in enumerate(f["ids"])])
    write_json(report / "bm25.json", found[KEYWORDS]["meta"])
    (report / "summary.md").write_text(summary(rows, len(asked)))
    best = next(r["model"] for r in rows if r["model"] != KEYWORDS)
    (report / "examples.md").write_text(examples(best, found[best], asked, docs))
    charts.write(rows, report)
    print((report / "summary.md").read_text())


if __name__ == "__main__":
    main()
