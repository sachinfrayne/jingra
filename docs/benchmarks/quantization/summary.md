# Quantization experiment summary

5,000 vectors of 1536 dimensions, 200 queries, recall@10 against exact brute-force answers (from golden/). Target recall for the speed columns: 0.95.

Exact search over every vector matched the golden answers exactly (recall 1).

| Variant | Group | Original vectors (est.) | Quantized vectors (est.) | Best recall | QPS at target | p99 ms at target | Settings at target |
|---|---|---|---|---|---|---|---|
| float32 | baseline | 30.7 MB | n/a | 1.0000 | 8,219 | 0.98 | hnsw_ef=32_size=10 |
| scalar-int8 | scalar | 30.7 MB | 7.7 MB | 1.0000 | 14,634 | 0.48 | hnsw_ef=32_oversampling=1.0_rescore=false_size=10 |
| turbo-8bit | turbo | 30.7 MB | 7.7 MB | 1.0000 | 13,333 | 0.66 | hnsw_ef=32_oversampling=1.0_rescore=false_size=10 |
| turbo-4bit | turbo | 30.7 MB | 3.8 MB | 1.0000 | 14,286 | 0.63 | hnsw_ef=32_oversampling=2.0_rescore=true_size=10 |
| turbo-2bit | turbo | 30.7 MB | 1.9 MB | 0.9995 | 13,333 | 0.69 | hnsw_ef=16_oversampling=4.0_rescore=true_size=10 |
| turbo-1.5bit | turbo | 30.7 MB | 1.4 MB | 0.9990 | 13,333 | 0.58 | hnsw_ef=32_oversampling=2.0_rescore=true_size=10 |
| turbo-1bit | turbo | 30.7 MB | 1.0 MB | 0.9970 | 11,111 | 0.69 | hnsw_ef=64_oversampling=2.0_rescore=true_size=10 |
| binary-1bit | binary | 30.7 MB | 1.0 MB | 0.9635 | 14,634 | 0.53 | hnsw_ef=64_oversampling=4.0_rescore=true_size=10 |
| binary-1.5bit | binary | 30.7 MB | 1.4 MB | 0.9575 | 14,286 | 0.58 | hnsw_ef=64_oversampling=4.0_rescore=true_size=10 |
| binary-2bit | binary | 30.7 MB | 1.9 MB | 0.9840 | 14,634 | 0.57 | hnsw_ef=32_oversampling=4.0_rescore=true_size=10 |
| binary-1bit-asym | binary | 30.7 MB | 1.0 MB | 0.9950 | 15,000 | 0.51 | hnsw_ef=16_oversampling=4.0_rescore=true_size=10 |
| product-x16 | product | 30.7 MB | 1.9 MB | 1.0000 | 5,556 | 1.48 | hnsw_ef=32_oversampling=2.0_rescore=true_size=10 |
| float16-storage | datatype | 15.4 MB | n/a | 0.9985 | 12,766 | 0.58 | hnsw_ef=32_size=10 |
| turbo16-storage | datatype | 15.4 MB | n/a | 1.0000 | 11,765 | 0.64 | hnsw_ef=32_size=10 |
| turbo8-storage | datatype | 7.7 MB | n/a | 0.9980 | 6,316 | 1.26 | hnsw_ef=128_size=10 |
| turbo4-storage | datatype | 3.8 MB | n/a | 0.9630 | 8,451 | 0.98 | hnsw_ef=128_size=10 |

Memory columns are estimates from each method's bits per dimension, for vector storage only
(no HNSW graph, payload or overhead). With quantization, Qdrant keeps the original vectors too,
by default cached from disk, while the quantized copy is the part that needs to stay in RAM.
Throughput and latency come from one local run. Repeated runs of the GloVe benchmark in this
repository moved individual points by 10 to 15%, so treat close numbers as equal.
