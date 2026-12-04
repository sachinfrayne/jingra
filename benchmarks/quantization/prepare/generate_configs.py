"""Turns experiment.yaml into everything jingra needs for one run.

Writes, under the work folder:
  jingra-config/schemas/<variant>.json   Qdrant collection settings per variant
  jingra-config/queries/*.json           query templates (search sweep and exact search)
  configs/<variant>.yaml                 one jingra config per variant (load + bench)
  configs/report-*.yaml                  overview chart, one chart per group, sanity check
  steps.txt                              the ordered actions bench.sh executes
  variants.json                          what summarize.py needs to label the results
"""

import copy
import json
from pathlib import Path

import yaml

from common import DISTANCES

INDEX_NAME = "experiment"
RUN_ID = "quantization-experiment"
EXACT_NAME = "float32-exact"
GROUP_TITLES = {
    "turbo": "TurboQuant",
    "binary": "Binary quantization",
    "scalar": "Scalar quantization",
    "product": "Product quantization",
    "datatype": "Storage datatypes",
}


def is_plain(variant):
    """Full-precision float32 with no quantization: the reference every chart includes."""
    return "quantization" not in variant and "datatype" not in variant


def param_grid(variant, cfg):
    """The query settings to sweep for one variant.

    Variants without quantization sweep only hnsw_ef. Quantized variants also sweep rescore
    and oversampling, but oversampling only matters when results are rescored, so without
    rescoring a single (lowest) oversampling value is used.
    """
    k = cfg["top_k"]
    search = cfg["search"]
    if "quantization" not in variant:
        return [{"size": k, "hnsw_ef": ef} for ef in search["hnsw_ef"]]
    grid, seen = [], set()
    for ef in search["hnsw_ef"]:
        for rescore in search["rescore"]:
            for oversampling in search["oversampling"] if rescore else [min(search["oversampling"])]:
                key = (ef, float(oversampling), rescore)
                if key not in seen:
                    seen.add(key)
                    grid.append({"size": k, "hnsw_ef": ef, "oversampling": float(oversampling), "rescore": rescore})
    return grid


def count_settings(cfg):
    """How many measured settings a run sweeps, across all variants."""
    return sum(len(param_grid(v, cfg)) for v in cfg["variants"])


def schema_for(variant, dims, distance, hnsw):
    vectors = {"size": dims, "distance": DISTANCES[distance]}
    if "datatype" in variant:
        vectors["datatype"] = variant["datatype"]
    template = {
        "vectors": vectors,
        "hnsw_config": dict(hnsw),
        # Build the HNSW index even for small collections (the default threshold is 10 MB of
        # vectors per segment), otherwise small experiments would be plain full scans.
        "optimizers_config": {"indexing_threshold": 1},
    }
    if "quantization" in variant:
        template["quantization_config"] = copy.deepcopy(variant["quantization"])
    return {"template": template}


SEARCH_QUERY = {
    "template": {
        "vector": "{{query_vector}}",
        "limit": "{{size}}",
        "params": {
            "hnsw_ef": "{{hnsw_ef}}",
            "quantization": {"rescore": "{{rescore}}", "oversampling": "{{oversampling}}"},
        },
    }
}
EXACT_QUERY = {"template": {"vector": "{{query_vector}}", "limit": "{{size}}", "params": {"exact": True}}}


def _jingra_config(name, query_name, grid, cfg, container_work, rounds=None):
    rounds = rounds or cfg["rounds"]
    return {
        "engine": "qdrant",
        "qdrant": {"url_env": "QDRANT_URL", "vector_field": "vector"},
        "dataset": name,
        "datasets": {
            name: {
                "type": "vector",
                "index_name": INDEX_NAME,
                "schema_name": name,
                "query_name": query_name,
                "path": {
                    "data_path": f"{container_work}/prepared/data.parquet",
                    "queries_path": f"{container_work}/prepared/queries.parquet",
                },
                "data_mapping": {"id_field": "id"},
                "queries_mapping": {"query_vector_field": "vector", "ground_truth_field": "ground_truth"},
                "param_groups": {f"recall@{cfg['top_k']}": grid},
            }
        },
        "load": {
            "threads": 4,
            "batch_size": 256,
            "queue_capacity": 8,
            "await_index_ready": True,
            "index_ready_timeout_seconds": 3600,
        },
        "evaluation": {
            "warmup_workers": cfg["workers"],
            "measurement_workers": cfg["workers"],
            "warmup_rounds": rounds["warmup"],
            "measurement_rounds": rounds["measured"],
            "run_id": RUN_ID,
        },
        "output": {"results_uri": f"file://{container_work}/results", "per_query_metrics": False},
    }


def _report_config(name, datasets, title, container_work, plots=True):
    return {
        "report": {
            "run_id": RUN_ID,
            "engines": ["qdrant"],
            "datasets": datasets,
            "title": title,
            "results_uri": f"file://{container_work}/results",
            "output_directory": f"{container_work}/report/{name}",
            "latency_metrics": ["latency_p99"],
            "generate_plots": plots,
        }
    }


def write_all(cfg, dims, work, container_work="/work", golden_source="computed"):
    work = Path(work)
    schemas = work / "jingra-config" / "schemas"
    queries = work / "jingra-config" / "queries"
    configs = work / "configs"
    for d in (schemas, queries, configs):
        d.mkdir(parents=True, exist_ok=True)

    def dump_yaml(path, data):
        path.write_text(yaml.safe_dump(data, sort_keys=False))

    (queries / "search.json").write_text(json.dumps(SEARCH_QUERY, indent=2))
    (queries / "exact.json").write_text(json.dumps(EXACT_QUERY, indent=2))

    variants = cfg["variants"]
    for v in variants:
        name = v["name"]
        (schemas / f"{name}.json").write_text(json.dumps(schema_for(v, dims, cfg["distance"], cfg["hnsw"]), indent=2))
        dump_yaml(configs / f"{name}.yaml", _jingra_config(name, "search", param_grid(v, cfg), cfg, container_work))

    # Sanity check: exact search on plain float32 vectors must reproduce the golden answers.
    (schemas / f"{EXACT_NAME}.json").write_text(
        json.dumps(schema_for({"name": EXACT_NAME}, dims, cfg["distance"], cfg["hnsw"]), indent=2)
    )
    dump_yaml(
        configs / f"{EXACT_NAME}.yaml",
        _jingra_config(EXACT_NAME, "exact", [{"size": cfg["top_k"]}], cfg, container_work, {"warmup": 0, "measured": 1}),
    )

    # With computed golden answers, exact search must reproduce them (a strict check). With the
    # user's own labels it cannot be expected to, so it is only reported, as the ceiling every
    # variant is measured against.
    exact_action = "ceiling" if golden_source == "user" else "check"
    steps = []
    plain = next((v for v in variants if is_plain(v)), None)
    if plain is None:
        steps += [f"load configs/{EXACT_NAME}.yaml", f"{exact_action} configs/{EXACT_NAME}.yaml"]
    ordered = ([plain] if plain else []) + [v for v in variants if v is not plain]
    for v in ordered:
        steps += [f"load configs/{v['name']}.yaml", f"bench configs/{v['name']}.yaml"]
        if v is plain:
            steps.append(f"{exact_action} configs/{EXACT_NAME}.yaml")

    dump_yaml(configs / "report-sanity.yaml", _report_config("sanity", [EXACT_NAME], "Exact search check", container_work, plots=False))
    names = [v["name"] for v in variants]
    dump_yaml(configs / "report-overview.yaml", _report_config("overview", names, "All variants", container_work))
    steps.append("report configs/report-overview.yaml")

    baseline = [v["name"] for v in variants if is_plain(v)]
    groups = []
    for v in variants:
        group = v.get("group") or "other"
        if not is_plain(v) and group not in groups:
            groups.append(group)
    for group in groups:
        members = [v["name"] for v in variants if (v.get("group") or "other") == group and not is_plain(v)]
        title = GROUP_TITLES.get(group, group)
        dump_yaml(configs / f"report-{group}.yaml", _report_config(group, baseline + members, title, container_work))
        steps.append(f"report configs/report-{group}.yaml")

    (work / "steps.txt").write_text("\n".join(steps) + "\n")
    (work / "variants.json").write_text(
        json.dumps({"dims": dims, "top_k": cfg["top_k"], "target_recall": cfg["summary"]["target_recall"], "variants": variants}, indent=2)
    )
    return steps
