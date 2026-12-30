"""Was a miss really wrong? A sheet for a person to judge, without naming the model.

    judge.py sheet            writes OUT/judge/sheet.html and OUT/judge/key.json
    judge.py score FILE       scores the answers file that the sheet saves

The sheet shows 60 question and article pairs: the first result for 50 random questions where the
best model's first result was not marked as an answer, and 10 pairs that experts did mark, mixed
in so that the sheet does not give away which are misses. The key says which is which.
"""
import csv
import html
import json
import sys

import numpy as np

from common import KEYWORDS, OUT, articles, questions, read_jsonl, write_json

MISSES, CONTROLS, SEED = 50, 10, 7


def pick(ids, asked, misses=MISSES, controls=CONTROLS, seed=SEED):
    """Shuffled pairs of (question, article, is_miss), one per question."""
    rng = np.random.default_rng(seed)
    wrong = [i for i, q in enumerate(asked) if ids[i][0] not in q["right"]]
    chosen = rng.permutation(wrong)[:misses].tolist()
    rest = [i for i in range(len(asked)) if i not in set(chosen)]
    known = rng.permutation(rest)[:controls].tolist()
    pairs = [(i, ids[i][0], True) for i in chosen] + [(i, asked[i]["right"][0], False) for i in known]
    return [pairs[k] for k in rng.permutation(len(pairs))]


PAGE = """<!doctype html><meta charset="utf-8"><title>Does this article answer the question?</title>
<style>body{font:16px/1.5 system-ui;max-width:820px;margin:2rem auto;padding:0 1rem;color:#191919}
section{border-top:1px solid #ddd;padding:1.2rem 0}pre{white-space:pre-wrap;font:inherit;background:#f6f6f6;
padding:1rem;max-height:20rem;overflow:auto}label{margin-right:1.5rem}#bar{position:sticky;top:0;background:#fff;
padding:.8rem 0;border-bottom:1px solid #ddd}</style>
<h1>Does this article answer the question?</h1>
<p>Yes: someone who asked this would get their answer here. Partly: related and useful, but the answer is not
all there. No: it does not help. Answers are kept in this browser until you save them.</p>
<div id="bar"><span id="count"></span> <button id="save">Save answers</button></div>
@@ROWS@@
<script>
const kept = JSON.parse(localStorage.getItem("judge") || "{}");
const show = () => count.textContent = Object.keys(kept).length + " of @@N@@ judged";
document.querySelectorAll("input").forEach(i => { i.checked = kept[i.name] === i.value;
  i.onchange = () => { kept[i.name] = i.value; localStorage.setItem("judge", JSON.stringify(kept)); show(); }; });
save.onclick = () => { const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob([JSON.stringify(kept, null, 2)])); a.download = "answers.json"; a.click(); };
show();
</script>
"""


def sheet():
    with open(OUT / "report" / "results.csv") as f:
        best = next(r["model"] for r in csv.DictReader(f) if r["model"] != KEYWORDS)
    ids = {r["question"]: r["ids"] for r in read_jsonl(OUT / "report" / "rankings.jsonl") if r["model"] == best}
    asked, docs = questions(), articles()
    pairs = pick([ids[i] for i in range(len(asked))], asked)
    rows = []
    for n, (q, a, _) in enumerate(pairs, 1):
        options = " ".join(f'<label><input type="radio" name="{n}" value="{v}"> {v.title()}</label>' for v in ["yes", "partly", "no"])
        rows.append(f"<section><h3>{n}. {html.escape(asked[q]['text'])}</h3><p><a href=\"{html.escape(docs[a]['url'])}\">"
                    f"{html.escape(docs[a]['title'])}</a></p><pre>{html.escape(docs[a]['text'])}</pre>{options}</section>")
    folder = OUT / "judge"
    folder.mkdir(parents=True, exist_ok=True)
    (folder / "sheet.html").write_text(PAGE.replace("@@N@@", str(len(pairs))).replace("@@ROWS@@", "\n".join(rows)))
    write_json(folder / "key.json", {"model": best, "pairs": {
        str(n): {"question": q, "article": a, "miss": m} for n, (q, a, m) in enumerate(pairs, 1)}})
    print(f"wrote {folder / 'sheet.html'}")


def tally(key, answers):
    """Counts of each answer, for the misses and for the known answers."""
    out = {"misses": {}, "known_answers": {}}
    for n, p in key["pairs"].items():
        group = out["misses" if p["miss"] else "known_answers"]
        v = answers.get(n, "not judged")
        group[v] = group.get(v, 0) + 1
    return out


if __name__ == "__main__":
    if sys.argv[1:] == ["sheet"]:
        sheet()
    elif len(sys.argv) == 3 and sys.argv[1] == "score":
        found = tally(json.loads((OUT / "judge" / "key.json").read_text()), json.loads(open(sys.argv[2]).read()))
        write_json(OUT / "judge" / "result.json", found)
        print(json.dumps(found, indent=2))
    else:
        raise SystemExit(__doc__)
