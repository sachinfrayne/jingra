"""Loads and validates experiment.yaml, filling in defaults.

Validation errors name the setting at fault, because the config is meant to be edited by hand
(or by an AI assistant) and a precise message is the fastest fix.
"""

import copy
import re
from pathlib import Path

import yaml

DISTANCES = {"cosine": "Cosine", "dot": "Dot", "euclid": "Euclid"}
VARIANT_KEYS = {"name", "group", "quantization", "datatype"}
NAME_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")

DEFAULTS = {
    "distance": "cosine",
    "top_k": 10,
    "data": {"folder": "data", "id_field": "id", "vector_field": "vector"},
    "queries": {"folder": "queries", "id_field": "id", "vector_field": "vector"},
    "golden": {"folder": "golden"},
    "hnsw": {"m": 16, "ef_construct": 100},
    "search": {"hnsw_ef": [16, 32, 64, 128, 256], "oversampling": [1.0, 2.0, 4.0], "rescore": [True, False]},
    "workers": 4,
    "rounds": {"warmup": 1, "measured": 3},
    "summary": {"target_recall": 0.95},
}


class ConfigError(ValueError):
    """experiment.yaml is missing something or has an invalid value."""


def _merge(defaults, given):
    out = copy.deepcopy(defaults)
    for key, value in (given or {}).items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _merge(out[key], value)
        else:
            out[key] = value
    return out


def load_config(path, quick=False):
    path = Path(path)
    try:
        raw = yaml.safe_load(path.read_text()) or {}
    except yaml.YAMLError as e:
        raise ConfigError(f"{path} is not valid YAML: {e}") from e
    if not isinstance(raw, dict):
        raise ConfigError(f"{path} must be a mapping of settings")

    cfg = _merge(DEFAULTS, {k: v for k, v in raw.items() if k != "quick"})
    if quick:
        cfg = _apply_quick(cfg, raw.get("quick") or {})
    _validate(cfg)
    return cfg


def _apply_quick(cfg, quick):
    """The `quick:` section trims variants and sweep values for a fast smoke run."""
    cfg = copy.deepcopy(cfg)
    wanted = quick.get("variants")
    if wanted:
        known = {v.get("name") for v in cfg.get("variants") or []}
        missing = [w for w in wanted if w not in known]
        if missing:
            raise ConfigError(f"quick.variants names unknown variants: {missing}")
        cfg["variants"] = [v for v in cfg["variants"] if v.get("name") in wanted]
    for key in ("hnsw_ef", "oversampling", "rescore"):
        if key in quick:
            cfg["search"][key] = quick[key]
    if "measured_rounds" in quick:
        cfg["rounds"]["measured"] = quick["measured_rounds"]
    return cfg


def _validate(cfg):
    if cfg["distance"] not in DISTANCES:
        raise ConfigError(f"distance must be one of {sorted(DISTANCES)}, got {cfg['distance']!r}")
    if not isinstance(cfg["top_k"], int) or cfg["top_k"] < 1:
        raise ConfigError(f"top_k must be a whole number of at least 1, got {cfg['top_k']!r}")
    if not isinstance(cfg["workers"], int) or cfg["workers"] < 1:
        raise ConfigError(f"workers must be at least 1, got {cfg['workers']!r}")

    variants = cfg.get("variants")
    if not isinstance(variants, list) or not variants:
        raise ConfigError("variants must list at least one variant to test")
    seen = set()
    for v in variants:
        if not isinstance(v, dict) or "name" not in v:
            raise ConfigError(f"every variant needs a name: {v!r}")
        name = str(v["name"])
        if not NAME_PATTERN.match(name):
            raise ConfigError(f"variant name {name!r} may only contain letters, digits, '.', '_' and '-'")
        if name in seen:
            raise ConfigError(f"duplicate variant name {name!r}")
        if name == "float32-exact":
            raise ConfigError("the variant name 'float32-exact' is reserved for the built-in sanity check")
        seen.add(name)
        unknown = set(v) - VARIANT_KEYS
        if unknown:
            raise ConfigError(
                f"variant {name!r} has unknown key(s) {sorted(unknown)}; allowed: {sorted(VARIANT_KEYS)}"
            )
        if "quantization" in v and not isinstance(v["quantization"], dict):
            raise ConfigError(f"variant {name!r}: quantization must be a mapping, e.g. {{turbo: {{bits: bits4}}}}")

    search = cfg["search"]
    for key in ("hnsw_ef", "oversampling", "rescore"):
        values = search.get(key)
        if not isinstance(values, list) or not values:
            raise ConfigError(f"search.{key} must be a non-empty list")
    if any(not isinstance(e, int) or e < 1 for e in search["hnsw_ef"]):
        raise ConfigError("search.hnsw_ef values must be whole numbers of at least 1")
    if any(not isinstance(o, (int, float)) or o < 1 for o in search["oversampling"]):
        raise ConfigError("search.oversampling values must be numbers of at least 1.0")
    if any(not isinstance(r, bool) for r in search["rescore"]):
        raise ConfigError("search.rescore values must be true or false")

    target = cfg["summary"].get("target_recall")
    if not isinstance(target, (int, float)) or not 0 < target <= 1:
        raise ConfigError("summary.target_recall must be between 0 and 1")
