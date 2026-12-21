"""Loads and validates experiment.yaml, filling in defaults.

The file follows the jingra experiment format (see SPEC.md in the repository root) plus a few
things only this benchmark reads: `corpus.path` and `queries.path` are folders that may also hold
.npy files, and `golden` names the folder with the correct answers. The rest is passed on to
jingra in work/experiment.yaml.

Validation errors name the setting at fault, because the file is meant to be edited by hand
(or by an AI assistant) and a precise message is the fastest fix.
"""

import copy
import re
from pathlib import Path

import yaml

# manhattan is left out: the brute-force golden answers support these three.
DISTANCES = ("cosine", "dot", "euclid")
TOP_LEVEL_KEYS = {
    "name", "qdrant", "distance", "top_k", "corpus", "queries", "golden", "hnsw",
    "builds", "sweep", "ingest", "measure", "report", "profiles",
}
BUILD_KEYS = {"name", "group", "hnsw", "quantization", "datatype", "on_disk", "collection"}
SWEEP_KEYS = {"hnsw_ef", "oversampling", "rescore", "ignore", "exact", "indexed_only"}
PROFILE_KEYS = {"builds", "sweep", "measure"}
FOLDER_KEYS = {"path", "id", "vector"}
NAME_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
# The build the sanity check loads itself when no plain float32 build is selected.
EXACT_BUILD = "float32-exact"

DEFAULTS = {
    "name": "quantization",
    "qdrant": {},
    "distance": "cosine",
    "top_k": 10,
    "corpus": {"path": "data", "id": "id", "vector": "vector"},
    "queries": {"path": "queries", "id": "id", "vector": "vector"},
    "golden": {"path": "golden"},
    "hnsw": {"m": 16, "ef_construct": 100},
    "sweep": {"hnsw_ef": [16, 32, 64, 128, 256], "oversampling": [1.0, 2.0, 4.0], "rescore": [True, False]},
    "measure": {"workers": 4, "warmup": 1, "rounds": 3},
    "report": {"target_recall": 0.95},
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


def load_config(path, profile=None):
    """Reads experiment.yaml. With `profile`, that entry of `profiles:` is applied the way
    jingra applies `--profile`. The result still holds `profiles`, for jingra."""
    path = Path(path)
    try:
        raw = yaml.safe_load(path.read_text()) or {}
    except yaml.YAMLError as e:
        raise ConfigError(f"{path} is not valid YAML: {e}") from e
    if not isinstance(raw, dict):
        raise ConfigError(f"{path} must be a mapping of settings")
    unknown = sorted(set(raw) - TOP_LEVEL_KEYS)
    if unknown:
        raise ConfigError(f"unknown setting(s) {unknown}; allowed: {sorted(TOP_LEVEL_KEYS)}")

    cfg = _merge(DEFAULTS, raw)
    # A sweep written in the file replaces the default sweep; it does not add to it.
    if "sweep" in raw:
        cfg["sweep"] = copy.deepcopy(raw["sweep"])
    _validate(cfg)
    _validate_profiles(cfg)
    if profile:
        cfg = apply_profile(cfg, profile)
        _validate(cfg)
    return cfg


def apply_profile(cfg, name):
    """`profiles.<name>`: `builds` picks a subset by name, `sweep` replaces the matching sweep
    keys, `measure` merges into measure."""
    profiles = cfg.get("profiles") or {}
    if name not in profiles:
        raise ConfigError(f"profile {name!r} is not defined in experiment.yaml; profiles: {sorted(profiles)}")
    prof = profiles[name] or {}
    cfg = copy.deepcopy(cfg)
    wanted = prof.get("builds")
    if wanted:
        cfg["builds"] = [b for b in cfg["builds"] if b["name"] in wanted]
    cfg["sweep"].update(prof.get("sweep") or {})
    cfg["measure"].update(prof.get("measure") or {})
    return cfg


def is_plain(build):
    """Full-precision float32 with no quantization: exact search on it gives the true answers."""
    return "quantization" not in build and build.get("datatype", "float32") == "float32"


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _validate(cfg):
    name = cfg["name"]
    if not isinstance(name, str) or not NAME_PATTERN.match(name):
        raise ConfigError(f"name {name!r} may only contain letters, digits, '.', '_' and '-'")
    if not isinstance(cfg["qdrant"], dict):
        raise ConfigError("qdrant must be a mapping, e.g. {version: 1.20.3}")
    if cfg["distance"] not in DISTANCES:
        raise ConfigError(f"distance must be one of {list(DISTANCES)}, got {cfg['distance']!r}")
    if not _is_int(cfg["top_k"]) or cfg["top_k"] < 1:
        raise ConfigError(f"top_k must be one whole number of at least 1, got {cfg['top_k']!r}")
    for section in ("corpus", "queries"):
        unknown = sorted(set(cfg[section]) - FOLDER_KEYS)
        if unknown:
            raise ConfigError(f"{section} has unknown key(s) {unknown}; allowed: {sorted(FOLDER_KEYS)}")
        for key in sorted(FOLDER_KEYS):
            if not isinstance(cfg[section].get(key), str) or not cfg[section][key]:
                raise ConfigError(f"{section}.{key} must be set: a folder for path, a field name otherwise")
    golden = cfg["golden"]
    if not isinstance(golden, dict) or set(golden) != {"path"} or not isinstance(golden["path"], str):
        raise ConfigError("golden must be {path: <folder>}")

    workers = cfg["measure"].get("workers")
    if not _is_int(workers) or workers < 1:
        raise ConfigError(f"measure.workers must be at least 1, got {workers!r}")

    builds = cfg.get("builds")
    if not isinstance(builds, list) or not builds:
        raise ConfigError("builds must list at least one build to test")
    seen = set()
    for i, b in enumerate(builds):
        if not isinstance(b, dict) or "name" not in b:
            raise ConfigError(f"builds[{i}] needs a name: {b!r}")
        bname = str(b["name"])
        if not NAME_PATTERN.match(bname):
            raise ConfigError(f"build name {bname!r} may only contain letters, digits, '.', '_' and '-'")
        if bname in seen:
            raise ConfigError(f"duplicate build name {bname!r}")
        if bname == EXACT_BUILD:
            raise ConfigError(f"the build name {EXACT_BUILD!r} is reserved for the built-in sanity check")
        seen.add(bname)
        unknown = sorted(set(b) - BUILD_KEYS)
        if unknown:
            raise ConfigError(f"build {bname!r} has unknown key(s) {unknown}; allowed: {sorted(BUILD_KEYS)}")
        for key in ("quantization", "hnsw", "collection"):
            if key in b and not isinstance(b[key], dict):
                raise ConfigError(f"build {bname!r}: {key} must be a mapping, e.g. {{turbo: {{bits: bits4}}}}")

    _validate_sweep(cfg["sweep"], "sweep")

    target = cfg["report"].get("target_recall")
    if isinstance(target, bool) or not isinstance(target, (int, float)) or not 0 < target <= 1:
        raise ConfigError("report.target_recall must be between 0 and 1")


def _validate_sweep(sweep, where):
    if not isinstance(sweep, dict) or not sweep:
        raise ConfigError(f"{where} must be a mapping of lists, e.g. {{hnsw_ef: [32, 64]}}")
    unknown = sorted(set(sweep) - SWEEP_KEYS)
    if unknown:
        raise ConfigError(f"{where} has unknown key(s) {unknown}; allowed: {sorted(SWEEP_KEYS)}")
    for key, values in sweep.items():
        if not isinstance(values, list) or not values:
            raise ConfigError(f"{where}.{key} must be a non-empty list")
    if any(not _is_int(e) or e < 1 for e in sweep.get("hnsw_ef", [])):
        raise ConfigError(f"{where}.hnsw_ef values must be whole numbers of at least 1")
    if any(isinstance(o, bool) or not isinstance(o, (int, float)) or o < 1 for o in sweep.get("oversampling", [])):
        raise ConfigError(f"{where}.oversampling values must be numbers of at least 1.0")
    for key in ("rescore", "ignore", "exact", "indexed_only"):
        if any(not isinstance(v, bool) for v in sweep.get(key, [])):
            raise ConfigError(f"{where}.{key} values must be true or false")


def _validate_profiles(cfg):
    profiles = cfg.get("profiles") or {}
    if not isinstance(profiles, dict):
        raise ConfigError("profiles must be a mapping, e.g. {quick: {builds: [float32]}}")
    known = {b["name"] for b in cfg["builds"]}
    for pname, prof in profiles.items():
        if prof is None:
            continue
        if not isinstance(prof, dict):
            raise ConfigError(f"profiles.{pname} must be a mapping")
        unknown = sorted(set(prof) - PROFILE_KEYS)
        if unknown:
            raise ConfigError(f"profiles.{pname} has unknown key(s) {unknown}; allowed: {sorted(PROFILE_KEYS)}")
        missing = [w for w in prof.get("builds") or [] if w not in known]
        if missing:
            raise ConfigError(f"profiles.{pname}.builds names unknown builds: {missing}")
        if prof.get("sweep"):
            _validate_sweep(prof["sweep"], f"profiles.{pname}.sweep")
