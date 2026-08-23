#!/usr/bin/env python3
"""Export official OFA-Sys Chinese-CLIP RN50 into CPU FP32 ONNX files.

The production bot never imports this script or PyTorch. It is a reproducible,
one-time model preparation step based on the official Chinese-CLIP exporter.
"""

from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import shutil
import sys


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--checkpoint", type=Path)
    args = parser.parse_args()

    source = args.source.resolve()
    output = args.output.resolve()
    sys.path.insert(0, str(source))

    import torch
    import onnxruntime
    from huggingface_hub import hf_hub_download
    import cn_clip.clip as clip
    from cn_clip.clip.utils import _MODEL_INFO, create_model, image_transform
    from PIL import Image

    # 老式 TorchScript ONNX exporter 在小规格虚拟机上并行导出 RN50 时可能
    # 触发 libtorch CPU worker 异常；模型准备阶段固定单线程更稳定。
    torch.set_num_threads(1)
    torch.set_num_interop_threads(1)

    output.mkdir(parents=True, exist_ok=True)
    checkpoint = args.checkpoint
    if checkpoint is None:
        checkpoint = Path(
            hf_hub_download(
                "OFA-Sys/chinese-clip-rn50",
                filename="clip_cn_rn50.pt",
                local_dir=output / "download",
            )
        )

    with checkpoint.open("rb") as stream:
        weights = torch.load(stream, map_location="cpu", weights_only=False)
    model = create_model(_MODEL_INFO["RN50"]["struct"], weights).float().eval()
    resolution = _MODEL_INFO["RN50"]["input_resolution"]
    image = image_transform(resolution)(Image.new("RGB", (resolution, resolution))).unsqueeze(0)
    text = clip.tokenize([""], context_length=52)

    text_path = output / "rn50.txt.fp32.onnx"
    image_path = output / "rn50.img.fp32.onnx"
    with torch.no_grad():
        if not text_path.is_file():
            torch.onnx.export(
                model,
                (None, text),
                text_path,
                input_names=["text"],
                output_names=["unnorm_text_features"],
                export_params=True,
                opset_version=17,
                dynamo=False,
            )
        if not image_path.is_file():
            torch.onnx.export(
                model,
                (image, None),
                image_path,
                input_names=["image"],
                output_names=["unnorm_image_features"],
                export_params=True,
                do_constant_folding=False,
                opset_version=17,
                dynamo=False,
            )

    vocab_source = source / "cn_clip" / "clip" / "vocab.txt"
    shutil.copyfile(vocab_source, output / "vocab.txt")
    runtime_candidates = sorted(
        (Path(onnxruntime.__file__).parent / "capi").glob("libonnxruntime.so.*")
    )
    if not runtime_candidates:
        raise RuntimeError("onnxruntime wheel does not contain libonnxruntime.so")
    runtime_dir = output.parent / "onnxruntime"
    runtime_dir.mkdir(parents=True, exist_ok=True)
    runtime_path = runtime_dir / runtime_candidates[-1].name
    shutil.copy2(runtime_candidates[-1], runtime_path)
    shutil.rmtree(output / "download", ignore_errors=True)

    for path in [image_path, text_path, output / "vocab.txt", runtime_path]:
        print(f"{path.name}\t{path.stat().st_size}\tsha256={sha256(path)}")


if __name__ == "__main__":
    main()
