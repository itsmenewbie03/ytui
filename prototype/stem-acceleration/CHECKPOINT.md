# Stem acceleration prototype checkpoint

This is throwaway prototype state. Every completed stage is checked before the next begins.

- [x] Worktree created
- [x] Hardware inventoried: i5-1135G7 + Iris Xe (Tiger Lake), 8 GiB shared RAM
- [x] User-local OpenVINO runtime extracted
- [x] OpenVINO reports CPU and GPU devices (`Intel(R) Iris(R) Xe Graphics (iGPU)`)
- [x] Existing INT8 UMX-HQ model compatibility checked
- [ ] Official UMX-HQ model exported with standard LSTM operations
- [x] Short instrumental and vocal reference clips prepared
- [x] CPU benchmark complete
- [x] GPU benchmark complete (rejected: slower, divergent output, teardown SIGSEGV)
- [x] Stem reconstruction complete
- [x] Findings recorded
- [x] Cleaner MDX-Net candidate selected and checksum verified
- [x] MDX-Net CPU reconstruction completed under timeout
- [ ] MDX-Net listening evaluation completed
- [x] MDX-Net licensing basis documented: exact-hash Hugging Face mirror declares MIT

Safety limits:
- Process one 30-second clip at a time.
- Never run CPU and GPU benchmarks concurrently.
- Use one inference request and one stream.
- Write outputs to temporary files, then rename.
- Record each completed result immediately.
