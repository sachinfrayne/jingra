import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq
import pytest

from prepare import check_folder_contents
from read_vectors import VectorInputError


def parquet(path, ids, dims):
    vectors = [[float(i + d) for d in range(dims)] for i in range(len(ids))]
    pq.write_table(pa.table({"id": ids, "vector": pa.array(vectors, type=pa.list_(pa.float32()))}), path)


def test_example_next_to_own_file_is_rejected_by_name(tmp_path):
    parquet(tmp_path / "example.parquet", ["a"], 4)
    parquet(tmp_path / "mine.parquet", ["b"], 4)
    with pytest.raises(VectorInputError, match="example.parquet"):
        check_folder_contents(tmp_path, "data")


def test_example_alone_is_accepted(tmp_path):
    parquet(tmp_path / "example.parquet", ["a"], 4)
    check_folder_contents(tmp_path, "data")


def test_own_files_alone_are_accepted(tmp_path):
    parquet(tmp_path / "mine.parquet", ["a"], 4)
    check_folder_contents(tmp_path, "data")


def test_readme_and_non_vector_files_do_not_count_as_extra_files(tmp_path):
    parquet(tmp_path / "example.parquet", ["a"], 4)
    (tmp_path / "README.md").write_text("notes")
    check_folder_contents(tmp_path, "data")
