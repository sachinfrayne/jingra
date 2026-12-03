# Your data vectors

Put the vectors you search over here, in any mix of these formats:

- **Parquet** (`.parquet`): one row per vector, with an id column and a vector column (a list
  of numbers).
- **JSON Lines** (`.jsonl` or `.ndjson`): one object per line, for example
  `{"id": "doc-1", "vector": [0.1, -0.2, ...]}`.
- **NumPy** (`.npy`): a 2-D array, one row per vector. Ids become `<file name>:<row>`.

The id and vector field names are set in `experiment.yaml` (`data:`). Ids can be numbers or
text. Every vector must have the same number of dimensions.

`example.parquet` is the shipped example (5,000 DBpedia entities, OpenAI
text-embedding-3-large, 1536 dimensions). Delete it when you add your own files.
