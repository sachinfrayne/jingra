import json
from pathlib import Path

import pytest
import yaml

from common import ConfigError, load_config
from generate_configs import count_settings, param_grid, schema_for, write_all

# In the repository the file sits two levels up; in the prepare container it is mounted at
# /experiment.
_candidates = [Path(__file__).resolve().parents[2] / "experiment.yaml", Path("/experiment/experiment.yaml")]
EXPERIMENT_YAML = next((p for p in _candidates if p.exists()), _candidates[0])


def minimal(**overrides):
    cfg = {
        "qdrant_version": "1.20.3",
        "distance": "cosine",
        "top_k": 10,
        "search": {"hnsw_ef": [32, 64], "oversampling": [1.0, 2.0], "rescore": [True, False]},
        "variants": [
            {"name": "float32", "group": "baseline"},
            {"name": "turbo-4bit", "group": "turbo", "quantization": {"turbo": {"bits": "bits4"}}},
            {"name": "float16", "group": "datatype", "datatype": "float16"},
        ],
    }
    cfg.update(overrides)
    return cfg


def write_yaml(tmp_path, cfg):
    path = tmp_path / "experiment.yaml"
    path.write_text(yaml.safe_dump(cfg))
    return path


def test_the_shipped_experiment_yaml_is_valid():
    cfg = load_config(EXPERIMENT_YAML)
    names = [v["name"] for v in cfg["variants"]]
    assert "float32" in names and len(names) == len(set(names))
    quick = load_config(EXPERIMENT_YAML, quick=True)
    assert 0 < len(quick["variants"]) < len(names)


def test_defaults_fill_in_optional_settings(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    assert cfg["data"] == {"folder": "data", "id_field": "id", "vector_field": "vector"}
    assert cfg["hnsw"] == {"m": 16, "ef_construct": 100}
    assert cfg["workers"] >= 1


@pytest.mark.parametrize(
    "bad, message",
    [
        ({"distance": "manhattan"}, "distance"),
        ({"top_k": 0}, "top_k"),
        ({"variants": []}, "variant"),
        ({"variants": [{"name": "a"}, {"name": "a"}]}, "duplicate"),
        ({"variants": [{"name": "has space"}]}, "name"),
        ({"variants": [{"name": "x", "quantisation": {}}]}, "unknown key"),
        ({"search": {"hnsw_ef": []}}, "hnsw_ef"),
    ],
)
def test_invalid_configs_are_rejected_with_a_clear_message(tmp_path, bad, message):
    with pytest.raises(ConfigError, match=message):
        load_config(write_yaml(tmp_path, minimal(**bad)))


def test_unquantized_variants_only_sweep_hnsw_ef(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    grid = param_grid(cfg["variants"][0], cfg)
    assert grid == [{"size": 10, "hnsw_ef": 32}, {"size": 10, "hnsw_ef": 64}]


def test_quantized_variants_skip_oversampling_without_rescoring(tmp_path):
    # Oversampling only matters when results are rescored, so (rescore=false, oversampling>1)
    # would just repeat the rescore=false point.
    cfg = load_config(write_yaml(tmp_path, minimal()))
    grid = param_grid(cfg["variants"][1], cfg)
    combos = {(p["hnsw_ef"], p["oversampling"], p["rescore"]) for p in grid}
    assert combos == {
        (32, 1.0, True), (32, 2.0, True), (32, 1.0, False),
        (64, 1.0, True), (64, 2.0, True), (64, 1.0, False),
    }
    assert len(grid) == len(combos)


def test_schema_copies_quantization_and_datatype_verbatim():
    hnsw = {"m": 16, "ef_construct": 100}
    turbo = schema_for({"name": "t", "quantization": {"turbo": {"bits": "bits2"}}}, 1536, "cosine", hnsw)
    assert turbo["template"]["quantization_config"] == {"turbo": {"bits": "bits2"}}
    assert turbo["template"]["vectors"] == {"size": 1536, "distance": "Cosine"}
    assert turbo["template"]["hnsw_config"] == hnsw

    half = schema_for({"name": "h", "datatype": "turbo8"}, 8, "euclid", hnsw)
    assert half["template"]["vectors"] == {"size": 8, "distance": "Euclid", "datatype": "turbo8"}
    assert "quantization_config" not in half["template"]


def test_write_all_produces_steps_configs_and_reports(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    write_all(cfg, dims=4, work=tmp_path / "work")

    work = tmp_path / "work"
    steps = (work / "steps.txt").read_text().split("\n")
    steps = [s for s in steps if s]
    # The plain float32 variant is loaded, benched, then the exact-search sanity check runs
    # against the same collection before any other variant replaces it.
    assert steps[:3] == ["load configs/float32.yaml", "bench configs/float32.yaml", "check configs/float32-exact.yaml"]
    assert "load configs/turbo-4bit.yaml" in steps and steps[-1].startswith("report ")

    jingra = yaml.safe_load((work / "configs/turbo-4bit.yaml").read_text())
    dataset = jingra["datasets"]["turbo-4bit"]
    assert dataset["index_name"] == "experiment"
    assert dataset["schema_name"] == "turbo-4bit"
    assert len(dataset["param_groups"]["recall@10"]) == 6

    schema = json.loads((work / "jingra-config/schemas/turbo-4bit.json").read_text())
    assert schema["template"]["quantization_config"] == {"turbo": {"bits": "bits4"}}

    overview = yaml.safe_load((work / "configs/report-overview.yaml").read_text())["report"]
    assert set(overview["datasets"]) == {"float32", "turbo-4bit", "float16"}
    turbo = yaml.safe_load((work / "configs/report-turbo.yaml").read_text())["report"]
    assert set(turbo["datasets"]) == {"float32", "turbo-4bit"}, "every family chart keeps the float32 baseline"


def test_with_user_labels_exact_search_is_reported_as_a_ceiling_not_enforced(tmp_path):
    # Human relevance labels are not the exact nearest neighbors, so exact search will not reach
    # recall 1.0 against them; that must not stop the run.
    cfg = load_config(write_yaml(tmp_path, minimal()))
    write_all(cfg, dims=4, work=tmp_path / "work", golden_source="user")
    steps = [s for s in (tmp_path / "work/steps.txt").read_text().split("\n") if s]
    assert "ceiling configs/float32-exact.yaml" in steps
    assert not any(s.startswith("check ") for s in steps)


def test_without_a_plain_variant_the_sanity_check_loads_its_own_collection(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal(variants=[{"name": "q", "quantization": {"scalar": {"type": "int8"}}}])))
    write_all(cfg, dims=4, work=tmp_path / "work")
    steps = [s for s in (tmp_path / "work/steps.txt").read_text().split("\n") if s]
    assert steps[:2] == ["load configs/float32-exact.yaml", "check configs/float32-exact.yaml"]


def test_count_settings_is_the_sum_of_every_variants_grid(tmp_path):
    cfg = load_config(write_yaml(tmp_path, minimal()))
    expected = sum(len(param_grid(v, cfg)) for v in cfg["variants"])
    # float32 and float16 (a storage type, no quantization) sweep only hnsw_ef: 2 each.
    # scalar sweeps hnsw_ef x (rescore on with 2 oversampling values, rescore off): 3 per hnsw_ef.
    assert count_settings(cfg) == expected == 2 + 6 + 2
