# Instructions for AI assistants

- **SPEC.md is the contract.** Behavior changes start with a change to SPEC.md, in the same
  pull request as the code.
- **One module, one job.** `experiment` parses and expands, `source` reads files, `qdrant` talks
  to the server, `ingest` and `measure` run the work, `score` is pure math, `ledger` stores
  records, `report` writes outputs, `cli` wires them together. Keep I/O out of `score` and
  `report::pareto`.
- **Tests with every change.** Unit tests sit next to the code. Anything that talks to Qdrant gets
  an integration test in `tests/integration.rs` (`make integration`).
- **Before you say it's done:** `make lint` and `make unit` pass, and `make integration` if you
  touched `qdrant`, `ingest`, `measure` or `cli`.
- **Never log secrets.** The API key only comes from the environment and never appears in logs,
  errors or `Debug` output.
- **No benchmark numbers without a run.** Results in `benchmarks/*/results` and `docs/` come from
  real runs; never edit them by hand.
- **Writing:** plain, short sentences. No em dashes.
