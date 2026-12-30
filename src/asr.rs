//! ASR engines: FireRedASR2 CTC, Parakeet TDT v3, and Qwen3-ASR (0.6B / 1.7B).

use std::ffi::CString;
use std::num::NonZeroU32;
use std::pin::pin;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context as _, Result};
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::{LlamaChatMessage, LlamaChatTemplate, LlamaModel};
use llama_cpp_2::mtmd::{
    MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputText, mtmd_default_marker,
};
use llama_cpp_2::sampling::LlamaSampler;
use sherpa_onnx::{
    OfflineFireRedAsrCtcModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
    OfflineTransducerModelConfig,
};

use crate::asr_models::{AsrModelSpec, Engine};

const QWEN_CTX: u32 = 4096;

pub struct Recognizer {
    engine: EngineImpl,
    preview_interval: Duration,
    /// Maximum trailing audio used for a preview; 0 means the full chunk.
    preview_window: usize,
}

enum EngineImpl {
    Sherpa(OfflineRecognizer),
    Qwen(QwenAsr),
}

struct QwenAsr {
    model: LlamaModel,
    mtmd: Mutex<MtmdContext>,
    template: LlamaChatTemplate,
    hotwords: Vec<String>,
    language: Option<String>,
    threads: i32,
    use_gpu: bool,
}

impl Recognizer {
    pub fn new(
        spec: &AsrModelSpec,
        config: &crate::config::AsrConfig,
        threads: usize,
        language: Option<String>,
        hotwords: Vec<String>,
    ) -> Result<Self> {
        Self::with_fallback(spec, |use_gpu| {
            Self::load(spec, config, threads, &language, &hotwords, use_gpu)
        })
    }

    /// Keep the initialized context with its model for the lifetime of the worker.
    pub fn with_session<T>(
        spec: &AsrModelSpec,
        config: &crate::config::AsrConfig,
        threads: usize,
        language: Option<String>,
        hotwords: Vec<String>,
        run: impl FnOnce(RecognizerSession<'_>) -> T,
    ) -> Result<T> {
        let mut run = Some(run);
        Self::with_fallback(spec, |use_gpu| {
            let recognizer = Self::load(spec, config, threads, &language, &hotwords, use_gpu)?;
            let session = recognizer.session().context("创建 ASR 推理上下文")?;
            tracing::info!(model = spec.id, use_gpu, "ASR session initialized");
            Ok(run.take().unwrap()(session))
        })
    }

    fn with_fallback<T>(
        spec: &AsrModelSpec,
        mut initialize: impl FnMut(bool) -> Result<T>,
    ) -> Result<T> {
        let use_gpu = if matches!(spec.engine, Engine::Qwen3) {
            crate::llama_backend::shared()?;
            crate::llama_backend::gpu_enabled()
        } else {
            false
        };
        match initialize(use_gpu) {
            Err(gpu_error) if use_gpu => {
                tracing::warn!("Qwen3 GPU initialization failed; using CPU: {gpu_error:#}");
                initialize(false)
                    .with_context(|| format!("GPU 初始化失败（{gpu_error:#}），CPU 回退也失败"))
            }
            outcome => outcome,
        }
    }

    fn load(
        spec: &AsrModelSpec,
        config: &crate::config::AsrConfig,
        threads: usize,
        language: &Option<String>,
        hotwords: &[String],
        use_gpu: bool,
    ) -> Result<Self> {
        match spec.engine {
            Engine::Api => {
                anyhow::bail!("该识别模型由在线音频后端提供")
            }
            Engine::FireRedAsr => {
                let directory = crate::asr_models::model_dir(config, spec);
                let mut recognizer = OfflineRecognizerConfig::default();
                recognizer.model_config.fire_red_asr_ctc = OfflineFireRedAsrCtcModelConfig {
                    model: Some(
                        directory
                            .join("model.int8.onnx")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                };
                recognizer.model_config.tokens =
                    Some(directory.join("tokens.txt").to_string_lossy().into_owned());
                recognizer.model_config.num_threads = threads.max(1) as i32;
                let inner = OfflineRecognizer::create(&recognizer)
                    .context("create FireRedASR2 CTC recognizer")?;
                Ok(Self {
                    engine: EngineImpl::Sherpa(inner),
                    preview_interval: Duration::from_millis(750),
                    preview_window: 5 * 16_000,
                })
            }
            Engine::Parakeet => {
                let directory = crate::asr_models::model_dir(config, spec);
                let mut recognizer = OfflineRecognizerConfig::default();
                recognizer.model_config.transducer = OfflineTransducerModelConfig {
                    encoder: Some(
                        directory
                            .join("encoder.int8.onnx")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    decoder: Some(
                        directory
                            .join("decoder.int8.onnx")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    joiner: Some(
                        directory
                            .join("joiner.int8.onnx")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                };
                recognizer.model_config.tokens =
                    Some(directory.join("tokens.txt").to_string_lossy().into_owned());
                recognizer.model_config.model_type = Some("nemo_transducer".to_owned());
                recognizer.model_config.num_threads = threads.max(1) as i32;
                let inner = OfflineRecognizer::create(&recognizer)
                    .context("create Parakeet TDT v3 recognizer")?;
                Ok(Self {
                    engine: EngineImpl::Sherpa(inner),
                    preview_interval: Duration::from_millis(650),
                    preview_window: 6 * 16_000,
                })
            }
            Engine::Qwen3 => {
                let directory = crate::asr_models::model_dir(config, spec);
                let model_path = directory.join(spec.files[0].name);
                let mmproj_path = directory.join(spec.files[1].name);
                let backend = crate::llama_backend::shared()?;
                let model_params = if use_gpu {
                    LlamaModelParams::default().with_n_gpu_layers(u32::MAX)
                } else {
                    // Zero layers alone can still leave Vulkan devices attached to the model.
                    LlamaModelParams::default()
                        .with_n_gpu_layers(0)
                        .with_devices(&[])?
                };
                let model_params = pin!(model_params);
                let model = LlamaModel::load_from_file(backend, &model_path, &model_params)
                    .with_context(|| format!("load {}", model_path.display()))?;
                let mtmd_params = MtmdContextParams {
                    use_gpu,
                    print_timings: false,
                    n_threads: threads.max(1) as i32,
                    media_marker: CString::new(mtmd_default_marker())?,
                    image_min_tokens: -1,
                    image_max_tokens: -1,
                };
                let mtmd = MtmdContext::init_from_file(
                    &mmproj_path.to_string_lossy(),
                    &model,
                    &mtmd_params,
                )
                .with_context(|| format!("load {}", mmproj_path.display()))?;
                anyhow::ensure!(
                    mtmd.support_audio(),
                    "Qwen3-ASR mmproj does not support audio"
                );
                let template = model
                    .chat_template(None)
                    .context("Qwen3-ASR chat template")?;
                let (preview_interval, preview_window) = if spec.id == "qwen3-asr-1.7b" {
                    (Duration::from_millis(5000), 6 * 16_000)
                } else {
                    (Duration::from_millis(2500), 8 * 16_000)
                };
                Ok(Self {
                    engine: EngineImpl::Qwen(QwenAsr {
                        model,
                        mtmd: Mutex::new(mtmd),
                        template,
                        hotwords: hotwords.to_vec(),
                        language: language.clone(),
                        threads: threads.max(1) as i32,
                        use_gpu,
                    }),
                    preview_interval,
                    preview_window,
                })
            }
        }
    }

    pub fn preview_interval(&self) -> Duration {
        self.preview_interval
    }

    /// Preview only the trailing window for expensive engines; final blocks use
    /// the full audio.
    pub fn preview_samples<'a>(&self, samples: &'a [f32]) -> &'a [f32] {
        if self.preview_window == 0 || samples.len() <= self.preview_window {
            samples
        } else {
            &samples[samples.len() - self.preview_window..]
        }
    }

    /// Create a reusable decoding session (caches Qwen3-ASR's KV allocation).
    pub fn session(&self) -> Result<RecognizerSession<'_>> {
        let qwen_ctx = match &self.engine {
            EngineImpl::Sherpa(_) => None,
            EngineImpl::Qwen(qwen) => Some(qwen.new_context()?),
        };
        Ok(RecognizerSession {
            recognizer: self,
            qwen_ctx,
        })
    }

    /// Transcribe 16 kHz mono samples. Returns the text as produced by the model.
    #[allow(dead_code)]
    pub fn transcribe(&self, samples_16k: &[f32]) -> Result<String> {
        self.session()?.transcribe(samples_16k)
    }
}

pub struct RecognizerSession<'a> {
    recognizer: &'a Recognizer,
    qwen_ctx: Option<LlamaContext<'a>>,
}

impl<'a> RecognizerSession<'a> {
    pub fn recognizer(&self) -> &'a Recognizer {
        self.recognizer
    }

    pub fn transcribe(&mut self, samples_16k: &[f32]) -> Result<String> {
        self.transcribe_interruptible(samples_16k, || false)
            .map(|text| text.unwrap_or_default())
    }

    /// Yield speculative previews to finalized speech between native decode calls.
    pub fn transcribe_interruptible(
        &mut self,
        samples_16k: &[f32],
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<String>> {
        if cancelled() {
            return Ok(None);
        }
        match &self.recognizer.engine {
            EngineImpl::Sherpa(recognizer) => {
                let stream = recognizer.create_stream();
                stream.accept_waveform(16_000, samples_16k);
                recognizer.decode(&stream);
                let result = stream
                    .get_result()
                    .context("recognizer returned no result")?;
                Ok((!cancelled()).then(|| result.text.trim().to_string()))
            }
            EngineImpl::Qwen(qwen) => {
                let ctx = match &mut self.qwen_ctx {
                    Some(ctx) => ctx,
                    None => self.qwen_ctx.insert(qwen.new_context()?),
                };
                let res = qwen.transcribe_with_ctx(ctx, samples_16k, cancelled);
                if res.is_err() {
                    // Discard potentially tainted context state on decode error.
                    self.qwen_ctx = None;
                }
                res
            }
        }
    }
}

impl QwenAsr {
    fn new_context(&self) -> Result<LlamaContext<'_>> {
        let backend = crate::llama_backend::shared()?;
        let threads = self.threads;
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(QWEN_CTX))
            .with_n_batch(512)
            .with_n_threads(threads)
            .with_n_threads_batch(threads)
            .with_offload_kqv(self.use_gpu)
            .with_op_offload(self.use_gpu);
        Ok(self.model.new_context(backend, params)?)
    }

    fn transcribe_with_ctx(
        &self,
        ctx: &mut LlamaContext<'_>,
        samples: &[f32],
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<String>> {
        let mut mtmd = self
            .mtmd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ctx.clear_kv_cache();
        let marker = mtmd_default_marker();
        // Qwen3-ASR takes recognition context in the system message and an
        // optional language prefix in the assistant turn, as in its official API.
        let messages = [
            LlamaChatMessage::new("system".to_owned(), self.hotwords.join(", "))?,
            LlamaChatMessage::new("user".to_owned(), marker.to_owned())?,
        ];
        let mut prompt = self
            .model
            .apply_chat_template(&self.template, &messages, true)?;
        prompt.push_str(language_prefix(self.language.as_deref()));
        if cancelled() {
            return Ok(None);
        }
        let bitmap = MtmdBitmap::from_audio_data(samples)?;
        let chunks = mtmd.tokenize(
            MtmdInputText {
                text: prompt,
                add_special: true,
                parse_special: true,
            },
            &[&bitmap],
        )?;
        if cancelled() {
            return Ok(None);
        }
        let start_past = chunks.eval_chunks(&mut mtmd, ctx, 0, 0, 512, true)?;
        drop(mtmd);
        let mut sampler = LlamaSampler::greedy();
        let mut batch = LlamaBatch::new(1, 1);
        let mut output = Vec::new();
        for n_past in (start_past..).take(256) {
            if cancelled() {
                return Ok(None);
            }
            let token = sampler.sample(ctx, -1);
            sampler.accept(token);
            if self.model.vocab().is_eog(token) {
                break;
            }
            output.push(token);
            batch.clear();
            batch.add(token, n_past, &[0], true)?;
            ctx.decode(&mut batch)?;
        }
        let bytes = self.model.vocab().detokenize(&output, true, false);
        let raw = String::from_utf8_lossy(&bytes);
        let text = raw
            .split_once("<asr_text>")
            .map(|(_, text)| text)
            .unwrap_or(&raw)
            .trim();
        Ok(Some(text.to_owned()))
    }
}

fn language_prefix(language: Option<&str>) -> &'static str {
    match language {
        Some("ko") => "language Korean<asr_text>",
        Some("ja") => "language Japanese<asr_text>",
        Some("en") => "language English<asr_text>",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen_language_prefix_forces_only_the_selected_language() {
        assert_eq!(language_prefix(None), "");
        assert_eq!(language_prefix(Some("ko")), "language Korean<asr_text>");
        assert_eq!(language_prefix(Some("ja")), "language Japanese<asr_text>");
        assert_eq!(language_prefix(Some("en")), "language English<asr_text>");
    }
}
