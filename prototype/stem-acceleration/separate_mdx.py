#!/usr/bin/env python
"""PROTOTYPE ONLY: bounded MDX-Net two-stem separation via NumPy/OpenVINO."""

import argparse
import json
from pathlib import Path
import resource
import time
import wave

import numpy as np
from openvino import Core


SAMPLE_RATE = 44_100
FFT_SIZE = 5120
HOP_SIZE = 1024
FREQUENCY_BINS = 2560
MODEL_FRAMES = 256
CHUNK_SAMPLES = HOP_SIZE * (MODEL_FRAMES - 1)
TRIM_SAMPLES = FFT_SIZE // 2
OVERLAP = 0.25
STEP_SAMPLES = int((1.0 - OVERLAP) * CHUNK_SAMPLES)
COMPENSATION = 1.01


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


def stft(chunk: np.ndarray, window: np.ndarray) -> np.ndarray:
    """Match torch.stft(center=True) and UVR's real/imag channel ordering."""
    padded = np.pad(chunk, ((0, 0), (TRIM_SAMPLES, TRIM_SAMPLES)), mode="reflect")
    frames = np.lib.stride_tricks.sliding_window_view(padded, FFT_SIZE, axis=1)
    frames = frames[:, ::HOP_SIZE, :]
    if frames.shape[1] != MODEL_FRAMES:
        raise RuntimeError(f"unexpected STFT frame count: {frames.shape[1]}")
    spectrum = np.fft.rfft(frames * window, n=FFT_SIZE, axis=-1)
    spectrum = spectrum[:, :, :FREQUENCY_BINS]
    model_input = np.empty((1, 4, FREQUENCY_BINS, MODEL_FRAMES), dtype=np.float32)
    model_input[0, 0] = spectrum[0].real.T
    model_input[0, 1] = spectrum[0].imag.T
    model_input[0, 2] = spectrum[1].real.T
    model_input[0, 3] = spectrum[1].imag.T
    model_input[:, :, :3, :] = 0.0
    return model_input


def istft(model_output: np.ndarray, window: np.ndarray) -> np.ndarray:
    """Match torch.istft(center=True) for the model's truncated spectrum."""
    spectrum = np.zeros((2, MODEL_FRAMES, FFT_SIZE // 2 + 1), dtype=np.complex64)
    spectrum[0, :, :FREQUENCY_BINS] = (
        model_output[0, 0].T + 1j * model_output[0, 1].T
    )
    spectrum[1, :, :FREQUENCY_BINS] = (
        model_output[0, 2].T + 1j * model_output[0, 3].T
    )
    frames = np.fft.irfft(spectrum, n=FFT_SIZE, axis=-1).astype(np.float32)
    padded_samples = CHUNK_SAMPLES + 2 * TRIM_SAMPLES
    signal = np.zeros((2, padded_samples), dtype=np.float32)
    weight = np.zeros(padded_samples, dtype=np.float32)
    window_squared = window * window
    for frame_index in range(MODEL_FRAMES):
        start = frame_index * HOP_SIZE
        signal[:, start : start + FFT_SIZE] += frames[:, frame_index] * window
        weight[start : start + FFT_SIZE] += window_squared
    valid = weight > 1e-8
    signal[:, valid] /= weight[valid]
    return signal[:, TRIM_SAMPLES : TRIM_SAMPLES + CHUNK_SAMPLES]


def demix(compiled, mixture: np.ndarray) -> tuple[np.ndarray, int, float]:
    pad = CHUNK_SAMPLES - 2 * TRIM_SAMPLES + TRIM_SAMPLES
    pad -= mixture.shape[1] % (CHUNK_SAMPLES - 2 * TRIM_SAMPLES)
    padded = np.concatenate(
        (
            np.zeros((2, TRIM_SAMPLES), dtype=np.float32),
            mixture,
            np.zeros((2, pad), dtype=np.float32),
        ),
        axis=1,
    )
    result = np.zeros((2, padded.shape[1]), dtype=np.float32)
    divider = np.zeros(padded.shape[1], dtype=np.float32)
    window = np.hanning(FFT_SIZE + 1)[:-1].astype(np.float32)
    inference_seconds = 0.0
    chunk_count = 0

    for start in range(0, padded.shape[1], STEP_SAMPLES):
        end = min(start + CHUNK_SAMPLES, padded.shape[1])
        actual = end - start
        chunk = np.zeros((2, CHUNK_SAMPLES), dtype=np.float32)
        chunk[:, :actual] = padded[:, start:end]
        model_input = stft(chunk, window)
        inference_started = time.monotonic()
        model_output = compiled({"input": model_input})["output"]
        inference_seconds += time.monotonic() - inference_started
        predicted = istft(model_output, window)
        overlap_window = np.hanning(actual).astype(np.float32)
        result[:, start:end] += predicted[:, :actual] * overlap_window
        divider[start:end] += overlap_window
        chunk_count += 1

    valid = divider > 1e-8
    result[:, valid] /= divider[valid]
    result = result[:, TRIM_SAMPLES:-TRIM_SAMPLES]
    return result[:, : mixture.shape[1]], chunk_count, inference_seconds


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("model", type=Path)
    parser.add_argument("input", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)

    timings: dict[str, float] = {}
    started = time.monotonic()
    mixture = read_pcm(args.input)
    timings["decode_seconds"] = time.monotonic() - started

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
    instrumental_raw, chunk_count, inference_seconds = demix(compiled, mixture)
    timings["demix_seconds"] = time.monotonic() - started
    timings["inference_seconds"] = inference_seconds

    instrumental = instrumental_raw * COMPENSATION
    vocals = mixture - instrumental
    reconstructed = vocals + instrumental
    error = mixture - reconstructed
    signal_power = float(np.mean(mixture * mixture))
    error_power = float(np.mean(error * error))
    reconstruction_snr = float("inf") if error_power == 0.0 else 10.0 * np.log10(signal_power / error_power)

    write_pcm_atomic(args.output / "vocals.wav", vocals)
    write_pcm_atomic(args.output / "instrumental.wav", instrumental)
    write_pcm_atomic(args.output / "recombined.wav", reconstructed)

    processing_seconds = timings["decode_seconds"] + timings["compile_seconds"] + timings["demix_seconds"]
    report = {
        "model": str(args.model),
        "input": str(args.input),
        "duration_seconds": mixture.shape[1] / SAMPLE_RATE,
        "chunk_count": chunk_count,
        "parameters": {
            "fft_size": FFT_SIZE,
            "hop_size": HOP_SIZE,
            "frequency_bins": FREQUENCY_BINS,
            "model_frames": MODEL_FRAMES,
            "overlap": OVERLAP,
            "compensation": COMPENSATION,
        },
        "timings": timings,
        "total_processing_seconds": processing_seconds,
        "realtime_factor": processing_seconds / (mixture.shape[1] / SAMPLE_RATE),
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
