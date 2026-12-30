"""Paths, the model list, and small file helpers shared by the scripts.

WORK   the work folder (default: work/ next to run.sh). Holds data/ and one folder per profile.
OUT    the profile's folder, WORK/full or WORK/quick. PROFILE picks it (default: full).
"""
import json
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORK = Path(os.environ.get("WORK", ROOT / "work"))
PROFILE = os.environ.get("PROFILE") or "full"
DATA = WORK / "data"
OUT = WORK / PROFILE
HOSTED = WORK / "hosted"  # kept apart from OUT, so a fresh local run never embeds these again
TOP_K = 10
QUICK_MODELS = ["potion-base-8M", "all-MiniLM-L6-v2"]
KEYWORDS = "bm25"
QUESTION_SETS = ["expertwritten", "simulated"]


def models(names=(), file="models.json"):
    """The models in the file, all of them or the ones named. An unknown name is an error."""
    listed = json.loads((ROOT / file).read_text())
    unknown = set(names) - {m["name"] for m in listed}
    if unknown:
        raise SystemExit(f"error: unknown model(s): {', '.join(sorted(unknown))}")
    return [m for m in listed if not names or m["name"] in names]


def hosted_models(names=()):
    return models(names, "hosted.json")


def embedded():
    """Name and vector folder of every finished model, local ones first."""
    found = [(m["name"], OUT / "vectors" / m["name"]) for m in models()]
    if PROFILE != "quick":
        found += [(m["name"], HOSTED / m["name"]) for m in hosted_models()]
    return [(name, folder) for name, folder in found if (folder / "meta.json").exists()]


def read_jsonl(path):
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f]


def write_jsonl(path, rows):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        f.writelines(json.dumps(r, ensure_ascii=False) + "\n" for r in rows)
    tmp.replace(path)


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    tmp.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    tmp.replace(path)


def articles():
    return read_jsonl(DATA / "articles.jsonl")


def questions():
    return read_jsonl(DATA / "questions.jsonl")
