# Third-party notices and model licenses

`timf` links against statically compiled third-party software libraries and
downloads optional machine learning models only upon explicit user action.
Models are not bundled in the application binary or repository.

---

## Core Native & UI Dependencies

### sherpa-onnx
- Project: https://github.com/k2-fsa/sherpa-onnx
- Rust bindings: `sherpa-onnx` / `sherpa-onnx-sys`
- License: Apache License 2.0 (https://www.apache.org/licenses/LICENSE-2.0)

### ONNX Runtime
- Project: https://github.com/microsoft/onnxruntime
- Copyright (c) Microsoft Corporation
- License: MIT License (https://opensource.org/licenses/MIT)

### llama.cpp
- Project: https://github.com/ggml-org/llama.cpp
- Rust bindings: `llama-cpp-2` / `llama-cpp-sys-2` via https://github.com/utilityai/llama-cpp-rs (pinned commit `0364f5da1c6a6ee37f507031f116ce4a09b28594`)
- License: MIT License

### GPUI & gpui-component
- GPUI: https://github.com/zed-industries/zed (Apache License 2.0)
- gpui-component: https://github.com/longbridge/gpui-component (Apache License 2.0)

### Other Notable Rust Crates
- `reqwest` (Apache-2.0 / MIT), `rustls` (Apache-2.0 / ISC / MIT), `ring` (ISC-style / OpenSSL / BoringSSL notice)
- `wasapi` (MIT), `windows` (MIT / Apache-2.0), `serde` / `serde_json` / `toml` (MIT / Apache-2.0)
- `tracing` / `tracing-subscriber` (MIT), `sha2` (MIT / Apache-2.0), `anyhow` (MIT / Apache-2.0)

> Full transitive dependency licenses can be inspected with `cargo-deny` or `cargo metadata`.

---

## Model Licensing Notes

Models are **not** bundled with `timf` and are downloaded only upon explicit user action. Downstream or commercial users remain responsible for complying with each model's upstream terms — in particular:
- **Tencent HY-MT1.5 1.8B**: governed by the **Tencent Hunyuan Community License** (includes usage and territory terms).
- **NVIDIA Parakeet TDT 0.6B v3**: governed by **CC BY 4.0** (requires attribution).

---

## Speech Recognition & VAD Models (Downloaded on Demand)

### FireRedASR2 CTC (INT8)
Default local Chinese/English speech recognition model converted for `sherpa-onnx`.
- Original project: https://github.com/FireRedTeam/FireRedASR2S
- Converted artifact: https://huggingface.co/csukuangfj2/sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25
- Revision: `423be1acfdc5d8aaa5a485fb6263fe4ea8570b06`
- `model.int8.onnx`: 775,861,420 bytes, SHA-256 `ca3dbabd82170110cc0b343c2890866d449984bc9cd92b9a18371ff80a81bb99`
- `tokens.txt`: 79,172 bytes, SHA-256 `1bc613de2112d257e61a349c3e72d1b1a9cf19c33d3ca954197ad2171e5ea07b`
- License: Apache License 2.0

### NVIDIA NeMo Parakeet TDT 0.6B v3 (INT8)
Optional high-speed English and European language speech recognition model converted for `sherpa-onnx`.
- Original model: https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3
- Converted artifact: https://huggingface.co/csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8
- Revision: `1b9656b62082e659d631466eedad15e7fa75b2e0`
- `encoder.int8.onnx`: 653,312,901 bytes, SHA-256 `75746d7d8c3c386eb12e4a853f97bc821c577f2635aba078777ed3466c5dfd2f`
- `decoder.int8.onnx`: 11,845,274 bytes, SHA-256 `0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5`
- `joiner.int8.onnx`: 6,355,277 bytes, SHA-256 `cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98`
- `tokens.txt`: 93,939 bytes, SHA-256 `d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d`
- License: CC BY 4.0

### TEN-VAD
Low-latency voice activity detection model used for audio segmentation.
- Project: https://github.com/TEN-framework/ten-vad
- Artifact: https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/ten-vad.onnx
- `ten-vad.onnx`: 332,211 bytes, SHA-256 `718cb7eef47e3cf5ddbe7e967a7503f46b8b469c0706872f494dfa921b486206`
- License: Apache License 2.0

### Qwen3-ASR (0.6B / 1.7B GGUF)
Optional high-accuracy multilingual and Chinese dialect recognition models by Alibaba Qwen.
- 0.6B GGUF: https://huggingface.co/ggml-org/Qwen3-ASR-0.6B-GGUF (`b98bf4381df3b400b929dcaff0dc83b6dafe221b`)
- 1.7B GGUF: https://huggingface.co/ggml-org/Qwen3-ASR-1.7B-GGUF (`3b2c29585c2180452ccb14d3b6b58127f352400d`)
- ModelScope mirrors: https://modelscope.cn/models/ggml-org/Qwen3-ASR-0.6B-GGUF · https://modelscope.cn/models/ggml-org/Qwen3-ASR-1.7B-GGUF
- 0.6B Model: 804,749,536 bytes, SHA-256 `05c9e10cecb37f6fc0cac0e786195dba82f12c15021f0b8a09473dbf3b6f090d`
- 0.6B Projector: 214,392,544 bytes, SHA-256 `3b5e371a03e7d14bc1b5a66f38ff3c5eec3a99b3f96deb72b3814da9adafb16d`
- 1.7B Model: 2,165,035,232 bytes, SHA-256 `cd5f5ce9d7c9c03ff47d54d7f2726e63a39e61e3001640c5d08b6e4d3aed1e6d`
- 1.7B Projector: 355,709,376 bytes, SHA-256 `24eaf9a96fa94fe36ed0c1de68d44cccdb3f2229ee614e5b1b5bab951bc37883`
- License: Apache License 2.0

---

## Translation Models (Downloaded on Demand)

### Tencent HY-MT1.5 1.8B (GGUF)
Optional offline translation models by Tencent Hunyuan with terminology intervention and contextual translation.
- Project: https://github.com/Tencent-Hunyuan/HY-MT
- GGUF artifact: https://huggingface.co/tencent/HY-MT1.5-1.8B-GGUF (`265b2e615a7dc9b06c435dc878829ad99a512ba2`)
- ModelScope mirror: https://modelscope.cn/models/Tencent-Hunyuan/HY-MT1.5-1.8B-GGUF
- Q4_K_M (default): 1,133,080,512 bytes, SHA-256 `4383ac0c3c8e476de98ff979c2a3f069f8c4fb385e7860cf2d28da896cc477c7`
- Q6_K: 1,474,785,216 bytes, SHA-256 `c3819200ab9a79cb29b9a05ce8920e2eb01ae7ce520094fc5b57356494f3c641`
- Q8_0: 1,908,528,288 bytes, SHA-256 `6789b06d0902f2f5312c0e1703d56ccbddfcfb6c653d22519b7c720f7db9a98e`
- License: Tencent Hunyuan Community License (see `License.txt` in the upstream repository)

---

## Speaker Embeddings (Downloaded on Demand)

### 3D-Speaker CAM++ (zh/en Advanced ONNX)
Meeting speaker attribution uses the 3D-Speaker CAM++ Chinese/English speaker embedding model via `sherpa-onnx`.
- 3D-Speaker project: https://github.com/modelscope/3D-Speaker
- Artifact: https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx
- `3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx`: 28,281,165 bytes, SHA-256 `53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b`
- License: Apache License 2.0

Speaker grouping is anonymous and session-local; it does not identify real-world identities.

---

## Icons

### Heroicons
Interface icons are derived from Heroicons 2.1.5 (24px solid).
- Project: https://github.com/tailwindlabs/heroicons
- Copyright (c) Tailwind Labs, Inc.
- License: MIT License (https://github.com/tailwindlabs/heroicons/blob/master/LICENSE)

### Material Design Icons
The pin (always on top) icon (`assets/icons/pin.svg`) is derived from Material Design Icons `push_pin`.
- Project: https://github.com/google/material-design-icons
- Copyright (c) Google LLC
- License: Apache License 2.0 (https://www.apache.org/licenses/LICENSE-2.0)
