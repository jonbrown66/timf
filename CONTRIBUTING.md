# Contributing to timf

Thank you for helping improve `timf`! Bug reports, documentation fixes, model benchmarks, and pull requests are all welcome.

## Development Environment (Windows x64)

You will need:

1. **Rust stable 1.88+** with `x86_64-pc-windows-msvc`, `rustfmt`, and `clippy`.
2. **CMake** and Visual Studio Build Tools (C++ workload).
3. **libclang** (required by `llama-cpp-sys-2` bindgen):
   ```powershell
   python -m pip install --user libclang
   ```
4. **Git long paths** (required to check out `llama.cpp`):
   ```powershell
   git config --global core.longpaths true
   ```
5. *(Optional, for Vulkan builds)* Official **Vulkan SDK**, setting `VULKAN_SDK` or passing `-VulkanSdk` to `scripts/package.ps1`.

> `sherpa-onnx` uses prebuilt static MSVC-MT libraries. `.cargo/config.toml` sets `target-feature=+crt-static` and `CMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded` so C/C++ and Rust link cleanly.

## Common Commands

```powershell
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo run -- --settings=about
```

Note: `examples/asr_smoke.rs` and `examples/segment_eval.rs` expect local model files and WAV fixtures under `models/`. Download the corresponding models or pass explicit paths.

## Pull Request Guidelines

- Keep changes focused; avoid unrelated refactors or adding new dependencies without justification.
- Never commit API keys, personal paths, build artifacts, or model binaries.
- Add or update unit tests for behavioral changes (e.g., config migrations, URL/security checks, parsing/export).
- Document any new `unsafe` block with a clear `// SAFETY:` comment.
- Run `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, and `cargo test --all-targets --locked` before submitting.

## Security Issues

Do not open public issues for vulnerabilities — see [SECURITY.md](SECURITY.md).
