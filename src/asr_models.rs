//! Optional ASR model catalogue, paths, readiness and downloads.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use async_channel::{Receiver, Sender, TrySendError};

use crate::download::{DownloadControl, DownloadStatus, Source};

const FIRERED_REPO: &str = "csukuangfj2/sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25";
const FIRERED_REV: &str = "423be1acfdc5d8aaa5a485fb6263fe4ea8570b06";
const PARAKEET_REPO: &str = "csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8";
const PARAKEET_REV: &str = "1b9656b62082e659d631466eedad15e7fa75b2e0";
const QWEN_06B_REPO: &str = "ggml-org/Qwen3-ASR-0.6B-GGUF";
const QWEN_06B_REV: &str = "b98bf4381df3b400b929dcaff0dc83b6dafe221b";
const QWEN_06B_MS_REV: &str = "0d9f3fc743e072629872858883bca089035aff1e";
const QWEN_17B_REPO: &str = "ggml-org/Qwen3-ASR-1.7B-GGUF";
const QWEN_17B_REV: &str = "3b2c29585c2180452ccb14d3b6b58127f352400d";
const QWEN_17B_MS_REV: &str = "cb3c7bffeb9af54ad88cf0e7a7168f25f6aa1827";

pub const VAD_NAME: &str = "ten-vad.onnx";
const VAD_URL: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/ten-vad.onnx";
const VAD_MIRROR_URL: &str = "https://gh-proxy.com/https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/ten-vad.onnx";
const VAD_BYTES: u64 = 332_211;
const VAD_SHA: &str = "718cb7eef47e3cf5ddbe7e967a7503f46b8b469c0706872f494dfa921b486206";

fn modelscope_url(repo: &str, revision: &str, name: &str) -> String {
    format!("https://modelscope.cn/api/v1/models/{repo}/repo?Revision={revision}&FilePath={name}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    FireRedAsr,
    Parakeet,
    Qwen3,
    Api,
}

pub struct ModelFile {
    pub name: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
    /// Previously shipped verified (bytes, sha256) pairs kept compatible on disk.
    pub compat: &'static [(u64, &'static str)],
}

pub struct AsrModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub engine: Engine,
    /// Hugging Face repository that holds `files`.
    pub repo: &'static str,
    /// Pinned Hugging Face commit SHA so bytes always match `sha256`.
    pub rev: &'static str,
    /// Pinned ModelScope commit SHA when a ModelScope mirror is enabled.
    pub ms_rev: &'static str,
    pub files: &'static [ModelFile],
}

static FIRERED_FILES: [ModelFile; 2] = [
    ModelFile {
        name: "model.int8.onnx",
        bytes: 775_861_420,
        sha256: "ca3dbabd82170110cc0b343c2890866d449984bc9cd92b9a18371ff80a81bb99",
        compat: &[],
    },
    ModelFile {
        name: "tokens.txt",
        bytes: 79_172,
        sha256: "1bc613de2112d257e61a349c3e72d1b1a9cf19c33d3ca954197ad2171e5ea07b",
        compat: &[],
    },
];

static PARAKEET_FILES: [ModelFile; 4] = [
    ModelFile {
        name: "encoder.int8.onnx",
        bytes: 653_312_901,
        sha256: "75746d7d8c3c386eb12e4a853f97bc821c577f2635aba078777ed3466c5dfd2f",
        compat: &[],
    },
    ModelFile {
        name: "decoder.int8.onnx",
        bytes: 11_845_274,
        sha256: "0222a86147299d4dee90edf95b6d13827edb42ad8b7c9cf0b2582f030937c0b5",
        compat: &[],
    },
    ModelFile {
        name: "joiner.int8.onnx",
        bytes: 6_355_277,
        sha256: "cbd02f3696e9944970111fb439d9c3fd365a80374565f13f2b9c7007d253fc98",
        compat: &[],
    },
    ModelFile {
        name: "tokens.txt",
        bytes: 93_939,
        sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
        compat: &[],
    },
];

static QWEN_FILES: [ModelFile; 2] = [
    ModelFile {
        name: "Qwen3-ASR-0.6B-Q8_0.gguf",
        bytes: 804_749_536,
        sha256: "05c9e10cecb37f6fc0cac0e786195dba82f12c15021f0b8a09473dbf3b6f090d",
        compat: &[(
            804_749_248,
            "bca259818b50ca7c4c05e9bdb35a5dc04fa039653a6d6f3f0f331f96f6aa1971",
        )],
    },
    ModelFile {
        name: "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf",
        bytes: 214_392_544,
        sha256: "3b5e371a03e7d14bc1b5a66f38ff3c5eec3a99b3f96deb72b3814da9adafb16d",
        compat: &[(
            214_392_480,
            "41a342b5e4c514e968cb756de6cd1b7be39eff43c44c57a2ef5fc6522e36603d",
        )],
    },
];

static QWEN_17B_FILES: [ModelFile; 2] = [
    ModelFile {
        name: "Qwen3-ASR-1.7B-Q8_0.gguf",
        bytes: 2_165_035_232,
        sha256: "cd5f5ce9d7c9c03ff47d54d7f2726e63a39e61e3001640c5d08b6e4d3aed1e6d",
        compat: &[(
            2_165_034_944,
            "58e22d0532d4eacaf034cfac17a6fed159f37c41390c710186783be439d1fc57",
        )],
    },
    ModelFile {
        name: "mmproj-Qwen3-ASR-1.7B-Q8_0.gguf",
        bytes: 355_709_376,
        sha256: "24eaf9a96fa94fe36ed0c1de68d44cccdb3f2229ee614e5b1b5bab951bc37883",
        compat: &[(
            355_709_344,
            "46c1d533af3f354ceb37ce855dbceff7da7fa7cf1e6a523df3b13440bd164c0d",
        )],
    },
];

pub static MODELS: [AsrModelSpec; 5] = [
    AsrModelSpec {
        id: "firered-asr2",
        label: "中英高速版（FireRedASR2）",
        note: "推荐 · 约 740 MB · 中英口音又快又准",
        engine: Engine::FireRedAsr,
        repo: FIRERED_REPO,
        rev: FIRERED_REV,
        ms_rev: "",
        files: &FIRERED_FILES,
    },
    AsrModelSpec {
        id: "parakeet-tdt-v3",
        label: "英文极速版（Parakeet v3）",
        note: "英文/欧语 · 约 640 MB · 极速且自带标点",
        engine: Engine::Parakeet,
        repo: PARAKEET_REPO,
        rev: PARAKEET_REV,
        ms_rev: "",
        files: &PARAKEET_FILES,
    },
    AsrModelSpec {
        id: "qwen3-asr-0.6b",
        label: "多语均衡版（Qwen3 0.6B）",
        note: "多语/方言 · 约 1.02 GB · 精度与速度均衡",
        engine: Engine::Qwen3,
        repo: QWEN_06B_REPO,
        rev: QWEN_06B_REV,
        ms_rev: QWEN_06B_MS_REV,
        files: &QWEN_FILES,
    },
    AsrModelSpec {
        id: "qwen3-asr-1.7b",
        label: "多语最高精（Qwen3 1.7B）",
        note: "多语/方言 · 约 2.52 GB · 最高精度，建议独显",
        engine: Engine::Qwen3,
        repo: QWEN_17B_REPO,
        rev: QWEN_17B_REV,
        ms_rev: QWEN_17B_MS_REV,
        files: &QWEN_17B_FILES,
    },
    AsrModelSpec {
        id: "custom-api",
        label: "自定义识别 API",
        note: "连接在线或本机音频识别服务",
        engine: Engine::Api,
        repo: "",
        rev: "",
        ms_rev: "",
        files: &[],
    },
];

pub const DEFAULT_MODEL_ID: &str = "firered-asr2";

pub fn selected(id: Option<&str>) -> &'static AsrModelSpec {
    let id = id.unwrap_or(DEFAULT_MODEL_ID);
    MODELS
        .iter()
        .find(|model| model.id == id)
        .unwrap_or(&MODELS[0])
}

fn appdata_models() -> PathBuf {
    crate::diagnostics::models_dir().unwrap_or_default()
}

fn base_dir(config: &crate::config::AsrConfig) -> PathBuf {
    match &config.model_dir {
        Some(dir) => crate::models::resolve(dir),
        None => appdata_models(),
    }
}

pub fn model_dir(config: &crate::config::AsrConfig, spec: &AsrModelSpec) -> PathBuf {
    match spec.engine {
        Engine::FireRedAsr | Engine::Parakeet | Engine::Qwen3 => base_dir(config).join(spec.id),
        Engine::Api => vad_path(config)
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf(),
    }
}

pub fn vad_path(config: &crate::config::AsrConfig) -> PathBuf {
    if config.model_dir.is_some() {
        crate::models::resolve(&config.vad_model)
    } else {
        appdata_models().join(VAD_NAME)
    }
}

pub fn file_path(
    config: &crate::config::AsrConfig,
    spec: &AsrModelSpec,
    file: &ModelFile,
) -> PathBuf {
    model_dir(config, spec).join(file.name)
}

fn file_matches_size(path: &Path, file: &ModelFile) -> bool {
    path.metadata().is_ok_and(|meta| {
        meta.is_file()
            && (meta.len() == file.bytes || file.compat.iter().any(|&(len, _)| meta.len() == len))
    })
}

fn file_matches_compat_hash(path: &Path, file: &ModelFile) -> bool {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;

    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Some(&(_, expected_sha)) = file.compat.iter().find(|&&(len, _)| len == meta.len()) else {
        return false;
    };
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(_) => return false,
        }
    }
    format!("{:x}", hash.finalize()) == expected_sha
}

pub fn files_ready(config: &crate::config::AsrConfig, spec: &AsrModelSpec) -> bool {
    spec.files
        .iter()
        .all(|file| file_matches_size(&file_path(config, spec, file), file))
}

pub fn ready(config: &crate::config::AsrConfig, spec: &AsrModelSpec) -> bool {
    let vad = vad_path(config);
    vad.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == VAD_BYTES)
        && files_ready(config, spec)
}

/// Mirrors for one model file. The fastest is picked per file at download time.
pub fn sources(spec: &AsrModelSpec, file: &ModelFile) -> Vec<Source> {
    match spec.engine {
        Engine::FireRedAsr | Engine::Parakeet => vec![
            Source::new(
                "HF 镜像",
                format!(
                    "https://hf-mirror.com/{}/resolve/{}/{}",
                    spec.repo, spec.rev, file.name
                ),
            ),
            Source::new(
                "Hugging Face",
                format!(
                    "https://huggingface.co/{}/resolve/{}/{}",
                    spec.repo, spec.rev, file.name
                ),
            ),
        ],
        Engine::Qwen3 => vec![
            Source::new(
                "ModelScope",
                modelscope_url(spec.repo, spec.ms_rev, file.name),
            ),
            Source::new(
                "HF 镜像",
                format!(
                    "https://hf-mirror.com/{}/resolve/{}/{}",
                    spec.repo, spec.rev, file.name
                ),
            ),
            Source::new(
                "Hugging Face",
                format!(
                    "https://huggingface.co/{}/resolve/{}/{}",
                    spec.repo, spec.rev, file.name
                ),
            ),
        ],
        Engine::Api => Vec::new(),
    }
}

fn vad_sources() -> [Source; 2] {
    [
        Source::new("GitHub", VAD_URL),
        Source::new("GitHub 镜像", VAD_MIRROR_URL),
    ]
}

pub enum DownloadEvent {
    Progress {
        received: u64,
        total: u64,
        source: Option<&'static str>,
        speed: u64,
    },
    Finished(Result<(), String>),
}

pub fn start(
    config: &crate::config::AsrConfig,
    spec: &'static AsrModelSpec,
    control: Arc<DownloadControl>,
) -> Result<Receiver<DownloadEvent>> {
    let vad = vad_path(config);
    let files: Vec<PathBuf> = spec
        .files
        .iter()
        .map(|file| file_path(config, spec, file))
        .collect();
    let total = VAD_BYTES + spec.files.iter().map(|file| file.bytes).sum::<u64>();
    let (events, receiver) = async_channel::bounded(16);
    let config = config.clone();
    std::thread::Builder::new()
        .name("timf-asr-download".into())
        .spawn(move || {
            let result = run(&config, spec, &vad, &files, total, &control, &events);
            publish_final(
                &events,
                &control,
                DownloadEvent::Finished(result.map_err(|error| error.to_string())),
            );
        })
        .context("spawn ASR model download thread")?;
    Ok(receiver)
}

fn run(
    config: &crate::config::AsrConfig,
    spec: &AsrModelSpec,
    vad: &Path,
    files: &[PathBuf],
    total: u64,
    control: &Arc<DownloadControl>,
    events: &Sender<DownloadEvent>,
) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent(concat!("timf/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("create download client")?;
    if let Some(parent) = vad.parent() {
        std::fs::create_dir_all(parent).context("create VAD directory")?;
    }
    if let Some(parent) = model_dir(config, spec).parent() {
        std::fs::create_dir_all(parent).context("create model directory")?;
    }
    std::fs::create_dir_all(model_dir(config, spec)).context("create model directory")?;

    let mut progress = Progress {
        control,
        events,
        total,
        completed: 0,
        last: Instant::now(),
        last_received: None,
    };
    progress.force();
    crate::download::fetch(
        &client,
        &vad_sources(),
        vad,
        VAD_BYTES,
        VAD_SHA,
        control,
        |received| progress.emit(received),
    )?;
    progress.completed += VAD_BYTES;
    for (file, path) in spec.files.iter().zip(files) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).context("create model directory")?;
        }
        if file_matches_compat_hash(path, file) {
            progress.completed += file.bytes;
            progress.force();
            continue;
        }
        progress.last_received = None;
        crate::download::fetch(
            &client,
            &sources(spec, file),
            path,
            file.bytes,
            file.sha256,
            control,
            |received| progress.emit(received),
        )?;
        progress.completed += file.bytes;
    }
    progress.force();
    Ok(())
}

struct Progress<'a> {
    control: &'a DownloadControl,
    events: &'a Sender<DownloadEvent>,
    total: u64,
    completed: u64,
    last: Instant,
    last_received: Option<u64>,
}

impl Progress<'_> {
    fn emit(&mut self, received: u64) {
        if self.last_received == Some(received) {
            return;
        }
        if self.last_received.is_none() || self.last.elapsed() >= Duration::from_millis(120) {
            self.last = Instant::now();
            self.last_received = Some(received);
            self.send(self.completed + received);
        }
    }

    fn force(&mut self) {
        self.last = Instant::now();
        self.send(self.completed);
    }

    fn send(&self, received: u64) {
        let status: DownloadStatus = self.control.status(received, self.total);
        let _ = self.events.try_send(DownloadEvent::Progress {
            received,
            total: self.total,
            source: status.source,
            speed: status.speed,
        });
    }
}

fn publish_final(
    events: &Sender<DownloadEvent>,
    control: &DownloadControl,
    mut event: DownloadEvent,
) {
    while !control.is_cancelled() {
        match events.try_send(event) {
            Ok(()) | Err(TrySendError::Closed(_)) => return,
            Err(TrySendError::Full(pending)) => event = pending,
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
