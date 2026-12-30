//! Local speaker attribution using 3D-Speaker CAM++ (zh/en advanced) via sherpa-onnx.
//! Speaker IDs are anonymous, local to the session, and span audio sources.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use sherpa_onnx::{SpeakerEmbeddingExtractor, SpeakerEmbeddingExtractorConfig};

use crate::download::{DownloadControl, Source};

const MODEL_NAME: &str = "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";
const MODEL_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx";
const MODEL_HF_REPO: &str = "csukuangfj/speaker-embedding-models";
const MODEL_HF_REV: &str = "7829dca2f727a909e19d85983779c16db91a8f98";
const MODEL_BYTES: u64 = 28_281_165;
const MODEL_SHA256: &str = "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b";

const SAMPLE_RATE: usize = 16_000;
const MIN_SAMPLES: usize = SAMPLE_RATE / 2;
const MAX_SAMPLES: usize = 20 * SAMPLE_RATE;

fn portable_models_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    if dir.join("portable").is_file() {
        Some(dir.join("data").join("models"))
    } else {
        None
    }
}

fn appdata_model_path() -> Result<PathBuf> {
    if let Some(dir) = portable_models_dir() {
        return Ok(dir.join(MODEL_NAME));
    }
    let appdata = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(PathBuf::from(appdata)
        .join("timf")
        .join("models")
        .join(MODEL_NAME))
}

/// Default model location. Prefers `models/<MODEL_NAME>` next to the executable
/// or working directory if present, otherwise `%APPDATA%\timf\models\<MODEL_NAME>`.
pub fn model_path() -> PathBuf {
    let rel = Path::new("models").join(MODEL_NAME);
    if let Some(exe_candidate) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(&rel)))
        && exe_candidate
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() == MODEL_BYTES)
    {
        return exe_candidate;
    }
    if rel
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == MODEL_BYTES)
    {
        return rel;
    }
    if let Some(dir) = portable_models_dir() {
        return dir.join(MODEL_NAME);
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
        .join("timf")
        .join("models")
        .join(MODEL_NAME)
}

/// Cheap availability check; the download verifies the full SHA-256 separately.
pub fn ready() -> bool {
    model_path()
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == MODEL_BYTES)
}

/// Explicit blocking download via the shared verified downloader into `%APPDATA%\timf\models\`.
pub fn download() -> Result<()> {
    let destination = appdata_model_path()?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .user_agent(concat!("timf/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build voiceprint download client")?;
    let sources = [
        Source::new(
            "HF 镜像",
            format!("https://hf-mirror.com/{MODEL_HF_REPO}/resolve/{MODEL_HF_REV}/{MODEL_NAME}"),
        ),
        Source::new("GitHub", MODEL_URL),
        Source::new(
            "Hugging Face",
            format!("https://huggingface.co/{MODEL_HF_REPO}/resolve/{MODEL_HF_REV}/{MODEL_NAME}"),
        ),
    ];
    let control = Arc::new(DownloadControl::new());
    crate::download::fetch(
        &client,
        &sources,
        &destination,
        MODEL_BYTES,
        MODEL_SHA256,
        &control,
        |_| {},
    )
}

pub struct SpeakerAttributor {
    extractor: SpeakerEmbeddingExtractor,
    clusters: Clusters,
}

impl SpeakerAttributor {
    /// Load the 3D-Speaker CAM++ ONNX model through sherpa-onnx on the CPU.
    pub fn new(path: &Path) -> Result<Self> {
        let config = SpeakerEmbeddingExtractorConfig {
            model: Some(
                path.to_str()
                    .context("voiceprint model path is not Unicode")?
                    .to_owned(),
            ),
            num_threads: 2,
            debug: false,
            provider: Some("cpu".to_owned()),
        };
        let extractor = SpeakerEmbeddingExtractor::create(&config)
            .context("create CAM++ speaker embedding extractor")?;
        ensure!(extractor.dim() > 0, "invalid speaker embedding dimension");
        Ok(Self {
            extractor,
            clusters: Clusters::default(),
        })
    }

    /// Assign a stable 1-based ID to normalized 16 kHz mono samples.
    /// Very short clips (< 0.5 s) are unlabelled. New voices need at least 2 seconds;
    /// shorter clips can still join an existing voice at cosine similarity >= .5.
    pub fn assign(&mut self, samples: &[f32]) -> Result<Option<u32>> {
        ensure!(
            samples.iter().all(|sample| sample.is_finite()),
            "non-finite voiceprint audio"
        );
        let count = samples.len().min(MAX_SAMPLES);
        if count < MIN_SAMPLES {
            return Ok(None);
        }
        let stream = self
            .extractor
            .create_stream()
            .context("create speaker embedding stream")?;
        stream.accept_waveform(SAMPLE_RATE as i32, &samples[..count]);
        stream.input_finished();
        if !self.extractor.is_ready(&stream) {
            return Ok(None);
        }
        let mut embedding = self
            .extractor
            .compute(&stream)
            .context("compute speaker embedding")?;
        normalize(&mut embedding)?;
        self.clusters.assign(&embedding, count >= 2 * SAMPLE_RATE)
    }
}

fn normalize(vector: &mut [f32]) -> Result<()> {
    ensure!(!vector.is_empty(), "empty voiceprint embedding");
    ensure!(
        vector.iter().all(|value| value.is_finite()),
        "non-finite voiceprint embedding"
    );
    let norm = vector
        .iter()
        .map(|&value| f64::from(value).powi(2))
        .sum::<f64>()
        .sqrt();
    ensure!(norm > 0.0 && norm.is_finite(), "empty voiceprint embedding");
    for value in vector {
        *value = (f64::from(*value) / norm) as f32;
    }
    Ok(())
}

#[derive(Default)]
struct Clusters {
    sums: Vec<Vec<f64>>,
}

impl Clusters {
    fn assign(&mut self, vector: &[f32], can_start: bool) -> Result<Option<u32>> {
        let mut best = None;
        let mut best_similarity = f64::NEG_INFINITY;
        for (index, sum) in self.sums.iter().enumerate() {
            if sum.len() != vector.len() {
                continue;
            }
            let norm = sum.iter().map(|value| value * value).sum::<f64>().sqrt();
            let dot = vector
                .iter()
                .zip(sum)
                .map(|(&value, &sum)| f64::from(value) * sum)
                .sum::<f64>();
            let similarity = dot / norm;
            if similarity > best_similarity {
                best_similarity = similarity;
                best = Some(index);
            }
        }
        if let Some(index) = best.filter(|_| best_similarity >= 0.5) {
            for (sum, &value) in self.sums[index].iter_mut().zip(vector) {
                *sum += f64::from(value);
            }
            return Ok(Some(u32::try_from(index + 1)?));
        }
        if !can_start {
            return Ok(None);
        }
        let id = u32::try_from(self.sums.len() + 1).context("too many speaker clusters")?;
        self.sums
            .push(vector.iter().map(|&v| f64::from(v)).collect());
        Ok(Some(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cluster_duration_threshold_and_centroid_update() {
        const DIM: usize = 512;
        let mut clusters = Clusters::default();
        let mut first = vec![0.0; DIM];
        first[0] = 1.0;
        let mut second = vec![0.0; DIM];
        second[1] = 1.0;
        assert_eq!(clusters.assign(&first, false).unwrap(), None);
        assert_eq!(clusters.assign(&first, true).unwrap(), Some(1));
        assert_eq!(clusters.assign(&second, false).unwrap(), None);
        assert_eq!(clusters.assign(&second, true).unwrap(), Some(2));
        let mut boundary = vec![0.0; DIM];
        boundary[0] = 0.5;
        boundary[2] = 0.75f32.sqrt();
        assert_eq!(clusters.assign(&boundary, false).unwrap(), Some(1));
        assert_eq!(clusters.sums[0][0], 1.5);
        assert_eq!(clusters.assign(&first, false).unwrap(), Some(1));
        let mut invalid = vec![0.0; DIM];
        assert!(normalize(&mut invalid).is_err());
        invalid[0] = f32::NAN;
        assert!(normalize(&mut invalid).is_err());
    }
}
