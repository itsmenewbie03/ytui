# Stem acceleration prototype findings

## Question

Can ytui reconstruct useful vocal/instrumental stems with UMX-HQ on this laptop,
and should its Intel Iris Xe GPU accelerate the model?

## Hardware

- Intel Core i5-1135G7, 4 cores / 8 threads, AVX2 and AVX-512
- Intel Tiger Lake Iris Xe integrated GPU
- 7.6 GiB shared RAM
- OpenVINO 2026.5 and Intel compute runtime extracted locally for the prototype

## Model

The existing 9 MiB `vocals_umxhq_int8.onnx` imports and compiles on both OpenVINO
CPU and GPU. It contains dynamically quantized recurrent operations. Official
UMX-HQ weights are MIT-licensed (Zenodo record 3370489).

## One 22.29-second model chunk

| Device | Compile | Inference | Real-time factor | Peak RSS |
| --- | ---: | ---: | ---: | ---: |
| CPU, 2 threads | 0.26 s | 0.23 s | 0.010x | 339 MiB |
| Iris Xe GPU | 3.21 s | 2.37 s | 0.106x | 523 MiB |

The GPU process wrote its result and then crashed during OpenVINO teardown with
`SIGSEGV`. For identical deterministic input, its output mean also differed
materially from CPU (`0.3585` versus `0.2112`). Do not use this INT8 graph on
the GPU and do not select GPU automatically.

## CPU stem reconstruction

The prototype retains the mixture phase, applies the predicted vocal mask,
reconstructs both spectra with inverse STFT, and defines accompaniment as the
spectral residual. The two stems therefore sum back to the original signal.

| Reference | Duration | Total processing | Real-time factor | Peak RSS | Reconstruction SNR |
| --- | ---: | ---: | ---: | ---: | ---: |
| Demucs test clip | 20.0 s | 1.63 s | 0.082x | 475 MiB | 140.1 dB |
| Vocal music excerpt | 25.0 s | 1.36 s | 0.054x | 515 MiB | 140.4 dB |

The vocal excerpt produced substantial signal in both stems (vocal RMS `0.0808`,
instrumental RMS `0.1563`). Listening evaluation is still required for leakage
and artifacts, but the reconstruction pipeline and performance are viable.

## Decision

1. Prototype production stemming on CPU first using the existing UMX-HQ INT8
   model and a two-thread inference limit.
2. Keep stemmed transitions opt-in and always fall back to standard Automix.
3. Do not ship Iris Xe acceleration for the current model.
4. A separately exported FP16 model with standard LSTM operations may be tested
   later, but GPU support is not required: CPU performance already exceeds the
   preparation target by a wide margin.

## Durable artifacts

Generated audio and raw JSON results are intentionally ignored by Git and live
under `prototype/stem-acceleration/results/` in this worktree.
