"""Writes the files jingra and bench.sh read, under the work folder:

  experiment.yaml   the jingra experiment: every build and the sweep, over the prepared files
  sanity.yaml       exact search on plain float32 vectors, checked against the golden answers
  bench.env         a few shell variables for bench.sh (run name, how to do the sanity check)
  benchmark.json    what summarize.py needs to label the results

Paths in the jingra files are relative to the work folder, so they work wherever it is
mounted.
"""

import copy
import itertools
import json
import shlex
from pathlib import Path

import yaml

from common import EXACT_BUILD, is_plain

COLLECTION_PREFIX = "jingra"
CORPUS = {"path": "prepared/data.parquet", "id": "id", "vector": "vector"}
QUERIES = {"path": "prepared/queries.parquet", "id": "id", "vector": "vector", "truth": "truth"}
# Build the HNSW index even for small collections (the default threshold is 10 MB of vectors
# per segment), otherwise small experiments would be plain full scans.
FORCE_INDEX = {"optimizers_config": {"indexing_threshold": 1}}
PLAIN_SWEEP_KEYS = {"hnsw_ef", "exact", "indexed_only"}
HEADER = "# Written by prepare.py from ../experiment.yaml. Edit that file, not this one.\n"


def _deep_merge(base, extra):
    out = copy.deepcopy(base)
    for key, value in extra.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _deep_merge(out[key], value)
        else:
            out[key] = copy.deepcopy(value)
    return out


def jingra_build(build):
    """One build as jingra reads it: the user's keys unchanged, plus the forced indexing
    threshold unless the build sets its own."""
    out = copy.deepcopy(build)
    out["collection"] = _deep_merge(FORCE_INDEX, build.get("collection") or {})
    return out


def settings_for(build, sweep):
    """The settings jingra measures for one build (SPEC 2.1), as dicts.

    Builds without quantization use only hnsw_ef, exact and indexed_only. oversampling counts
    only with rescore true. exact true makes hnsw_ef irrelevant.
    """
    keys = sorted(k for k in sweep if "quantization" in build or k in PLAIN_SWEEP_KEYS)
    seen, out = set(), []
    for combo in itertools.product(*(sweep[k] for k in keys)):
        s = dict(zip(keys, combo))
        if s.get("rescore") is False:
            s.pop("oversampling", None)
        if s.get("exact") is True:
            s.pop("hnsw_ef", None)
        key = tuple(sorted(s.items()))
        if key not in seen:
            seen.add(key)
            out.append(s)
    return out


def count_settings(cfg):
    """How many settings a run measures, across all selected builds."""
    return sum(len(settings_for(b, cfg["sweep"])) for b in cfg["builds"])


def experiment(cfg, full_cfg=None):
    """The jingra experiment file. `full_cfg` is the config before any profile was applied:
    jingra gets every build and the profiles, and applies --profile itself."""
    src = full_cfg or cfg
    qdrant = {"collection_prefix": COLLECTION_PREFIX, **src["qdrant"]}
    if "version" in qdrant:
        # `version: 1.21` reads as a number in YAML; jingra compares it as text.
        qdrant["version"] = str(qdrant["version"])
    doc = {
        "name": src["name"],
        "qdrant": qdrant,
        "distance": src["distance"],
        "top_k": src["top_k"],
        "corpus": dict(CORPUS),
        "queries": dict(QUERIES),
        "hnsw": copy.deepcopy(src["hnsw"]),
        "builds": [jingra_build(b) for b in src["builds"]],
        "sweep": copy.deepcopy(src["sweep"]),
    }
    if src.get("ingest"):
        doc["ingest"] = copy.deepcopy(src["ingest"])
    doc["measure"] = copy.deepcopy(src["measure"])
    doc["results"] = "file://./results"
    doc["report"] = {**copy.deepcopy(src["report"]), "out": "./report/jingra"}
    if src.get("profiles"):
        doc["profiles"] = copy.deepcopy(src["profiles"])
    return doc


def sanity(cfg):
    """Exact search on plain float32 vectors. Returns (experiment, command): with a plain build
    among the selected builds, the sanity file names the same build, so it hits the collection
    `jingra run` already loaded (<prefix>-<name>-<build>) and `jingra measure` is enough.
    Without one, it gets its own build and `jingra run` loads it."""
    plain = next((b for b in cfg["builds"] if is_plain(b)), None)
    if plain is not None:
        build, command = jingra_build(plain), "measure"
    else:
        build, command = jingra_build({"name": EXACT_BUILD}), "run"
    build.pop("group", None)
    doc = experiment(cfg)
    doc.pop("profiles", None)
    doc.pop("ingest", None)
    doc["builds"] = [build]
    doc["sweep"] = {"exact": [True]}
    doc["measure"] = {"workers": cfg["measure"]["workers"], "warmup": 0, "rounds": 1}
    doc["report"] = {"out": "./report/sanity", "charts": False}
    return doc, command


def write_all(cfg, dims, work, counts, golden_source, profile=None, full_cfg=None):
    """Writes every file; returns the sanity command ("measure" or "run")."""
    work = Path(work)
    work.mkdir(parents=True, exist_ok=True)

    def dump(path, data):
        path.write_text(HEADER + yaml.safe_dump(data, sort_keys=False))

    dump(work / "experiment.yaml", experiment(cfg, full_cfg))
    sanity_doc, command = sanity(cfg)
    dump(work / "sanity.yaml", sanity_doc)

    # With computed golden answers, exact search must reproduce them (a strict check). With your
    # own labels it cannot be expected to, so the result is only reported, as the ceiling.
    env = {
        "RUN_NAME": cfg["name"],
        "PROFILE": profile or "",
        "SANITY_COMMAND": command,
        "SANITY_MODE": "ceiling" if golden_source == "user" else "check",
    }
    (work / "bench.env").write_text(
        "# Written by prepare.py for bench.sh.\n" + "".join(f"{k}={shlex.quote(v)}\n" for k, v in env.items())
    )
    meta = {
        "name": cfg["name"],
        "profile": profile,
        "dims": dims,
        "top_k": cfg["top_k"],
        "target_recall": cfg["report"]["target_recall"],
        "builds": cfg["builds"],
        "counts": {**counts, "golden_source": golden_source},
    }
    (work / "benchmark.json").write_text(json.dumps(meta, indent=2) + "\n")
    return command
