"""Downloads the pinned model files into the Hugging Face cache: fetch_models.py [NAME ...]"""
import json
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from huggingface_hub import snapshot_download

KEEP = ["*.safetensors", "*.json", "*.txt", "*.model", "*.jinja"]
SKIP = ["onnx/*", "openvino/*", "*gguf*"]


def fetch(model):
    snapshot_download(model["hf"], revision=model["revision"], allow_patterns=KEEP, ignore_patterns=SKIP)
    print("fetched", model["name"], flush=True)


if __name__ == "__main__":
    models = json.loads((Path(__file__).parent.parent / "models.json").read_text())
    wanted = [m for m in models if not sys.argv[1:] or m["name"] in sys.argv[1:]]
    with ThreadPoolExecutor(3) as pool:
        list(pool.map(fetch, sorted(wanted, key=lambda m: m["params_m"])))
