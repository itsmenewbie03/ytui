#!/usr/bin/env python
"""PROTOTYPE ONLY: reconstruct two stems from the existing UMX-HQ model."""

import argparse
import json
from pathlib import Path
import resource
import time
import wave

import numpy as np
from openvino import Core


SAMPLE_RATE = 44_100
FFT_SIZE = 4096
HOP_SIZE = 1024
BIN_COUNT = FFT_SIZE // 2 + 1
CHUNK_FRAMES = 960


def read_pcm(path: Path) -> np.ndarray:
    with wave.open(str(path), "rb") as source:
        if source.getframerate() != SAMPLE_RATE or source.getnchannels() != 2:
            raise ValueError("expected stereo 44.1 kHz input")
        if source.getsampwidth() != 2:
            raise ValueError("expected signed 16-bit PCM input")
        samples = np.frombuffer(source.readframes(source.getnframes()), dtype="<i2")
    return samples.reshape(-1, 2).T.astype(np.float32) / 32768.0


def write_pcm_atomic(path: Path, samples: np.ndarray) -> None:
    temporary = path.with_suffix(path.suffix + ".tmp")
    interleaved = np.clip(samples.T, -1.0, 32767.0 / 32768.0)
    encoded = np.rint(interleaved * 32768.0).astype("<i2").tobytes()
    with wave.open(str(temporary), "wb") as destination:
        destination.setnchannels(2)
        destination.setsampwidth(2)
        destination.setframerate(SAMPLE_RATE)
        destination.writeframes(encoded)
    temporary.replace(path)


def stft(samples: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    window = np.hanning(FFT_SIZE + 1)[:-1].astype(np.float32)
    padded = np.pad(samples, ((0, 0), (FFT_SIZE // 2, FFT_SIZE // 2)), mode="reflect")
    frame_count = samples.shape[1] // HOP_SIZE + 1
    spectra = np.empty((2, BIN_COUNT, frame_count), dtype=np.complex64)
    for frame in range(frame_count):
        start = frame * HOP_SIZE
        spectra[:, :, frame] = np.fft.rfft(
            padded[:, start : start + FFT_SIZE] * window,
            n=FFT_SIZE,
            axis=1,
        ).astype(np.complex64)
    return spectra, window


def istft(spectra: np.ndarray, window: np.ndarray, sample_count: int) -> np.ndarray:
    frame_count = spectra.shape[2]
    padded_count = (frame_count - 1) * HOP_SIZE + FFT_SIZE
    output = np.zeros((2, padded_count), dtype=np.float32)
    weight = np.zeros(padded_count, dtype=np.float32)
    window_squared = window * window
    for frame in range(frame_count):
        start = frame * HOP_SIZE
        signal = np.fft.irfft(spectra[:, :, frame], n=FFT_SIZE, axis=1).astype(np.float32)
        output[:, start : start + FFT_SIZE] += signal * window
        weight[start : start + FFT_SIZE] += window_squared
    valid = weight > 1e-8
    output[:, valid] /= weight[valid]
    pad = FFT_SIZE // 2
    return output[:, pad : pad + sample_count]


def infer_masks(compiled, mixture: np.ndarray) -> np.ndarray:
    frame_count = mixture.shape[2]
    masks = np.zeros((2, BIN_COUNT, frame_count), dtype=np.float32)
    for chunk_start in range(0, frame_count, CHUNK_FRAMES):
        usable = min(CHUNK_FRAMES, frame_count - chunk_start)
        model_input = np.zeros((1, 2, BIN_COUNT, CHUNK_FRAMES), dtype=np.float32)
        magnitude = np.abs(mixture[:, :, chunk_start : chunk_start + usable])
        model_input[0, :, :, :usable] = magnitude
        target = compiled({"mix_magnitude": model_input})["target_magnitude"][0, :, :, :usable]
        np.divide(target, magnitude, out=masks[:, :, chunk_start : chunk_start + usable], where=magnitude > 1e-6)
    return np.clip(masks, 0.0, 1.0)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("model", type=Path)
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)

    timings: dict[str, float] = {}
    started = time.monotonic()
    samples = read_pcm(args.input)
    timings["decode_seconds"] = time.monotonic() - started

    started = time.monotonic()
    mixture_spectrum, window = stft(samples)
    timings["stft_seconds"] = time.monotonic() - started

    started = time.monotonic()
    core = Core()
    model = core.read_model(args.model)
    compiled = core.compile_model(
        model,
        "CPU",
        {"PERFORMANCE_HINT": "LATENCY", "INFERENCE_NUM_THREADS": 2},
    )
    timings["compile_seconds"] = time.monotonic() - started

    started = time.monotonic()
    masks = infer_masks(compiled, mixture_spectrum)
    timings["inference_seconds"] = time.monotonic() - started

    started = time.monotonic()
    vocal_spectrum = mixture_spectrum * masks
    instrumental_spectrum = mixture_spectrum - vocal_spectrum
    vocals = istft(vocal_spectrum, window, samples.shape[1])
    instrumental = istft(instrumental_spectrum, window, samples.shape[1])
    timings["istft_seconds"] = time.monotonic() - started

    reconstructed = vocals + instrumental
    error = samples - reconstructed
    signal_power = float(np.mean(samples * samples))
    error_power = float(np.mean(error * error))
    reconstruction_snr = float("inf") if error_power == 0.0 else 10.0 * np.log10(signal_power / error_power)

    write_pcm_atomic(args.output / "vocals.wav", vocals)
    write_pcm_atomic(args.output / "instrumental.wav", instrumental)
    write_pcm_atomic(args.output / "recombined.wav", reconstructed)

    report = {
        "model": str(args.model),
        "input": str(args.input),
        "duration_seconds": samples.shape[1] / SAMPLE_RATE,
        "frames": mixture_spectrum.shape[2],
        "timings": timings,
        "total_processing_seconds": sum(timings.values()),
        "realtime_factor": sum(timings.values()) / (samples.shape[1] / SAMPLE_RATE),
        "reconstruction_snr_db": reconstruction_snr,
        "reconstruction_max_abs_error": float(np.max(np.abs(error))),
        "vocal_rms": float(np.sqrt(np.mean(vocals * vocals))),
        "instrumental_rms": float(np.sqrt(np.mean(instrumental * instrumental))),
        "peak_rss_kib": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss,
    }
    temporary = args.output / "report.json.tmp"
    temporary.write_text(json.dumps(report, indent=2) + "\n")
    temporary.replace(args.output / "report.json")
    print(json.dumps(report, indent=2), flush=True)


if __name__ == "__main__":
    main()
