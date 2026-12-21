# jingra quickstart. Needs Docker (or CONTAINER=podman) and Python 3 with numpy and pyarrow.
#   make          make the data, start Qdrant, run every build, write the report, stop Qdrant
#   make quick    the same with the quick profile
CONTAINER ?= docker
QDRANT_VERSION ?= 1.20.3
NAME ?= jingra-quickstart-qdrant
JINGRA ?= cargo run --release --quiet --manifest-path ../../Cargo.toml --
export QDRANT_URL = http://localhost:26333
export QDRANT_GRPC_URL = http://localhost:26334

.PHONY: all quick data up down

all: data up
	$(JINGRA) run experiment.yaml; status=$$?; \
	$(JINGRA) report experiment.yaml; $(MAKE) down; exit $$status

quick: data up
	$(JINGRA) run experiment.yaml --profile quick; status=$$?; \
	$(JINGRA) report experiment.yaml --profile quick; $(MAKE) down; exit $$status

data: data/points.parquet

data/points.parquet: make_data.py
	python3 make_data.py --out data

up: down
	$(CONTAINER) run -d --name $(NAME) -p 26333:6333 -p 26334:6334 qdrant/qdrant:v$(QDRANT_VERSION) >/dev/null
	@for i in $$(seq 60); do curl -sf $(QDRANT_URL)/readyz >/dev/null && exit 0; sleep 1; done; \
		echo "Qdrant did not become ready" >&2; exit 1

down:
	-$(CONTAINER) rm -f $(NAME) >/dev/null 2>&1
