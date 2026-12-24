"""Convert a pinned static multilingual embedding model for local Nuo retrieval."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import tempfile
import urllib.request

import numpy as np

REV = "73908c3438cf03b6a01bcb9611d62b23d0726f08"
URL = f"https://huggingface.co/minishlab/potion-multilingual-128M/resolve/{REV}/"
FILES = {
    "model.safetensors": "14b5eb39cb4ce5666da8ad1f3dc6be4346e9b2d601c073302fa0a31bf7943397",
    "tokenizer.json": "19f1909063da3cfe3bd83a782381f040dccea475f4816de11116444a73e1b6a1",
}


def source(cache, name):
    path = cache / name
    if not path.exists():
        with urllib.request.urlopen(URL + name, timeout=120) as response:
            with tempfile.NamedTemporaryFile(dir=cache, delete=False) as tmp:
                while chunk := response.read(1 << 20):
                    tmp.write(chunk)
        path = Path(tmp.name)
    with path.open("rb") as f:
        if hashlib.file_digest(f, "sha256").hexdigest() != FILES[name]:
            raise ValueError(f"Unexpected model file {path}")
    return path.rename(cache / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path, help="download cache")
    parser.add_argument("output", type=Path, help="staging directory for the converted model")
    args = parser.parse_args()
    for directory in [args.cache, args.output]:
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    model = source(args.cache, "model.safetensors")
    vocab = json.loads(source(args.cache, "tokenizer.json").read_text())["model"]["vocab"]
    with model.open("rb") as f:
        size, = struct.unpack("<Q", f.read(8))
        info = json.loads(f.read(size))["embeddings"]
    if info["dtype"] != "F32" or info["shape"] != [len(vocab), 256]:
        raise ValueError("Unexpected embedding layout")
    matrix = np.memmap(model, dtype="<f4", offset=8 + size, mode="r", shape=tuple(info["shape"]))
    with tempfile.NamedTemporaryFile(dir=args.output, delete=False) as out:
        out.write(b"NUOVEC01")
        for start in range(0, len(vocab), 4096):
            block = matrix[start:start+4096]
            scales = np.max(np.abs(block), axis=1) / 127
            quant = np.rint(block / np.maximum(scales[:, None], 1e-20)).astype(np.int8)
            for i, scale in enumerate(scales):
                word, score = vocab[start+i]
                key = word.encode()
                if start+i < 2 or not 0 < len(key) <= 96 or scale <= 0:
                    continue
                out.write(struct.pack("<Bff", len(key), score, scale))
                out.write(key)
                out.write(quant[i].tobytes())
    staged = Path(out.name)
    with staged.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    if digest != "d2e462c2fea165e3e3356e30feba24241e656f8528cc44eb44baa540aefcdd43":
        staged.unlink()
        raise ValueError("Converted weights differ from the supported runtime model")
    result = staged.replace(args.output / "potion-128m-v1.bin")
    print(result, digest)


if __name__ == "__main__":
    main()
