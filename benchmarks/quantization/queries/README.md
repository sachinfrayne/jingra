# Your query vectors

Put the query vectors here, in the same formats as `data/` (Parquet, JSON Lines or `.npy`).
They must have the same number of dimensions as the data vectors, and they should come from
the same embedding model.

A few hundred to a few thousand queries is plenty. Use real queries if you have them, or
vectors that look like your queries.

`example.parquet` is the shipped example (200 queries). Delete it when you add your own files.
