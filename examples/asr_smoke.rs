//! Smoke test: transcribe one WAV file with FireRedASR2 CTC (INT8, CPU).
//!
//! Usage:
//!   cargo run --example asr_smoke -- models/test_wavs/zh.wav [model_dir]

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context as _, Result};
use sherpa_onnx::{
    OfflineFireRedAsrCtcModelConfig, OfflineRecognizer, OfflineRecognizerConfig, Wave,
};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let wav_path = args.next().context("usage: asr_smoke <wav> [model_dir]")?;
    let model_dir = args
        .next()
        .unwrap_or_else(|| "models/firered-asr2".to_string());
    let model_dir = PathBuf::from(model_dir);
    anyhow::ensure!(
        std::path::Path::new(&wav_path).is_file(),
        "WAV file not found: {wav_path}\nProvide any 16 kHz mono WAV file path, e.g.:\n  cargo run --example asr_smoke -- path/to/sample.wav models/firered-asr2"
    );
    anyhow::ensure!(
        model_dir.join("model.int8.onnx").is_file() && model_dir.join("tokens.txt").is_file(),
        "FireRedASR2 model files not found under {}.\nDownload them via Settings or see docs/models-and-apis.md.",
        model_dir.display()
    );

    let wave = Wave::read(&wav_path).with_context(|| format!("read wav {wav_path}"))?;
    let audio_seconds = wave.num_samples() as f32 / wave.sample_rate() as f32;
    println!(
        "audio: {audio_seconds:.2}s @ {} Hz, {} samples",
        wave.sample_rate(),
        wave.num_samples()
    );

    let mut config = OfflineRecognizerConfig::default();
    config.model_config.fire_red_asr_ctc = OfflineFireRedAsrCtcModelConfig {
        model: Some(
            model_dir
                .join("model.int8.onnx")
                .to_string_lossy()
                .into_owned(),
        ),
    };
    config.model_config.tokens = Some(model_dir.join("tokens.txt").to_string_lossy().into_owned());
    config.model_config.num_threads = std::env::var("TIMF_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2);

    let load_started = Instant::now();
    let recognizer =
        OfflineRecognizer::create(&config).context("create FireRedASR2 recognizer failed")?;
    let load_ms = load_started.elapsed().as_millis();

    let decode_started = Instant::now();
    let stream = recognizer.create_stream();
    stream.accept_waveform(wave.sample_rate(), wave.samples());
    recognizer.decode(&stream);
    let decode_ms = decode_started.elapsed().as_millis();

    let result = stream
        .get_result()
        .context("recognizer returned no result")?;

    println!("load:   {load_ms} ms");
    println!(
        "decode: {decode_ms} ms (RTF {:.3})",
        decode_ms as f32 / 1000.0 / audio_seconds.max(0.001)
    );
    println!("text:   {}", result.text);
    Ok(())
}
