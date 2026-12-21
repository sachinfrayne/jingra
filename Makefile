# jingra build and test targets. Containers run with docker, or podman: CONTAINER=podman.
CONTAINER ?= docker
QDRANT_VERSION ?= 1.20.3
QDRANT_NAME ?= jingra-test-qdrant
IMAGE ?= jingra:local

.PHONY: build test unit integration lint fmt docker qdrant-up qdrant-down clean

build:
	cargo build --release

unit:
	cargo test --lib --bins

# Starts a throwaway Qdrant, runs the integration tests against it, and removes it.
integration: qdrant-up
	QDRANT_URL=http://localhost:16333 QDRANT_GRPC_URL=http://localhost:16334 \
		cargo test --test integration -- --test-threads=1; \
	status=$$?; $(MAKE) qdrant-down; exit $$status

test: unit integration

lint:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt

docker:
	$(CONTAINER) build -t $(IMAGE) .

qdrant-up:
	-$(CONTAINER) rm -f $(QDRANT_NAME) >/dev/null 2>&1
	$(CONTAINER) run -d --name $(QDRANT_NAME) -p 16333:6333 -p 16334:6334 qdrant/qdrant:v$(QDRANT_VERSION) >/dev/null
	@for i in $$(seq 60); do curl -sf http://localhost:16333/readyz >/dev/null && exit 0; sleep 1; done; \
		echo "Qdrant did not become ready" >&2; exit 1

qdrant-down:
	-$(CONTAINER) rm -f $(QDRANT_NAME) >/dev/null 2>&1

clean:
	cargo clean
