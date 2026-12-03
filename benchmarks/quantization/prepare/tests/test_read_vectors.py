import json

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from read_vectors import VectorInputError, read_folder


def write_parquet(path, ids, vectors, id_field="id", vector_field="vector", vector_type=pa.float32()):
    table = pa.table({id_field: ids, vector_field: pa.array([list(v) for v in vectors], type=pa.list_(vector_type))})
    pq.write_table(table, path)


def test_reads_parquet_jsonl_and_npy_and_concatenates_in_file_order(tmp_path):
    write_parquet(tmp_path / "a.parquet", ["x", "y"], [[1, 0], [0, 1]])
    with open(tmp_path / "b.jsonl", "w") as f:
        f.write(json.dumps({"id": 7, "vector": [0.5, 0.5]}) + "\n")
    np.save(tmp_path / "c.npy", np.array([[2.0, 2.0]], dtype=np.float64))
    (tmp_path / "README.md").write_text("ignored")

    ids, vectors = read_folder(tmp_path, "id", "vector", "data")

    assert ids == ["x", "y", "7", "c.npy:0"]
    assert vectors.dtype == np.float32
    assert vectors.shape == (4, 2)
    np.testing.assert_allclose(vectors[3], [2.0, 2.0])


def test_float16_parquet_is_widened_to_float32(tmp_path):
    write_parquet(tmp_path / "half.parquet", ["a"], [[0.25, -1.5]], vector_type=pa.float16())
    _, vectors = read_folder(tmp_path, "id", "vector", "data")
    assert vectors.dtype == np.float32
    np.testing.assert_allclose(vectors[0], [0.25, -1.5])


def test_custom_field_names(tmp_path):
    write_parquet(tmp_path / "a.parquet", ["a"], [[1, 2]], id_field="_id", vector_field="emb")
    ids, _ = read_folder(tmp_path, "_id", "emb", "data")
    assert ids == ["a"]


@pytest.mark.parametrize(
    "setup, message",
    [
        (lambda p: None, "no vector files"),
        (lambda p: write_parquet(p / "a.parquet", ["a", "b"], [[1, 2], [1, 2, 3]]), "dimension"),
        (lambda p: write_parquet(p / "a.parquet", ["a"], [[1, float("nan")]]), "NaN or infinite"),
        (lambda p: write_parquet(p / "a.parquet", ["a", "a"], [[1, 2], [3, 4]]), "duplicate id"),
        (lambda p: write_parquet(p / "a.parquet", ["a"], [[1, 2]], vector_field="embedding"), "vector field 'vector'"),
        (lambda p: write_parquet(p / "a.parquet", ["a"], [[1, 2]], id_field="key"), "id field 'id'"),
    ],
)
def test_bad_input_is_rejected_with_a_clear_message(tmp_path, setup, message):
    setup(tmp_path)
    with pytest.raises(VectorInputError, match=message):
        read_folder(tmp_path, "id", "vector", "data")


def test_mixed_dimensions_across_files_are_rejected(tmp_path):
    write_parquet(tmp_path / "a.parquet", ["a"], [[1, 2]])
    write_parquet(tmp_path / "b.parquet", ["b"], [[1, 2, 3]])
    with pytest.raises(VectorInputError, match="dimension"):
        read_folder(tmp_path, "id", "vector", "data")
