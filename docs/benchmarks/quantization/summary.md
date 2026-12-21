# Quantization experiment summary

5,000 vectors of 1536 dimensions, 200 queries, recall@10 against exact brute-force answers (from golden/). Target recall for the speed columns: 0.95.

Exact search over every vector matched the golden answers exactly (recall 1).

| Build | Group | Original vectors (est.) | Quantized vectors (est.) | Best recall | QPS at target | p99 ms at target | Settings at target |
|---|---|---|---|---|---|---|---|
| float32 | baseline | 30.7 MB | n/a | 1.0000 | 8,313 | 0.91 | hnsw_ef=32 |
| scalar-int8 | scalar | 30.7 MB | 7.7 MB | 1.0000 | 14,552 | 0.45 | hnsw_ef=32 rescore=false |
| turbo-8bit | turbo | 30.7 MB | 7.7 MB | 0.9995 | 13,620 | 0.49 | hnsw_ef=32 rescore=false |
| turbo-4bit | turbo | 30.7 MB | 3.8 MB | 1.0000 | 14,883 | 0.47 | hnsw_ef=32 rescore=false |
| turbo-2bit | turbo | 30.7 MB | 1.9 MB | 1.0000 | 14,069 | 0.46 | hnsw_ef=32 oversampling=2 rescore=true |
| turbo-1.5bit | turbo | 30.7 MB | 1.4 MB | 0.9995 | 12,748 | 0.54 | hnsw_ef=32 oversampling=2 rescore=true |
| turbo-1bit | turbo | 30.7 MB | 1.0 MB | 0.9960 | 12,494 | 0.52 | hnsw_ef=32 oversampling=4 rescore=true |
| binary-1bit | binary | 30.7 MB | 1.0 MB | 0.9640 | 14,239 | 0.47 | hnsw_ef=64 oversampling=4 rescore=true |
| binary-1.5bit | binary | 30.7 MB | 1.4 MB | 0.9565 | 13,404 | 0.48 | hnsw_ef=64 oversampling=4 rescore=true |
| binary-2bit | binary | 30.7 MB | 1.9 MB | 0.9845 | 14,849 | 0.42 | hnsw_ef=16 oversampling=4 rescore=true |
| binary-1bit-asym | binary | 30.7 MB | 1.0 MB | 0.9950 | 13,813 | 0.47 | hnsw_ef=16 oversampling=4 rescore=true |
| product-x16 | product | 30.7 MB | 1.9 MB | 1.0000 | 5,233 | 1.65 | hnsw_ef=32 oversampling=2 rescore=true |
| float16-storage | datatype | 15.4 MB | n/a | 0.9985 | 11,952 | 0.58 | hnsw_ef=32 |
| turbo16-storage | datatype | 15.4 MB | n/a | 0.9995 | 9,320 | 0.78 | hnsw_ef=64 |
| turbo8-storage | datatype | 7.7 MB | n/a | 0.9980 | 6,074 | 1.34 | hnsw_ef=64 |
| turbo4-storage | datatype | 3.8 MB | n/a | 0.9630 | 7,954 | 0.90 | hnsw_ef=32 |

Memory columns are estimates from each method's bits per dimension, for vector storage only
(no HNSW graph, payload or overhead). With quantization, Qdrant keeps the original vectors too,
by default cached from disk, while the quantized copy is the part that needs to stay in RAM.
Throughput is queries per second over all workers; p99 is the client-side latency.
Throughput and latency come from one local run. Repeated runs of the GloVe benchmark in this
repository moved individual points by 10 to 15%, so treat close numbers as equal.

jingra's own CSV, summary and charts are in the jingra/ folder next to this file.
