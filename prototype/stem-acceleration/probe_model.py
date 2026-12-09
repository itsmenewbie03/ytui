#!/usr/bin/env python
"""PROTOTYPE ONLY: compile and run one UMX-HQ chunk on one OpenVINO device."""

import argparse
import json
import os
from pathlib import Path
import resource
import time

import numpy as np
from openvino import Core


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("device", choices=("CPU", "GPU"))
    parser.add_argument("model", type=Path)
    parser.add_argument("result", type=Path)
    args = parser.parse_args()

    started = time.monotonic()
    core = Core()
    model = core.read_model(args.model)
    read_seconds = time.monotonic() - started
    properties = {"PERFORMANCE_HINT": "LATENCY"}
    if args.device == "CPU":
        properties["INFERENCE_NUM_THREADS"] = "2"

    compiling = time.monotonic()
    compiled = core.compile_model(model, args.device, properties)
    compile_seconds = time.monotonic() - compiling

    # Deterministic, non-silent magnitudes exercise the recurrent graph without
    # allocating audio or running the STFT in this compatibility probe.
    rng = np.random.default_rng(7)
    input_tensor = rng.uniform(0.0, 10.0, size=(1, 2, 2049, 960)).astype(np.float32)
    inferring = time.monotonic()
    output = compiled({"mix_magnitude": input_tensor})["target_magnitude"]
    inference_seconds = time.monotonic() - inferring

    data = {
        "device": args.device,
        "full_device_name": core.get_property(args.device, "FULL_DEVICE_NAME"),
        "model": str(args.model),
        "pid": os.getpid(),
        "read_seconds": read_seconds,
        "compile_seconds": compile_seconds,
        "inference_seconds": inference_seconds,
        "chunk_audio_seconds": 960 * 1024 / 44100,
        "realtime_factor": inference_seconds / (960 * 1024 / 44100),
        "output_shape": list(output.shape),
        "output_finite": bool(np.isfinite(output).all()),
        "output_mean": float(output.mean()),
        "peak_rss_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
    }
    args.result.parent.mkdir(parents=True, exist_ok=True)
    temporary = args.result.with_suffix(args.result.suffix + ".tmp")
    temporary.write_text(json.dumps(data, indent=2) + "\n")
    temporary.replace(args.result)
    print(json.dumps(data, indent=2), flush=True)


if __name__ == "__main__":
    main()
