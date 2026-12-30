import json

import numpy as np
import pyarrow.parquet as pq
import pytest

import export
from common import hosted_models


@pytest.fixture
def finished(monkeypatch, tmp_path):
    """One finished hosted model with three articles and two questions."""
    m = hosted_models()[0]
    folder = tmp_path / "hosted" / m["name"]
    folder.mkdir(parents=True)
    np.save(folder / "docs.npy", np.eye(3, 4, dtype=np.float32))
    np.save(folder / "questions.npy", np.eye(2, 4, dtype=np.float32))
    (folder / "meta.json").write_text(json.dumps({**m, "dims": 4, "articles": 3}))
    monkeypatch.setattr(export, "HOSTED", tmp_path / "hosted")
    monkeypatch.setattr(export, "WORK", tmp_path)
    monkeypatch.setattr(export, "articles", lambda: [{"id": i, "title": f"t{i}", "url": "u", "text": f"a{i}"} for i in range(3)])
    monkeypatch.setattr(export, "questions", lambda: [{"id": i, "set": "s", "text": f"q{i}", "right": [i, 2]} for i in range(2)])
    return tmp_path / "parquet", m["name"]


def test_vectors_and_texts_stay_together(finished):
    root, name = finished
    export.main()
    docs = pq.read_table(root / name / "articles.parquet").to_pylist()
    assert [(d["id"], d["text"], d["vector"]) for d in docs] == [(i, f"a{i}", np.eye(3, 4)[i].tolist()) for i in range(3)]
    asked = pq.read_table(root / name / "questions.parquet").to_pylist()
    assert [(q["text"], q["right"]) for q in asked] == [("q0", [0, 2]), ("q1", [1, 2])]
    assert json.loads((root / name / "about.json").read_text())["dims"] == 4
    readme = (root / "README.md").read_text()
    assert f"- `{name}`" in readme and f'folder = "{name}"' in readme
    assert "{" not in readme.split("```python")[0]


def test_a_missing_vector_or_no_model_is_an_error(finished, monkeypatch):
    root, name = finished
    np.save(export.HOSTED / name / "docs.npy", np.eye(2, 4, dtype=np.float32))
    with pytest.raises(SystemExit, match="do not match"):
        export.main()
    monkeypatch.setattr(export, "HOSTED", root)
    with pytest.raises(SystemExit, match="no hosted model"):
        export.main()
