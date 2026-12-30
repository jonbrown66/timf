//! ASR engines: FireRedASR2 CTC, Parakeet TDT v3, and Qwen3-ASR (0.6B / 1.7B).

use std::ffi::CString;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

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

/// 5–10 s audio chunks + bounded hotwords + 256 output tokens stay well inside 1536,
/// cutting KV cache allocation & zeroing by ~62.5% compared to 4096.
const QWEN_CTX: u32 = 1536;
const MAX_QWEN_HOTWORDS_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    model_id: &'static str,
    model_dir: PathBuf,
    threads: usize,
    use_gpu: bool,
    fingerprint: Vec<(u64, Option<SystemTime>)>,
}

struct CachedRecognizer {
    key: CacheKey,
    recognizer: Recognizer,
}

struct CacheSlot {
    entry: Option<CachedRecognizer>,
    generation: u64,
}

static MODEL_CACHE: Mutex<CacheSlot> = Mutex::new(CacheSlot {
    entry: None,
    generation: 0,
});
static LOAD_LOCK: Mutex<()> = Mutex::new(());
static ASR_LOADING_GATE: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn model_fingerprint(dir: &Path, spec: &AsrModelSpec) -> Vec<(u64, Option<SystemTime>)> {
    spec.files
        .iter()
        .map(|file| {
            dir.join(file.name)
                .metadata()
                .map(|m| (m.len(), m.modified().ok()))
                .unwrap_or((0, None))
        })
        .collect()
}

pub(crate) fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::Acquire)
}

/// Signal background prewarm threads to stop and drop any cached ASR model outside the lock.
pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    let (_, cvar) = &ASR_LOADING_GATE;
    cvar.notify_all();
    clear_cache();
}

/// RAII guard tracking active cold ASR model loading so local translation can stagger disk I/O.
pub(crate) struct LoadingGuard(());

impl Drop for LoadingGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &ASR_LOADING_GATE;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            cvar.notify_all();
        }
    }
}

pub(crate) fn begin_loading() -> LoadingGuard {
    let (lock, _) = &ASR_LOADING_GATE;
    let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
    *count += 1;
    LoadingGuard(())
}

/// Wait briefly while an uncached ASR model is loading from disk so two 1 GB+
/// GGUF loads do not thrash SSD bandwidth at the same time.
pub(crate) fn wait_while_loading(max_wait: Duration, cancelled: impl Fn() -> bool) {
    let (lock, cvar) = &ASR_LOADING_GATE;
    let deadline = Instant::now() + max_wait;
    let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
    while *count > 0 && !cancelled() && !is_shutting_down() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let step = remaining.min(Duration::from_millis(50));
        let (guard, _) = cvar
            .wait_timeout(count, step)
            .unwrap_or_else(|e| e.into_inner());
        count = guard;
    }
}

/// Tune CPU thread count for the selected ASR engine without inverting higher explicit values.
pub(crate) fn effective_threads(spec: &AsrModelSpec, configured: usize) -> usize {
    if matches!(spec.engine, Engine::Qwen3) {
        let auto = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 6))
            .unwrap_or(4);
        configured.max(auto)
    } else {
        configured.max(1)
    }
}

fn cache_key(
    spec: &AsrModelSpec,
    config: &crate::config::AsrConfig,
    threads: usize,
    use_gpu: bool,
) -> CacheKey {
    let model_dir = crate::asr_models::model_dir(config, spec);
    let fingerprint = model_fingerprint(&model_dir, spec);
    CacheKey {
        model_id: spec.id,
        model_dir,
        threads: effective_threads(spec, threads),
        use_gpu,
        fingerprint,
    }
}

fn take_cached(key: &CacheKey) -> Option<(Recognizer, u64)> {
    let (hit, evicted) = {
        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if slot.entry.as_ref().is_some_and(|cached| cached.key == *key) {
            let generation = slot.generation;
            (
                slot.entry
                    .take()
                    .map(|cached| (cached.recognizer, generation)),
                None,
            )
        } else {
            // Evict any stale model for a different key so switching models frees RAM/VRAM.
            (None, slot.entry.take())
        }
    };
    drop(evicted);
    hit
}

fn store_cached(key: CacheKey, recognizer: Recognizer, expected_generation: u64) {
    let replaced = {
        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if slot.generation == expected_generation && !is_shutting_down() {
            slot.entry.replace(CachedRecognizer { key, recognizer })
        } else {
            Some(CachedRecognizer { key, recognizer })
        }
    };
    drop(replaced);
}

fn cache_generation() -> u64 {
    MODEL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .generation
}

/// Fast check for whether the selected local ASR model is already warm in memory.
pub fn is_cached(spec: &AsrModelSpec, config: &crate::config::AsrConfig) -> bool {
    if matches!(spec.engine, Engine::Api) {
        return false;
    }
    let want_gpu = matches!(spec.engine, Engine::Qwen3) && crate::llama_backend::gpu_enabled();
    let expected = cache_key(spec, config, config.num_threads, want_gpu);
    let slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    slot.entry
        .as_ref()
        .is_some_and(|cached| cached.key == expected)
}

/// Release any resident ASR model outside the mutex lock.
pub fn clear_cache() {
    let evicted = {
        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        slot.generation = slot.generation.wrapping_add(1);
        slot.entry.take()
    };
    drop(evicted);
}

/// Quietly pre-load the selected local ASR model in a background thread at app startup
/// so the first Start click does not pay the full cold disk load.
pub fn prewarm(spec: &'static AsrModelSpec, config: crate::config::AsrConfig) {
    if is_shutting_down()
        || matches!(spec.engine, Engine::Api)
        || !crate::asr_models::ready(&config, spec)
        || is_cached(spec, &config)
    {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("timf-asr-prewarm".into())
        .spawn(move || {
            let _load_guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if is_shutting_down() || is_cached(spec, &config) {
                return;
            }
            let _gate = begin_loading();
            let generation = cache_generation();
            let started = Instant::now();
            let loaded = Recognizer::with_fallback(spec, |use_gpu| {
                let key = cache_key(spec, &config, config.num_threads, use_gpu);
                let rec = Recognizer::load(spec, &config, key.threads, use_gpu)?;
                Ok((key, rec))
            });
            match loaded {
                Ok((key, rec)) => {
                    if is_shutting_down() {
                        drop(rec);
                        return;
                    }
                    tracing::info!(
                        model = spec.id,
                        use_gpu = key.use_gpu,
                        threads = key.threads,
                        elapsed_ms = started.elapsed().as_millis(),
                        "ASR model prewarmed"
                    );
                    store_cached(key, rec, generation);
                }
                Err(err) => {
                    tracing::warn!(model = spec.id, "ASR prewarm skipped: {err:#}");
                }
            }
        });
}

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
    threads: i32,
    use_gpu: bool,
}

struct RestoreRecognizer {
    key: CacheKey,
    generation: u64,
    recognizer: Option<Recognizer>,
}

impl Drop for RestoreRecognizer {
    fn drop(&mut self) {
        if let Some(recognizer) = self.recognizer.take() {
            store_cached(self.key.clone(), recognizer, self.generation);
        }
    }
}

impl Recognizer {
    pub fn new(
        spec: &AsrModelSpec,
        config: &crate::config::AsrConfig,
        threads: usize,
        _language: Option<String>,
        _hotwords: Vec<String>,
    ) -> Result<Self> {
        let threads = effective_threads(spec, threads);
        Self::with_fallback(spec, |use_gpu| Self::load(spec, config, threads, use_gpu))
    }

    /// Reuse a resident model when possible and return it to the process cache on exit.
    pub fn with_session<T>(
        spec: &AsrModelSpec,
        config: &crate::config::AsrConfig,
        threads: usize,
        language: Option<String>,
        hotwords: Vec<String>,
        run: impl FnOnce(RecognizerSession<'_>) -> T,
    ) -> Result<T> {
        let mut run = Some(run);
        let eff_threads = effective_threads(spec, threads);
        Self::with_fallback(spec, |use_gpu| {
            let key = cache_key(spec, config, eff_threads, use_gpu);
            let started = Instant::now();
            let (recognizer, generation, cache_hit) = {
                let _load_guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((cached, gen_id)) = take_cached(&key) {
                    (cached, gen_id, true)
                } else {
                    let _gate = begin_loading();
                    let gen_id = cache_generation();
                    let loaded = Self::load(spec, config, eff_threads, use_gpu)?;
                    (loaded, gen_id, false)
                }
            };
            let mut holder = RestoreRecognizer {
                key,
                generation,
                recognizer: Some(recognizer),
            };
            let mut session_ok = false;
            let outcome = {
                let rec_ref = holder.recognizer.as_ref().unwrap();
                match rec_ref
                    .session_with(language.clone(), hotwords.clone())
                    .context("创建 ASR 推理上下文")
                {
                    Ok(session) => {
                        session_ok = true;
                        tracing::info!(
                            model = spec.id,
                            use_gpu,
                            threads = eff_threads,
                            cache_hit,
                            elapsed_ms = started.elapsed().as_millis(),
                            "ASR session initialized"
                        );
                        Ok(run.take().unwrap()(session))
                    }
                    Err(err) => Err(err),
                }
            };
            if !session_ok {
                // Do not cache a model whose context allocation failed (e.g. GPU OOM).
                holder.recognizer = None;
            }
            outcome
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
        self.session_with(None, Vec::new())
    }

    pub fn session_with(
        &self,
        language: Option<String>,
        hotwords: Vec<String>,
    ) -> Result<RecognizerSession<'_>> {
        let qwen_ctx = match &self.engine {
            EngineImpl::Sherpa(_) => None,
            EngineImpl::Qwen(qwen) => Some(qwen.new_context()?),
        };
        Ok(RecognizerSession {
            recognizer: self,
            qwen_ctx,
            language,
            hotwords,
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
    language: Option<String>,
    hotwords: Vec<String>,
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
                let res = qwen.transcribe_with_ctx(
                    ctx,
                    samples_16k,
                    self.language.as_deref(),
                    &self.hotwords,
                    cancelled,
                );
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
        language: Option<&str>,
        hotwords: &[String],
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
        // Keep hotwords bounded so prompt + audio tokens + 256 output stay inside QWEN_CTX.
        let bounded_hotwords: String = hotwords
            .join(", ")
            .chars()
            .take(MAX_QWEN_HOTWORDS_CHARS)
            .collect();
        let messages = [
            LlamaChatMessage::new("system".to_owned(), bounded_hotwords)?,
            LlamaChatMessage::new("user".to_owned(), marker.to_owned())?,
        ];
        let mut prompt = self
            .model
            .apply_chat_template(&self.template, &messages, true)?;
        prompt.push_str(language_prefix(language));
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

    #[test]
    fn qwen_context_is_compact_and_threads_scale_up() {
        assert_eq!(QWEN_CTX, 1536);
        let qwen = crate::asr_models::selected(Some("qwen3-asr-0.6b"));
        let t2 = effective_threads(qwen, 2);
        let t4 = effective_threads(qwen, 4);
        assert!(t2 >= 2);
        assert!(t4 >= t2);
        let firered = crate::asr_models::selected(Some("firered-asr2"));
        assert_eq!(effective_threads(firered, 2), 2);
    }
}
