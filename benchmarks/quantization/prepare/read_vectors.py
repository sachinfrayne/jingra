"""Reads every vector file in a folder: Parquet, JSON Lines, or NumPy .npy.

Returns ids as strings (so ids from different formats compare cleanly) and vectors as one
float32 matrix. Other files in the folder (a README, for example) are ignored.
"""

import json
from pathlib import Path

import numpy as np
import pyarrow.compute as pc
import pyarrow.parquet as pq

SUFFIXES = {".parquet", ".jsonl", ".ndjson", ".npy"}


class VectorInputError(ValueError):
    """A vector file is missing, malformed, or inconsistent with the others."""


def read_folder(folder, id_field, vector_field, what):
    folder = Path(folder)
    if not folder.is_dir():
        raise VectorInputError(f"{what}: folder {folder} does not exist")
    files = sorted(f for f in folder.iterdir() if f.suffix.lower() in SUFFIXES and not f.name.startswith("."))
    if not files:
        raise VectorInputError(f"{what}: no vector files (.parquet, .jsonl, .ndjson, .npy) in {folder}")

    all_ids, blocks = [], []
    for f in files:
        suffix = f.suffix.lower()
        if suffix == ".parquet":
            ids, vectors = _read_parquet(f, id_field, vector_field)
        elif suffix == ".npy":
            ids, vectors = _read_npy(f)
        else:
            ids, vectors = _read_jsonl(f, id_field, vector_field)
        if blocks and vectors.shape[1] != blocks[0].shape[1]:
            raise VectorInputError(
                f"{what}: {f.name} has vectors of dimension {vectors.shape[1]}, "
                f"but earlier files have dimension {blocks[0].shape[1]}"
            )
        all_ids.extend(ids)
        blocks.append(vectors)

    vectors = np.concatenate(blocks)
    if not np.isfinite(vectors).all():
        bad = int(np.argwhere(~np.isfinite(vectors).all(axis=1))[0][0])
        raise VectorInputError(f"{what}: vector for id {all_ids[bad]!r} contains NaN or infinite values")
    seen = set()
    for i in all_ids:
        if i in seen:
            raise VectorInputError(f"{what}: duplicate id {i!r}")
        seen.add(i)
    return all_ids, vectors


EXAMPLE_FILE = "example.parquet"


def check_folder_contents(folder, what):
    """Refuses a folder that holds the shipped example next to the user's own files: the example
    rows would be read as if they were the user's data."""
    names = [
        f.name for f in Path(folder).iterdir()
        if f.is_file() and f.suffix.lower() in SUFFIXES and not f.name.startswith(".")
    ]
    if EXAMPLE_FILE in names and len(names) > 1:
        raise VectorInputError(
            f"{what}/ contains {EXAMPLE_FILE} next to your own files; delete {EXAMPLE_FILE} "
            f"(the example rows would be mixed into your data)"
        )


def _read_parquet(path, id_field, vector_field):
    names = pq.read_schema(path).names
    if vector_field not in names:
        raise VectorInputError(f"{path.name}: no vector field '{vector_field}' (columns: {names})")
    if id_field not in names:
        raise VectorInputError(f"{path.name}: no id field '{id_field}' (columns: {names})")
    table = pq.read_table(path, columns=[id_field, vector_field])
    column = table.column(vector_field).combine_chunks()
    if column.null_count:
        raise VectorInputError(f"{path.name}: {column.null_count} row(s) have no vector")
    lengths = pc.list_value_length(column).to_numpy(zero_copy_only=False)
    if len(lengths) and lengths.min() != lengths.max():
        raise VectorInputError(
            f"{path.name}: vectors have different dimensions ({lengths.min()} to {lengths.max()})"
        )
    flat = column.flatten().to_numpy(zero_copy_only=False).astype(np.float32)
    dims = int(lengths[0]) if len(lengths) else 0
    ids = [str(i) for i in table.column(id_field).to_pylist()]
    return ids, flat.reshape(len(ids), dims)


def _read_jsonl(path, id_field, vector_field):
    ids, rows = [], []
    with open(path) as f:
        for n, line in enumerate(f, start=1):
            if not line.strip():
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError as e:
                raise VectorInputError(f"{path.name} line {n}: not valid JSON ({e})") from e
            if id_field not in record:
                raise VectorInputError(f"{path.name} line {n}: no id field '{id_field}'")
            if vector_field not in record:
                raise VectorInputError(f"{path.name} line {n}: no vector field '{vector_field}'")
            ids.append(str(record[id_field]))
            rows.append(record[vector_field])
    dims = {len(r) for r in rows}
    if len(dims) > 1:
        raise VectorInputError(f"{path.name}: vectors have different dimensions {sorted(dims)}")
    return ids, np.asarray(rows, dtype=np.float32).reshape(len(rows), -1)


def _read_npy(path):
    """A 2-D array; ids are '<file name>:<row>' because .npy files carry no ids."""
    array = np.load(path, allow_pickle=False)
    if array.ndim != 2:
        raise VectorInputError(f"{path.name}: expected a 2-D array (rows x dimensions), got shape {array.shape}")
    return [f"{path.name}:{i}" for i in range(array.shape[0])], array.astype(np.float32)
