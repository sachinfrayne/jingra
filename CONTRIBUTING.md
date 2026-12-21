# Contributing

Thanks for helping. Issues and pull requests are welcome.

## Before you open a pull request

1. If the change alters what jingra does (a new key, command, output column), update
   [SPEC.md](SPEC.md) first, in the same pull request.
2. Add or update tests. Pure logic gets unit tests next to it; anything that talks to Qdrant
   gets an integration test in `tests/integration.rs`.
3. Run the checks:

   ```bash
   make lint          # cargo fmt --check and clippy with warnings as errors
   make unit          # unit tests
   make integration   # needs Docker, or CONTAINER=podman
   ```

4. Add a line to [CHANGELOG.md](CHANGELOG.md) under "Unreleased".

## Benchmark results

Numbers in `benchmarks/*/results` and on jingra.com come from real runs. If a change affects
them, rerun the benchmark and commit the new results with the README numbers updated to match.

## Versioning

jingra follows [semantic versioning](https://semver.org/). The experiment file format and the
results schema are the public interface: removing or renaming a key or column is a major
change.

## License

By contributing, you agree that your contributions are licensed under the [MIT License](LICENSE).
