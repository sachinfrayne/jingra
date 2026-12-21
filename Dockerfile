# Build: docker build -t jingra:local .   (or podman build)
FROM rust:1.97-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 10001 jingra
COPY --from=build /src/target/release/jingra /usr/local/bin/jingra
USER jingra
WORKDIR /work
ENTRYPOINT ["jingra"]
CMD ["--help"]
