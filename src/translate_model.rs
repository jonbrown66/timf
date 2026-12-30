//! Local translation model registry and explicit, cancellable download.
//! Mirrors the ASR model flow: user action, size + SHA-256 verification, progress.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use async_channel::{Receiver, Sender, TrySendError};

use crate::download::{DownloadControl, DownloadStatus, Source};

const HF_REPO: &str = "tencent/HY-MT1.5-1.8B-GGUF";
const HF_REV: &str = "265b2e615a7dc9b06c435dc878829ad99a512ba2";
const MS_REPO: &str = "Tencent-Hunyuan/HY-MT1.5-1.8B-GGUF";
const MS_REV: &str = "acac2122e32c8d7e6221fb135f918f6e6c87ce49";

/// One selectable download. All entries share the Tencent HY-MT1.5 1.8B family,
/// so the prompt format and runtime stay identical; quantization varies.
pub struct ModelSpec {
    pub id: &'static str,
    pub file: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

pub static MODELS: [ModelSpec; 3] = [
    ModelSpec {
        id: "hy-mt1.5-1.8b-q4",
        file: "HY-MT1.5-1.8B-Q4_K_M.gguf",
        label: "均衡版（推荐）",
        note: "HY-MT1.5 · 约 1.13 GB · 速度与质量平衡",
        bytes: 1_133_080_512,
        sha256: "4383ac0c3c8e476de98ff979c2a3f069f8c4fb385e7860cf2d28da896cc477c7",
    },
    ModelSpec {
        id: "hy-mt1.5-1.8b-q6",
        file: "HY-MT1.5-1.8B-Q6_K.gguf",
        label: "高精版",
        note: "HY-MT1.5 · 约 1.47 GB · 译文更准，显存适中",
        bytes: 1_474_785_216,
        sha256: "c3819200ab9a79cb29b9a05ce8920e2eb01ae7ce520094fc5b57356494f3c641",
    },
    ModelSpec {
        id: "hy-mt1.5-1.8b-q8",
        file: "HY-MT1.5-1.8B-Q8_0.gguf",
        label: "极精版",
        note: "HY-MT1.5 · 约 1.91 GB · 接近无损，占更多显存",
        bytes: 1_908_528_288,
        sha256: "6789b06d0902f2f5312c0e1703d56ccbddfcfb6c653d22519b7c720f7db9a98e",
    },
];

pub const DEFAULT_MODEL_ID: &str = "hy-mt1.5-1.8b-q4";

pub fn selected(id: Option<&str>) -> &'static ModelSpec {
    let id = id.unwrap_or(DEFAULT_MODEL_ID);
    MODELS
        .iter()
        .find(|model| model.id == id)
        .unwrap_or(&MODELS[0])
}

pub fn model_path(directory: Option<&Path>, spec: &ModelSpec) -> PathBuf {
    let directory = directory.map(Path::to_path_buf).unwrap_or_else(|| {
        crate::diagnostics::models_dir()
            .unwrap_or_default()
            .join("translate")
    });
    directory.join(spec.file)
}

pub fn ready(directory: Option<&Path>, spec: &ModelSpec) -> bool {
    model_path(directory, spec)
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == spec.bytes)
}

pub enum DownloadEvent {
    Progress {
        received: u64,
        total: u64,
        source: Option<&'static str>,
        speed: u64,
    },
    Finished(Result<PathBuf, String>),
}

pub fn sources(spec: &ModelSpec) -> Vec<Source> {
    vec![
        Source::new(
            "ModelScope",
            format!(
                "https://modelscope.cn/api/v1/models/{MS_REPO}/repo?Revision={MS_REV}&FilePath={}",
                spec.file
            ),
        ),
        Source::new(
            "Hugging Face",
            format!(
                "https://huggingface.co/{HF_REPO}/resolve/{HF_REV}/{}",
                spec.file
            ),
        ),
        Source::new(
            "HF 镜像",
            format!(
                "https://hf-mirror.com/{HF_REPO}/resolve/{HF_REV}/{}",
                spec.file
            ),
        ),
    ]
}

pub fn start(
    directory: Option<PathBuf>,
    spec: &'static ModelSpec,
    control: Arc<DownloadControl>,
) -> Result<Receiver<DownloadEvent>> {
    let path = model_path(directory.as_deref(), spec);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create translation model directory")?;
    }
    let sources = sources(spec);
    let (events, receiver) = async_channel::bounded(16);
    std::thread::Builder::new()
        .name("timf-translate-download".into())
        .spawn(move || {
            let result = run(&sources, &path, spec, &control, &events);
            publish_final(
                &events,
                &control,
                DownloadEvent::Finished(result.map_err(|error| error.to_string())),
            );
        })
        .context("spawn translation model download thread")?;
    Ok(receiver)
}

fn run(
    sources: &[Source],
    path: &Path,
    spec: &ModelSpec,
    control: &Arc<DownloadControl>,
    events: &Sender<DownloadEvent>,
) -> Result<PathBuf> {
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent(concat!("timf/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("create download client")?;
    let mut last = Instant::now();
    let mut sent = None;
    crate::download::fetch(
        &client,
        sources,
        path,
        spec.bytes,
        spec.sha256,
        control,
        |received| {
            if sent == Some(received) && received != spec.bytes {
                return;
            }
            if last.elapsed() < Duration::from_millis(120) && received != spec.bytes {
                return;
            }
            last = Instant::now();
            sent = Some(received);
            let status: DownloadStatus = control.status(received, spec.bytes);
            let _ = events.try_send(DownloadEvent::Progress {
                received,
                total: spec.bytes,
                source: status.source,
                speed: status.speed,
            });
        },
    )?;
    Ok(path.to_path_buf())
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
