# Models & Custom APIs

`timf` does not bundle machine learning models in the binary. Download the engines you need inside **Settings**, or point `timf` to a compatible API endpoint.

## Local Models

| Role | Model | Approx. Size | Best For | License |
| --- | --- | --- | --- | --- |
| VAD | TEN-VAD | 324 KB | Required for local speech segmentation | Apache-2.0 |
| ASR | FireRedASR2 CTC INT8 *(default)* | ~740 MB | Fast, high-accuracy Chinese / English code-switching | Apache-2.0 |
| ASR | Parakeet TDT 0.6B v3 INT8 | ~640 MB | Very fast English & European languages with punctuation | CC BY 4.0 |
| ASR | Qwen3-ASR 0.6B (GGUF) | ~972 MB | Multilingual & Chinese dialects (lightweight) | Apache-2.0 |
| ASR | Qwen3-ASR 1.7B (GGUF) | ~2.40 GB | Multilingual & Chinese dialects (highest accuracy) | Apache-2.0 |
| Translation | HY-MT1.5 1.8B `Q4_K_M` *(default)* | ~1.06 GB | Balanced offline speed and quality with glossary | Hunyuan Community |
| Translation | HY-MT1.5 1.8B `Q6_K` / `Q8_0` | 1.37 / 1.78 GB | Higher precision when RAM/VRAM is plentiful | Hunyuan Community |
| Speaker | 3D-Speaker CAM++ (zh/en) | ~27 MB | Anonymous session-local speaker attribution | Apache-2.0 |

> All files are downloaded on explicit click with size + SHA-256 verification, mirror probing, and resume support.

## Custom Recognition API

Under **Settings → Speech Recognition**, select **Custom Recognition API** and fill in the service URL, model ID, and optional API key. Protocol selection is automatic based on URL and model:

1. **OpenAI-compatible `/v1/audio/transcriptions`**: Supports optional streaming output. Translation uses the engine configured in **Settings → Translation**.
2. **Gemini-compatible endpoints**: Sends audio and returns original text + translation in one streaming response. Works with direct Google Gemini endpoints or compatible local loopback proxies.
3. **Audio-chat models** (`/v1/chat/completions` with audio input): Returns original text + translation in one request.

Security notes:
- Non-local / non-LAN URLs must use `https://`.
- URLs with embedded credentials (`user:pass@`) or query secrets are rejected.
- API keys are stored in Windows Credential Manager (`timf/asr/api_key` and `timf/translation/api_key`).

## Online Translation API

Under **Settings → Translation**, configure any OpenAI Chat Completions compatible endpoint. Supports SSE streaming, model discovery, connection test, and up to **50 glossary terms** (`source=target`). You can also supply the translation API key via the `TIMF_API_KEY` environment variable.

## Developer Benchmark Flags

```powershell
# Measure local ASR load/decode time and RTF (writes <wav>.out)
timf.exe --asr-bench=path\to\sample_16k_mono.wav

# Measure local translation speed per line (writes <lines>.out)
timf.exe --translate-bench=path\to\lines.txt
```

`examples/asr_smoke.rs` and `examples/segment_eval.rs` expect local model files and WAV samples under `models/`. Pass explicit paths or download the matching models first.
