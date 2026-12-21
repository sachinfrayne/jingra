# GloVe-100, recall@10

Target recall: 0.95. For each build, the fastest setting (highest QPS) that reaches it.

| Build | Group | Points | Best recall | Fastest at target | QPS | p99 client (ms) |
|---|---|---:|---:|---|---:|---:|
| m8_efc64 |  | 1,183,514 | 0.843 | not reached | not reached | not reached |
| m16_efc100 |  | 1,183,514 | 0.946 | not reached | not reached | not reached |
| m32_efc200 |  | 1,183,514 | 0.986 | hnsw_ef=384 top_k=10 | 1,886 | 4.41 |
| m48_efc400 |  | 1,183,514 | 0.996 | hnsw_ef=192 top_k=10 | 2,575 | 3.15 |
