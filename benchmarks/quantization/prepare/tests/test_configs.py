from pathlib import Path

import pytest
import yaml

from common import EXACT_BUILD, ConfigError, load_config
from jingra_files import count_settings, experiment, sanity, settings_for, write_all

# In the repository the file sits two levels up; in the prepare container it is mounted at
# /experiment.
_candidates = [Path(__file__).resolve().parents[2] / "experiment.yaml", Path("/experiment/experiment.yaml")]
EXPERIMENT_YAML = next((p for p in _candidates if p.exists()), _candidates[0])

# Keys of a jingra experiment file (SPEC.md section 2). jingra rejects any other key.
JINGRA_TOP = {"name", "qdrant", "distance", "top_k", "corpus", "queries", "hnsw", "builds", "sweep",
              "ingest", "measure", "results", "report", "profiles"}
JINGRA_BUILD = {"name", "group", "hnsw", "quantization", "datatype", "on_disk", "collection"}
JINGRA_QUERIES = {"path", "id", "vector", "truth", "truth_file", "limit"}


def minimal(**overrides):
    cfg = {
        "name": "quant",
        "qdrant": {"version": "1.20.3"},
        "distance": "cosine",
        "top_k": 10,
        "sweep": {"hnsw_ef": [32, 64], "oversampling": [1.0, 2.0], "rescore": [True, False]},
        "builds": [
            {"name": "float32", "group": "baseline"},
            {"name": "turbo-4bit", "group": "turbo", "quantization": {"turbo": {"bits": "bits4"}}},
            {"name": "float16", "group": "datatype", "datatype": "float16"},
        ],
        "profiles": {"quick": {"builds": ["turbo-4bit"], "sweep": {"hnsw_ef": [32]}, "measure": {"rounds": 1}}},
    }
    cfg.update(overrides)
    return cfg


def write_yaml(tmp_path, cfg):
    path = tmp_path / "experiment.yaml"
    path.write_text(yaml.safe_dump(cfg))
    return path


def test_the_shipped_experiment_yaml_is_valid():
    cfg = load_config(EXPERIMENT_YAML)
    names = [b["name"] for b in cfg["builds"]]
    assert "float32" in names and len(names) == len(set(names))
    quick = load_config(EXPERIMENT_YAML, profile="quick")
    assert 0 < len(quick["builds"]) < len(names)
    assert quick["measure"]["rounds"] < cfg["measure"]["rounds"]


def test_the_shipped_qdrant_version_is_where_run_sh_reads_it():
    assert load_config(EXPERIMENT_YAML)["qdrant"]["version"]


def test_defaults_fill_in_optional_settings(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    assert cfg["corpus"] == {"path": "data", "id": "id", "vector": "vector"}
    assert cfg["golden"] == {"path": "golden"}
    assert cfg["hnsw"] == {"m": 16, "ef_construct": 100}
    assert cfg["measure"]["workers"] >= 1


@pytest.mark.parametrize(
    "bad, message",
    [
        ({"distance": "hamming"}, "distance"),
        ({"top_k": 0}, "top_k"),
        ({"top_k": [10, 100]}, "top_k"),
        ({"builds": []}, "build"),
        ({"builds": [{"name": "a"}, {"name": "a"}]}, "duplicate"),
        ({"builds": [{"name": "has space"}]}, "name"),
        ({"builds": [{"name": "x", "quantisation": {}}]}, "unknown key"),
        ({"builds": [{"name": EXACT_BUILD}]}, "reserved"),
        ({"sweep": {"hnsw_ef": []}}, "hnsw_ef"),
        ({"sweep": {"ef": [1]}}, "unknown key"),
        ({"variants": []}, "unknown setting"),
        ({"profiles": {"quick": {"builds": ["nope"]}}}, "unknown builds"),
        ({"name": "has space"}, "name"),
    ],
)
def test_invalid_configs_are_rejected_with_a_clear_message(tmp_path, bad, message):
    with pytest.raises(ConfigError, match=message):
        load_config(write_yaml(tmp_path, minimal(**bad)))


def test_a_profile_trims_builds_replaces_sweep_keys_and_merges_measure(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()), profile="quick")
    assert [b["name"] for b in cfg["builds"]] == ["turbo-4bit"]
    assert cfg["sweep"] == {"hnsw_ef": [32], "oversampling": [1.0, 2.0], "rescore": [True, False]}
    assert cfg["measure"]["rounds"] == 1 and cfg["measure"]["workers"] == 4


def test_an_unknown_profile_is_an_error(tmp_path):
    with pytest.raises(ConfigError, match="not defined"):
        load_config(write_yaml(tmp_path, minimal()), profile="fast")


def test_unquantized_builds_only_sweep_hnsw_ef(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    assert settings_for(cfg["builds"][0], cfg["sweep"]) == [{"hnsw_ef": 32}, {"hnsw_ef": 64}]


def test_quantized_builds_drop_oversampling_without_rescoring(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    grid = settings_for(cfg["builds"][1], cfg["sweep"])
    combos = {(s["hnsw_ef"], s.get("oversampling"), s["rescore"]) for s in grid}
    assert combos == {
        (32, 1.0, True), (32, 2.0, True), (32, None, False),
        (64, 1.0, True), (64, 2.0, True), (64, None, False),
    }
    assert len(grid) == len(combos)


def test_exact_makes_hnsw_ef_irrelevant():
    assert settings_for({"name": "f"}, {"hnsw_ef": [16, 32], "exact": [True]}) == [{"exact": True}]


def test_count_settings_is_the_sum_over_builds(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    # float32 and float16 (a storage type, no quantization) sweep only hnsw_ef: 2 each.
    # turbo sweeps hnsw_ef x (rescore on with 2 oversampling values, rescore off): 3 per hnsw_ef.
    assert count_settings(cfg) == 2 + 6 + 2


def test_experiment_file_is_a_valid_jingra_file_over_the_prepared_files(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    doc = experiment(cfg)
    assert set(doc) <= JINGRA_TOP
    assert all(set(b) <= JINGRA_BUILD for b in doc["builds"])
    assert set(doc["queries"]) <= JINGRA_QUERIES
    assert doc["corpus"] == {"path": "prepared/data.parquet", "id": "id", "vector": "vector"}
    assert doc["queries"]["truth"] == "truth"
    assert doc["qdrant"] == {"collection_prefix": "jingra", "version": "1.20.3"}
    assert doc["results"] == "file://./results"
    assert doc["report"]["out"] == "./report/jingra"
    turbo = doc["builds"][1]
    assert turbo["quantization"] == {"turbo": {"bits": "bits4"}}, "quantization goes to Qdrant unchanged"
    assert turbo["collection"]["optimizers_config"]["indexing_threshold"] == 1
    assert doc["profiles"]["quick"]["builds"] == ["turbo-4bit"]


def test_a_builds_own_collection_settings_win_over_the_forced_index(tmp_path):
    builds = [{"name": "f", "collection": {"optimizers_config": {"indexing_threshold": 20000}, "shard_number": 2}}]
    doc = experiment(load_config(write_yaml(tmp_path, minimal(builds=builds, profiles={}))))
    assert doc["builds"][0]["collection"] == {"optimizers_config": {"indexing_threshold": 20000}, "shard_number": 2}


def test_sanity_measures_the_plain_build_already_loaded(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    doc, command = sanity(cfg)
    assert command == "measure", "no re-ingest: the main run loaded this collection"
    main = experiment(cfg)
    # Collection names are <prefix>-<name>-<build>: all three must match the main file.
    assert doc["name"] == main["name"] and doc["qdrant"]["collection_prefix"] == main["qdrant"]["collection_prefix"]
    assert [b["name"] for b in doc["builds"]] == ["float32"]
    assert doc["corpus"] == main["corpus"] and doc["queries"] == main["queries"]
    assert doc["sweep"] == {"exact": [True]}
    assert doc["report"] == {"out": "./report/sanity", "charts": False}
    assert "profiles" not in doc


def test_without_a_plain_build_the_sanity_check_loads_its_own_collection(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()), profile="quick")
    doc, command = sanity(cfg)
    assert command == "run"
    assert [b["name"] for b in doc["builds"]] == [EXACT_BUILD]


def test_write_all_writes_jingra_files_and_bench_env(tmp_path):
    full = load_config(write_yaml(tmp_path, minimal()))
    cfg = load_config(tmp_path / "experiment.yaml", profile="quick")
    work = tmp_path / "work"
    write_all(cfg, 4, work, {"data": 10, "queries": 2}, "computed", profile="quick", full_cfg=full)

    main = yaml.safe_load((work / "experiment.yaml").read_text())
    assert [b["name"] for b in main["builds"]] == ["float32", "turbo-4bit", "float16"], "jingra applies --profile"
    env = dict(line.split("=", 1) for line in (work / "bench.env").read_text().splitlines() if "=" in line)
    assert env == {"RUN_NAME": "quant", "PROFILE": "quick", "SANITY_COMMAND": "run", "SANITY_MODE": "check"}
    assert (work / "sanity.yaml").exists() and (work / "benchmark.json").exists()


def test_with_user_labels_exact_search_is_reported_as_a_ceiling_not_enforced(tmp_path):
    # Human relevance labels are not the exact nearest neighbors, so exact search will not reach
    # recall 1.0 against them; that must not stop the run.
    cfg = load_config(write_yaml(tmp_path, minimal()))
    write_all(cfg, 4, tmp_path / "work", {"data": 10, "queries": 2}, "user")
    assert "SANITY_MODE=ceiling" in (tmp_path / "work/bench.env").read_text()
