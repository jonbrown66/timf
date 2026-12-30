//! Compare VAD segmentation settings on known WAV files.
//!
//! For each silence/max-duration combination this concatenates the ASR text of
//! all finalized segments and measures character-level divergence from a
//! one-shot transcription of the whole file. Lower divergence means segment
//! boundaries lost or duplicated less text; it is not a CER/WER benchmark.
//!
//! Usage:
//!   cargo run --example segment_eval -- [model_dir] [wav ...]

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use sherpa_onnx::{
    OfflineFireRedAsrCtcModelConfig, OfflineRecognizer, OfflineRecognizerConfig, Wave,
};

#[path = "../src/segmenter.rs"]
#[allow(dead_code)]
mod segmenter;

use segmenter::{Segmenter, SpeechUpdate};

fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        Some("--help" | "-h") => {
            println!("Usage:");
            println!("  cargo run --example segment_eval -- <model_dir> <wav> [wav ...]");
            println!("  cargo run --example segment_eval -- --check-samples");
            println!("  cargo run --example segment_eval -- --check-speech-focus");
            println!("See docs/models-and-apis.md for model download instructions.");
            return Ok(());
        }
        Some("--check-samples") => return check_samples(),
        Some("--check-speech-focus") => return check_speech_focus(),
        _ => {}
    }
    let mut args = std::env::args().skip(1);
    let model_dir = args
        .next()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("models/firered-asr2"));
    let mut wavs: Vec<PathBuf> = args.map(PathBuf::from).collect();
    if wavs.is_empty() {
        wavs = ["ko", "ja", "en"]
            .iter()
            .map(|name| PathBuf::from(format!("models/test_wavs/{name}.wav")))
            .collect();
    }
    let vad_model = PathBuf::from("models/ten-vad.onnx");
    anyhow::ensure!(
        vad_model.is_file(),
        "TEN-VAD model not found at {}.\nDownload it via Settings or see docs/models-and-apis.md.",
        vad_model.display()
    );
    anyhow::ensure!(
        model_dir.join("model.int8.onnx").is_file() && model_dir.join("tokens.txt").is_file(),
        "FireRedASR2 model files not found under {}.\nPass explicit paths: cargo run --example segment_eval -- <model_dir> <wav ...>",
        model_dir.display()
    );
    for wav in &wavs {
        anyhow::ensure!(
            wav.is_file(),
            "Sample WAV not found: {}.\nPass explicit 16 kHz mono WAV paths: cargo run --example segment_eval -- <model_dir> <wav ...>",
            wav.display()
        );
    }

    let recognizer = build_recognizer(&model_dir)?;
    println!("silence_ms max_s  file  segs  max_seg_s  chars  full_chars  divergence  capped");
    for wav in &wavs {
        let path = wav.to_str().context("wav path is not valid UTF-8")?;
        let wave = Wave::read(path).with_context(|| format!("read {}", wav.display()))?;
        anyhow::ensure!(
            wave.sample_rate() == 16_000,
            "{} is not 16 kHz",
            wav.display()
        );
        let samples = wave.samples();
        let full = normalize(&transcribe(&recognizer, samples));
        for silence_ms in [250, 300, 450] {
            for max_seconds in [3.0, 4.0, 5.0, 8.0] {
                let mut segmenter = Segmenter::new(
                    &vad_model,
                    0.5,
                    silence_ms as f32 / 1000.0,
                    0.25,
                    max_seconds,
                )?;
                let mut chunks = Vec::new();
                for window in samples.chunks(1_600) {
                    for update in segmenter.push(window) {
                        if let SpeechUpdate::Final(chunk) = update {
                            chunks.push(chunk);
                        }
                    }
                }
                for update in segmenter.flush() {
                    if let SpeechUpdate::Final(chunk) = update {
                        chunks.push(chunk);
                    }
                }
                let pad_start = std::env::var("TIMF_SEG_PAD")
                    .ok()
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let pad_end = std::env::var("TIMF_SEG_PAD_END")
                    .ok()
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(pad_start);
                let texts: Vec<String> = chunks
                    .iter()
                    .map(|chunk| {
                        if pad_start == 0 && pad_end == 0 {
                            return transcribe(&recognizer, &chunk.samples);
                        }
                        let mut padded = vec![0.0; pad_start];
                        padded.extend_from_slice(&chunk.samples);
                        let end = padded.len() + pad_end;
                        padded.resize(end, 0.0);
                        transcribe(&recognizer, &padded)
                    })
                    .collect();
                let joined = normalize(&texts.join(""));
                let max_segment = chunks
                    .iter()
                    .map(|chunk| chunk.samples.len() as f32 / 16_000.0)
                    .fold(0.0, f32::max);
                let capped = chunks.iter().filter(|chunk| chunk.truncated).count();
                if std::env::var("TIMF_SEG_PRINT").is_ok() {
                    println!("  text: {}", texts.join(" | "));
                }
                println!(
                    "{silence_ms:>10} {max_seconds:>5.1}  {:>4}  {:>6}  {:>8.2}  {:>5}  {:>10}  {:>10.4}  {capped:>6}",
                    wav.file_stem().unwrap_or_default().to_string_lossy(),
                    chunks.len(),
                    max_segment,
                    joined.chars().count(),
                    full.chars().count(),
                    divergence(&joined, &full),
                );
            }
        }
    }
    Ok(())
}

fn check_speech_focus() -> Result<()> {
    let vad_model = Path::new("models/ten-vad.onnx");
    let recognizer = build_recognizer(Path::new("models/firered-asr2"))?;
    let recognize = |samples: &[f32]| -> Result<String> {
        let mut segmenter = Segmenter::for_capture(vad_model, 0.3, 5.0)?;
        let mut chunks = Vec::new();
        for packet in samples.chunks(317) {
            chunks.extend(segmenter.push(packet));
        }
        chunks.extend(segmenter.flush());
        Ok(normalize(
            &chunks
                .into_iter()
                .filter_map(|update| match update {
                    SpeechUpdate::Final(chunk) => Some(transcribe(&recognizer, &chunk.samples)),
                    _ => None,
                })
                .collect::<String>(),
        ))
    };
    let hum = |i: usize| 0.05 * (std::f32::consts::TAU * i as f32 / 320.0).sin();
    let noise: Vec<_> = (0..48_000)
        .map(|i| hum(i) + if i % 2_300 < 4 { 0.25 } else { 0.0 })
        .collect();
    let mut segmenter = Segmenter::for_capture(vad_model, 0.3, 5.0)?;
    let mut updates = Vec::new();
    for packet in noise.chunks(317) {
        updates.extend(segmenter.push(packet));
    }
    updates.extend(segmenter.flush());
    anyhow::ensure!(
        !updates
            .iter()
            .any(|update| matches!(update, SpeechUpdate::Final(_))),
        "noise triggered ASR"
    );
    for language in ["ko", "en"] {
        let wave = Wave::read(&format!("models/test_wavs/{language}.wav"))
            .context("read speech sample")?;
        let expected = normalize(&transcribe(&recognizer, wave.samples()));
        let mixed: Vec<_> = wave
            .samples()
            .iter()
            .enumerate()
            .map(|(i, &x)| x + hum(i))
            .collect();
        for (label, samples) in [("clean", wave.samples()), ("hum", mixed.as_slice())] {
            let actual = recognize(samples)?;
            let difference = divergence(&actual, &expected);
            println!("{language} {label}: transcript divergence {difference:.3}");
            anyhow::ensure!(
                !actual.is_empty() && difference <= 0.2,
                "{language} {label}: speech was lost"
            );
        }
    }
    Ok(())
}

/// Local, sample-exact regression checks; no ASR or service is needed.
fn check_samples() -> Result<()> {
    for language in ["ko", "ja", "en", "zh"] {
        let wave = Wave::read(&format!("models/test_wavs/{language}.wav"))
            .context("read regression WAV")?;
        let samples = wave.samples();
        let mut segmenter = Segmenter::new(Path::new("models/ten-vad.onnx"), 0.5, 0.3, 0.25, 1.0)?;
        let mut finals = Vec::new();
        for packet in samples.chunks(317) {
            for update in segmenter.push(packet) {
                if let SpeechUpdate::Final(chunk) = update {
                    finals.push(chunk);
                }
            }
        }
        for update in segmenter.flush() {
            if let SpeechUpdate::Final(chunk) = update {
                finals.push(chunk);
            }
        }
        for _ in 0..3 {
            anyhow::ensure!(segmenter.flush().is_empty(), "duplicate stop");
        }
        let mut previous_end = 0;
        let mut forced_end = None;
        let mut capped = 0;
        for chunk in &finals {
            let start = chunk.start_sample as usize;
            let end = start + chunk.samples.len();
            anyhow::ensure!(
                end <= samples.len(),
                "padding leaked: {end} > {}",
                samples.len()
            );
            anyhow::ensure!(
                chunk.samples == samples[start..end],
                "sample mismatch {language} {start}..{end}"
            );
            anyhow::ensure!(
                start >= previous_end,
                "overlap {language}: {start} < {previous_end}"
            );
            if let Some(boundary) = forced_end {
                anyhow::ensure!(
                    start == boundary,
                    "forced gap {language}: {boundary}..{start}"
                );
            }
            forced_end = chunk.truncated.then_some(end);
            capped += usize::from(chunk.truncated);
            previous_end = end;
        }
        println!(
            "{language}: samples={} finals={} capped={capped} last_end={previous_end} exact=true repeated_stop=empty",
            samples.len(),
            finals.len()
        );
    }
    // Stop in the middle of real speech with every relevant window remainder;
    // resume the same object to exercise native resets and global offsets.
    let wave = Wave::read("models/test_wavs/en.wav").context("read stop WAV")?;
    let speech = &wave.samples()[16_000..32_000];
    let mut segmenter = Segmenter::new(Path::new("models/ten-vad.onnx"), 0.5, 0.3, 0.25, 1.0)?;
    let mut timeline = Vec::new();
    let mut total_finals = 0;
    for len in [15_360, 15_361, 15_677, 15_871, 16_000] {
        let base = timeline.len();
        timeline.extend_from_slice(&speech[..len]);
        let mut updates = Vec::new();
        for packet in speech[..len].chunks(317) {
            updates.extend(segmenter.push(packet));
        }
        updates.extend(segmenter.flush());
        let mut last_end = base;
        for update in updates {
            match update {
                SpeechUpdate::Preview(chunk) => {
                    let start = chunk.start_sample as usize;
                    anyhow::ensure!(
                        chunk.samples == timeline[start..start + chunk.samples.len()],
                        "preview padding/mismatch"
                    );
                }
                SpeechUpdate::Final(chunk) => {
                    let start = chunk.start_sample as usize;
                    let end = start + chunk.samples.len();
                    anyhow::ensure!(start == last_end, "stop gap/overlap {last_end}..{start}");
                    anyhow::ensure!(
                        end <= timeline.len() && chunk.samples == timeline[start..end],
                        "stop padding/mismatch"
                    );
                    last_end = end;
                    total_finals += 1;
                }
                SpeechUpdate::Ended(_) => {}
            }
        }
        anyhow::ensure!(
            last_end == timeline.len(),
            "lost stop tail {last_end} != {}",
            timeline.len()
        );
        for _ in 0..3 {
            anyhow::ensure!(segmenter.flush().is_empty(), "stop duplicate");
        }
        println!(
            "stop/resume: remainder={} range={base}..{last_end} exact=true tail=complete repeated_stop=empty",
            len % 512
        );
    }
    println!(
        "stop/resume: finals={total_finals} samples={} gaps=0 overlaps=0",
        timeline.len()
    );
    let continuous = speech.repeat(4);
    let mut segmenter = Segmenter::new(Path::new("models/ten-vad.onnx"), 0.5, 0.3, 0.25, 0.75)?;
    let mut updates = Vec::new();
    for packet in continuous.chunks(317) {
        updates.extend(segmenter.push(packet));
    }
    updates.extend(segmenter.flush());
    let mut end = 0;
    let mut cuts = 0;
    for update in updates {
        if let SpeechUpdate::Final(chunk) = update {
            let start = chunk.start_sample as usize;
            anyhow::ensure!(start == end, "continuous gap/overlap {end}..{start}");
            end = start + chunk.samples.len();
            anyhow::ensure!(
                chunk.samples == continuous[start..end],
                "continuous samples differ"
            );
            cuts += usize::from(chunk.truncated);
        }
    }
    anyhow::ensure!(
        cuts >= 3 && end == continuous.len(),
        "continuous tail/cuts: {end} {cuts}"
    );
    println!("continuous: samples={end} cuts={cuts} gaps=0 overlaps=0 tail=complete");
    // Stop exactly on a forced boundary, then just after it. In particular,
    // the 1-sample remainder cannot independently satisfy min_speech_duration;
    // continuity must come from the retained detector context, not fake silence.
    let mut segmenter = Segmenter::new(Path::new("models/ten-vad.onnx"), 0.5, 0.3, 0.25, 0.75)?;
    let mut timeline = Vec::new();
    for len in [12_288, 12_289, 12_605, 12_799, 12_800, 24_577] {
        let base = timeline.len();
        timeline.extend_from_slice(&continuous[..len]);
        let mut updates = Vec::new();
        for packet in continuous[..len].chunks(317) {
            updates.extend(segmenter.push(packet));
        }
        updates.extend(segmenter.flush());
        let mut end = base;
        let mut cuts = 0;
        for update in updates {
            if let SpeechUpdate::Final(chunk) = update {
                let start = chunk.start_sample as usize;
                anyhow::ensure!(start == end, "forced stop gap/overlap {end}..{start}");
                end = start + chunk.samples.len();
                anyhow::ensure!(
                    end <= timeline.len() && chunk.samples == timeline[start..end],
                    "forced stop sample mismatch/padding"
                );
                cuts += usize::from(chunk.truncated);
            }
        }
        anyhow::ensure!(
            cuts > 0 && end == timeline.len(),
            "lost forced stop tail: {end}"
        );
        anyhow::ensure!(segmenter.flush().is_empty(), "forced stop duplicate");
        println!(
            "forced stop/resume: len={len} range={base}..{end} cuts={cuts} gaps=0 overlaps=0 tail=complete"
        );
    }
    Ok(())
}

fn build_recognizer(model_dir: &Path) -> Result<OfflineRecognizer> {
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
    OfflineRecognizer::create(&config).context("create FireRedASR2 recognizer")
}

fn transcribe(recognizer: &OfflineRecognizer, samples: &[f32]) -> String {
    let stream = recognizer.create_stream();
    stream.accept_waveform(16_000, samples);
    recognizer.decode(&stream);
    stream
        .get_result()
        .map(|result| result.text)
        .unwrap_or_default()
}

/// Keep only letters and digits so punctuation/word-spacing differences do not
/// dominate the comparison.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn divergence(a: &str, b: &str) -> f32 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0; b.len() + 1];
    for (i, ac) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, bc) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ac != bc);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()] as f32 / a.len().max(b.len()) as f32
}
