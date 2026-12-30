//! Local translation through llama.cpp and a small dedicated translation model.
//!
//! The worker mirrors the API translator: requests arrive on a bounded channel,
//! results are published as `Translation` + `TranslationFinished`, and stopping
//! is independent of the worker's own queue.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context as _, Result, bail};
use async_channel::{Receiver, Sender as EventSender};
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;

use crate::audio::AudioSource;
use crate::config::GlossaryEntry;
use crate::subtitle::SubtitleEvent;
use crate::translator::{TranslationCancel, TranslationContextLine, TranslationRequest};

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    model_path: PathBuf,
    use_gpu: bool,
    fingerprint: (u64, Option<SystemTime>),
}

fn file_fingerprint(path: &Path) -> (u64, Option<SystemTime>) {
    path.metadata()
        .map(|m| (m.len(), m.modified().ok()))
        .unwrap_or((0, None))
}

struct CachedModel {
    key: CacheKey,
    model: LlamaModel,
}

struct CacheSlot {
    entry: Option<CachedModel>,
    generation: u64,
}

static MODEL_CACHE: Mutex<CacheSlot> = Mutex::new(CacheSlot {
    entry: None,
    generation: 0,
});
static LOAD_LOCK: Mutex<()> = Mutex::new(());

struct RestoreModel {
    key: CacheKey,
    generation: u64,
    model: Option<LlamaModel>,
}

impl Drop for RestoreModel {
    fn drop(&mut self) {
        if let Some(model) = self.model.take() {
            let replaced = {
                let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                if slot.generation == self.generation && !crate::asr::is_shutting_down() {
                    slot.entry.replace(CachedModel {
                        key: self.key.clone(),
                        model,
                    })
                } else {
                    Some(CachedModel {
                        key: self.key.clone(),
                        model,
                    })
                }
            };
            drop(replaced);
        }
    }
}

fn take_cached(key: &CacheKey) -> Option<(LlamaModel, u64)> {
    let (hit, evicted) = {
        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if slot.entry.as_ref().is_some_and(|cached| cached.key == *key) {
            let generation = slot.generation;
            (
                slot.entry.take().map(|cached| (cached.model, generation)),
                None,
            )
        } else {
            (None, slot.entry.take())
        }
    };
    drop(evicted);
    hit
}

fn cache_generation() -> u64 {
    MODEL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .generation
}

pub fn is_cached(model_path: &Path) -> bool {
    let want_gpu = crate::llama_backend::gpu_enabled();
    let expected = CacheKey {
        model_path: model_path.to_path_buf(),
        use_gpu: want_gpu,
        fingerprint: file_fingerprint(model_path),
    };
    let slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    slot.entry
        .as_ref()
        .is_some_and(|cached| cached.key == expected)
}

/// Release any resident local translation model outside the mutex lock.
pub fn clear_cache() {
    let evicted = {
        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        slot.generation = slot.generation.wrapping_add(1);
        slot.entry.take()
    };
    drop(evicted);
}

/// Quietly prewarm the local translation model after any active ASR load finishes.
pub fn prewarm(model_path: PathBuf) {
    if crate::asr::is_shutting_down() || !model_path.is_file() || is_cached(&model_path) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("timf-translate-prewarm".into())
        .spawn(move || {
            // Let ASR finish cold disk loading first to avoid I/O contention.
            crate::asr::wait_while_loading(Duration::from_secs(30), crate::asr::is_shutting_down);
            if crate::asr::is_shutting_down() {
                return;
            }
            let _load_guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if crate::asr::is_shutting_down() || is_cached(&model_path) {
                return;
            }
            let Ok(backend) = crate::llama_backend::shared() else {
                return;
            };
            let want_gpu = crate::llama_backend::gpu_enabled();
            let generation = cache_generation();
            let started = Instant::now();
            let loaded = if want_gpu {
                load_model(backend, &model_path, true)
                    .map(|m| (m, true))
                    .or_else(|_| load_model(backend, &model_path, false).map(|m| (m, false)))
            } else {
                load_model(backend, &model_path, false).map(|m| (m, false))
            };
            match loaded {
                Ok((model, use_gpu)) => {
                    if crate::asr::is_shutting_down() {
                        drop(model);
                        return;
                    }
                    tracing::info!(
                        model = %model_path.display(),
                        use_gpu,
                        elapsed_ms = started.elapsed().as_millis(),
                        "local translation model prewarmed"
                    );
                    let fingerprint = file_fingerprint(&model_path);
                    let replaced = {
                        let mut slot = MODEL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                        if slot.generation == generation && !crate::asr::is_shutting_down() {
                            slot.entry.replace(CachedModel {
                                key: CacheKey {
                                    model_path,
                                    use_gpu,
                                    fingerprint,
                                },
                                model,
                            })
                        } else {
                            Some(CachedModel {
                                key: CacheKey {
                                    model_path,
                                    use_gpu,
                                    fingerprint,
                                },
                                model,
                            })
                        }
                    };
                    drop(replaced);
                }
                Err(err) => {
                    tracing::warn!(
                        model = %model_path.display(),
                        "local translation prewarm skipped: {err:#}"
                    );
                }
            }
        });
}

pub(crate) fn start(
    model_path: PathBuf,
    target_language: String,
    glossary: Vec<GlossaryEntry>,
    requests: Receiver<TranslationRequest>,
    events: EventSender<SubtitleEvent>,
    cancel: Arc<TranslationCancel>,
) -> Result<mpsc::Receiver<()>> {
    let (done, completed) = mpsc::channel();
    let worker_done = done.clone();
    let worker = std::thread::Builder::new()
        .name("timf-translate-local".into())
        .spawn(move || {
            let _done = worker_done;
            run(
                model_path,
                target_language,
                glossary,
                requests,
                events,
                cancel,
            );
        });
    if let Err(error) = worker {
        drop(done);
        let _ = completed.recv();
        return Err(error).context("spawn local translation worker");
    }
    Ok(completed)
}

fn load_model(
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    model_path: &Path,
    use_gpu: bool,
) -> Result<LlamaModel> {
    let model_params = if use_gpu {
        LlamaModelParams::default().with_n_gpu_layers(u32::MAX)
    } else {
        LlamaModelParams::default()
            .with_n_gpu_layers(0)
            .with_devices(&[])?
    };
    let model_params = pin!(model_params);
    LlamaModel::load_from_file(backend, model_path, &model_params).context("本地翻译模型加载失败")
}

fn new_context<'a>(
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    model: &'a LlamaModel,
    threads: i32,
    use_gpu: bool,
) -> Result<llama_cpp_2::context::LlamaContext<'a>> {
    let ctx_params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(2048))
        .with_n_batch(512)
        .with_n_threads(threads)
        .with_n_threads_batch(threads)
        .with_offload_kqv(use_gpu)
        .with_op_offload(use_gpu);
    model
        .new_context(backend, ctx_params)
        .context("本地翻译上下文创建失败")
}

fn checkout_or_load(
    backend: &llama_cpp_2::llama_backend::LlamaBackend,
    model_path: &Path,
    use_gpu: bool,
    cancel: &TranslationCancel,
) -> Result<(RestoreModel, bool)> {
    let key = CacheKey {
        model_path: model_path.to_path_buf(),
        use_gpu,
        fingerprint: file_fingerprint(model_path),
    };
    if !is_cached(model_path) {
        // Stagger disk I/O behind any in-progress cold ASR model load.
        crate::asr::wait_while_loading(Duration::from_secs(20), || cancel.is_cancelled());
    }
    anyhow::ensure!(!cancel.is_cancelled(), "本地翻译已取消");
    let _load_guard = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(!cancel.is_cancelled(), "本地翻译已取消");
    if let Some((cached, generation)) = take_cached(&key) {
        return Ok((
            RestoreModel {
                key,
                generation,
                model: Some(cached),
            },
            true,
        ));
    }
    let generation = cache_generation();
    let model = load_model(backend, model_path, use_gpu)?;
    Ok((
        RestoreModel {
            key,
            generation,
            model: Some(model),
        },
        false,
    ))
}

fn with_loaded_model<T>(
    model_path: &Path,
    cancel: &TranslationCancel,
    mut f: impl FnMut(
        &LlamaModel,
        &mut llama_cpp_2::context::LlamaContext<'_>,
        i32,
        bool,
        bool,
    ) -> Result<T>,
) -> Result<T> {
    let backend = crate::llama_backend::shared()?;
    let threads = std::thread::available_parallelism()
        .map(|count| (count.get() / 4).clamp(2, 4) as i32)
        .unwrap_or(4);
    let want_gpu = crate::llama_backend::gpu_enabled();
    if want_gpu {
        match checkout_or_load(backend, model_path, true, cancel).and_then(|(mut holder, hit)| {
            let outcome = {
                let model = holder.model.as_ref().unwrap();
                let mut ctx = new_context(backend, model, threads, true)?;
                f(model, &mut ctx, threads, true, hit)
            };
            if outcome.is_err() {
                // Avoid returning a GPU model that failed context creation / execution back to cache.
                holder.model = None;
            }
            outcome
        }) {
            Ok(outcome) => return Ok(outcome),
            Err(_) if cancel.is_cancelled() => bail!("本地翻译已取消"),
            Err(gpu_error) => {
                tracing::warn!(
                    "local translation GPU initialization failed; falling back to CPU: {gpu_error:#}"
                );
            }
        }
    }
    let (mut holder, hit) = checkout_or_load(backend, model_path, false, cancel)?;
    let outcome = {
        let model = holder.model.as_ref().unwrap();
        let mut ctx = new_context(backend, model, threads, false)?;
        f(model, &mut ctx, threads, false, hit)
    };
    if outcome.is_err() && !cancel.is_cancelled() {
        holder.model = None;
    }
    outcome
}

fn run(
    model_path: PathBuf,
    target_language: String,
    glossary: Vec<GlossaryEntry>,
    requests: Receiver<TranslationRequest>,
    events: EventSender<SubtitleEvent>,
    cancel: Arc<TranslationCancel>,
) {
    let started_load = Instant::now();
    if let Err(error) = with_loaded_model(
        &model_path,
        &cancel,
        |model, ctx, threads, use_gpu, cache_hit| {
            tracing::info!(
                model = %model_path.display(),
                threads,
                use_gpu,
                cache_hit,
                load_ms = started_load.elapsed().as_millis(),
                n_ctx = ctx.n_ctx(),
                "local translation model loaded"
            );
            let mut histories: HashMap<AudioSource, Vec<HistoryEntry>> = HashMap::new();

            while !cancel.is_cancelled() {
                let Ok(request) = requests.recv_blocking() else {
                    break;
                };
                if cancel.is_cancelled() {
                    break;
                }
                let history = histories.entry(request.source).or_default();
                let started = Instant::now();
                let mut first_visible_ms = None;
                match translate_one(
                    model,
                    ctx,
                    &request,
                    history,
                    &glossary,
                    &target_language,
                    &cancel,
                    |text| {
                        first_visible_ms.get_or_insert_with(|| started.elapsed().as_millis());
                        cancel.publish(
                            &events,
                            SubtitleEvent::Translation {
                                session_id: request.session_id,
                                id: request.id,
                                generation: request.generation,
                                text,
                            },
                        );
                    },
                ) {
                    Ok(text) => {
                        tracing::info!(
                            id = request.id,
                            elapsed_ms = started.elapsed().as_millis(),
                            first_visible_ms =
                                first_visible_ms.unwrap_or_else(|| started.elapsed().as_millis()),
                            chars = text.chars().count(),
                            "local translation finished"
                        );
                        push_history(history, request.id, request.original, &text);
                        cancel.publish(
                            &events,
                            SubtitleEvent::Translation {
                                session_id: request.session_id,
                                id: request.id,
                                generation: request.generation,
                                text,
                            },
                        );
                        cancel.publish(
                            &events,
                            SubtitleEvent::TranslationFinished {
                                session_id: request.session_id,
                                id: request.id,
                                generation: request.generation,
                                error: None,
                            },
                        );
                    }
                    Err(error) => {
                        tracing::warn!(id = request.id, "local translation failed: {error:#}");
                        cancel.publish(
                            &events,
                            SubtitleEvent::TranslationFinished {
                                session_id: request.session_id,
                                id: request.id,
                                generation: request.generation,
                                error: Some(error.to_string()),
                            },
                        );
                    }
                }
            }
            Ok(())
        },
    ) {
        fail_pending(
            &requests,
            &events,
            &cancel,
            &format!("本地翻译初始化失败：{error:#}"),
        );
    }
}

fn fail_pending(
    requests: &Receiver<TranslationRequest>,
    events: &EventSender<SubtitleEvent>,
    cancel: &TranslationCancel,
    error: &str,
) {
    tracing::error!("{error}");
    while let Ok(request) = requests.recv_blocking() {
        if cancel.is_cancelled() {
            break;
        }
        cancel.publish(
            events,
            SubtitleEvent::TranslationFinished {
                session_id: request.session_id,
                id: request.id,
                generation: request.generation,
                error: Some(error.to_owned()),
            },
        );
    }
}

/// Offline evaluation helper used by `--translate-bench` and single-line retries:
/// loads the model once (with Vulkan GPU acceleration when available) and translates
/// each line with the previous lines as context.
pub(crate) fn translate_lines(
    model_path: &Path,
    target_language: &str,
    glossary: &[GlossaryEntry],
    lines: &[String],
) -> Result<Vec<(String, u128)>> {
    let cancel = TranslationCancel::default();
    with_loaded_model(model_path, &cancel, |model, ctx, _, _, _| {
        let mut context = Vec::new();
        let mut history = Vec::new();
        let mut results = Vec::with_capacity(lines.len());
        for (index, line) in lines.iter().enumerate() {
            let request = TranslationRequest {
                session_id: 0,
                id: index as u64,
                generation: 0,
                source: AudioSource::System,
                original: line.clone(),
                context: context.clone(),
                queued_at: Instant::now(),
                truncated: false,
            };
            let started = Instant::now();
            let text = translate_one(
                model,
                ctx,
                &request,
                &history,
                glossary,
                target_language,
                &cancel,
                |_| {},
            )?;
            push_history(&mut history, request.id, request.original, &text);
            results.push((text, started.elapsed().as_millis()));
            context.push(TranslationContextLine {
                id: request.id,
                text: line.clone(),
            });
            while context.len() > 8
                || context
                    .iter()
                    .map(|line| line.text.chars().count())
                    .sum::<usize>()
                    > 480
            {
                context.remove(0);
            }
        }
        Ok(results)
    })
}

struct HistoryEntry {
    original: TranslationContextLine,
    translation: String,
}

/// Keep a short source/translation history so HY-MT1.5 can follow earlier word
/// choices and names. Two pairs are enough for subtitle consistency.
fn push_history(history: &mut Vec<HistoryEntry>, id: u64, text: String, translation: &str) {
    history.push(HistoryEntry {
        original: TranslationContextLine { id, text },
        translation: translation.to_owned(),
    });
    while history.len() > 2
        || history
            .iter()
            .map(|entry| entry.original.text.chars().count() + entry.translation.chars().count())
            .sum::<usize>()
            > 240
    {
        history.remove(0);
    }
}

fn prompt_history(
    history: &[HistoryEntry],
    context: &[TranslationContextLine],
) -> Vec<(String, String)> {
    // The capture-side snapshot excludes lines before a pause or context reset.
    history
        .iter()
        .filter(|entry| context.contains(&entry.original))
        .map(|entry| (entry.original.text.clone(), entry.translation.clone()))
        .collect()
}

fn is_stop_token(model: &LlamaModel, token: LlamaToken) -> bool {
    let vocab = model.vocab();
    if vocab.is_eog(token) {
        return true;
    }
    vocab.text(token).is_some_and(|text| {
        let text = text.to_string_lossy();
        text == "<｜hy_end▁of▁sentence｜>"
            || text == "<｜hy_User｜>"
            || text == "<｜hy_begin▁of▁sentence｜>"
    })
}

#[allow(clippy::too_many_arguments)]
fn translate_one(
    model: &LlamaModel,
    ctx: &mut llama_cpp_2::context::LlamaContext<'_>,
    request: &TranslationRequest,
    history: &[HistoryEntry],
    glossary: &[GlossaryEntry],
    target_language: &str,
    cancel: &TranslationCancel,
    mut on_text: impl FnMut(String),
) -> Result<String> {
    let n_ctx = ctx.n_ctx() as usize;
    let max_new = (request.original.chars().count().saturating_mul(2) + 32).clamp(64, 320);
    let mut history = prompt_history(history, &request.context);
    let mut glossary = glossary.to_vec();
    let mut context: Vec<_> = request
        .context
        .iter()
        .map(|line| line.text.clone())
        .collect();
    let tokens = loop {
        let prompt = hy_mt_prompt(
            &request.original,
            &context,
            &history,
            &glossary,
            target_language,
        );
        // The prompt already includes HY-MT1.5's explicit BOS marker.
        let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true);
        if tokens.is_empty() {
            bail!("本地翻译输入为空");
        }
        if tokens.len() + max_new + 8 <= n_ctx {
            break tokens;
        }
        if !history.is_empty() {
            // Drop the oldest history pair before discarding older context.
            history.remove(0);
            continue;
        }
        if !context.is_empty() {
            // Drop the oldest context sentence until the prompt fits.
            context.remove(0);
            continue;
        }
        if !glossary.is_empty() {
            glossary.pop();
            continue;
        }
        bail!("翻译输入超过本地模型上下文长度");
    };
    let mut batch = prefill(ctx, &tokens, cancel)?;

    let mut sampler = LlamaSampler::greedy();
    let mut generated = Vec::new();
    let mut last_publish = Instant::now();
    let mut published = String::new();
    let start_pos = tokens.len() as i32;
    for position in (start_pos..).take(max_new) {
        if cancel.is_cancelled() {
            bail!("翻译已取消");
        }
        let token = sampler.sample(ctx, -1);
        sampler.accept(token);
        if is_stop_token(model, token) {
            break;
        }
        generated.push(token);
        batch.clear();
        batch.add(token, position, &[0], true)?;
        ctx.decode(&mut batch)?;
        if last_publish.elapsed() >= Duration::from_millis(100) && !cancel.is_cancelled() {
            let bytes = model.vocab().detokenize(&generated, true, false);
            if let Some(text) = partial_translation(&request.original, &bytes, target_language)
                && text != published
            {
                published.clone_from(&text);
                on_text(text);
            }
            last_publish = Instant::now();
        }
    }

    let bytes = model.vocab().detokenize(&generated, true, false);
    let raw = String::from_utf8_lossy(&bytes);
    validate_output(&request.original, &raw, target_language)
}

fn prefill(
    ctx: &mut llama_cpp_2::context::LlamaContext<'_>,
    tokens: &[LlamaToken],
    cancel: &TranslationCancel,
) -> Result<LlamaBatch<'static>> {
    ctx.clear_kv_cache();
    let batch_size = (ctx.n_batch() as usize).min(tokens.len());
    let mut batch = LlamaBatch::new(batch_size, 1);
    // n_ctx is the full context budget; each decode is still limited to n_batch.
    for (index, chunk) in tokens.chunks(batch_size).enumerate() {
        if cancel.is_cancelled() {
            bail!("翻译已取消");
        }
        batch.clear();
        for (offset, &token) in chunk.iter().enumerate() {
            let position = index * batch_size + offset;
            batch.add(token, position as i32, &[0], position + 1 == tokens.len())?;
        }
        ctx.decode(&mut batch)?;
    }
    Ok(batch)
}

/// Token boundaries can split a UTF-8 character. Wait for complete bytes and
/// apply the same output guards to previews as to the completed translation.
fn partial_translation(original: &str, bytes: &[u8], target_language: &str) -> Option<String> {
    let raw = std::str::from_utf8(bytes).ok()?;
    validate_output(original, raw, target_language).ok()
}

/// Official prompt template for Tencent HY-MT1.5 1.8B.
/// Supports terminology intervention and contextual subtitle translation while
/// sanitizing control markers from untrusted ASR text.
pub(crate) fn hy_mt_prompt(
    original: &str,
    context: &[String],
    history: &[(String, String)],
    glossary: &[GlossaryEntry],
    target_language: &str,
) -> String {
    let target = target_language_name(target_language);
    let mut body = String::new();
    if !glossary.is_empty() {
        body.push_str("参考下面的翻译：\n");
        for entry in glossary {
            body.push_str(&sanitize_control(&entry.source));
            body.push_str(" 翻译成 ");
            body.push_str(&sanitize_control(&entry.target));
            body.push('\n');
        }
        body.push('\n');
    }
    let has_context = !history.is_empty() || !context.is_empty();
    if !history.is_empty() {
        for (source, translation) in history {
            body.push_str(&sanitize_control(source));
            body.push_str(" => ");
            body.push_str(&sanitize_control(translation));
            body.push('\n');
        }
    } else if !context.is_empty() {
        for line in context {
            body.push_str(&sanitize_control(line));
            body.push('\n');
        }
    }
    if has_context {
        body.push_str(&format!(
            "参考上面的信息，把下面的文本翻译成{target}，注意不需要翻译上文，也不要额外解释：\n"
        ));
    } else {
        body.push_str(&format!(
            "将以下文本翻译为{target}，注意只需要输出翻译后的结果，不要额外解释：\n\n"
        ));
    }
    body.push_str(&sanitize_control(original));
    format!("<｜hy_begin▁of▁sentence｜><｜hy_User｜>{body}<｜hy_Assistant｜>")
}

fn sanitize_control(text: &str) -> String {
    text.replace("<｜hy_", "").replace("｜>", "")
}

pub(crate) fn target_language_name(language: &str) -> &str {
    match language {
        "" | "zh" | "zh-CN" | "zh-cn" | "zh-Hans" | "zh-hans" => "中文",
        "zh-TW" | "zh-tw" | "zh-Hant" | "zh-hant" => "繁体中文",
        "en" | "en-US" | "en-GB" => "英语",
        "ja" => "日语",
        "ko" => "韩语",
        "fr" => "法语",
        "de" => "德语",
        "es" => "西班牙语",
        "ru" => "俄语",
        other => other,
    }
}

fn validate_output(original: &str, raw: &str, target_language: &str) -> Result<String> {
    let text = clean_output(raw);
    if text.is_empty() {
        bail!("本地翻译返回空结果");
    }
    if text.contains('\u{fffd}') {
        bail!("本地翻译返回了无效字符");
    }
    let source_chars = original.chars().count().max(1);
    if text.chars().count() > source_chars.saturating_mul(4) + 64 {
        bail!("本地翻译输出异常偏长");
    }
    if repeats(&text) {
        bail!("本地翻译输出重复");
    }
    if target_language.starts_with("zh") {
        let (total, foreign) = script_counts(&text);
        if foreign >= 4 && total > 0 && foreign as f32 / total as f32 > 0.6 {
            bail!("本地翻译混入原文");
        }
    }
    Ok(text)
}

fn repeats(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    for length in [4usize, 6, 8] {
        if chars.len() < length * 4 {
            continue;
        }
        for start in 0..=chars.len() - length {
            let pattern = &chars[start..start + length];
            let mut count = 0;
            let mut at = start;
            while at + length <= chars.len() && &chars[at..at + length] == pattern {
                count += 1;
                at += length;
            }
            if count >= 4 {
                return true;
            }
        }
    }
    false
}

fn script_counts(text: &str) -> (usize, usize) {
    let mut total = 0usize;
    let mut foreign = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() {
            continue;
        }
        total += 1;
        match ch as u32 {
            0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3040..=0x30FF | 0x31F0..=0x31FF => {
                foreign += 1;
            }
            _ => {}
        }
    }
    (total, foreign)
}

fn clean_output(raw: &str) -> String {
    let mut text = raw.to_owned();
    while let Some(start) = text.find("<｜hy_") {
        match text[start..]
            .find("｜>")
            .map(|end| start + end + "｜>".len())
        {
            Some(end) => text.replace_range(start..end, ""),
            None => {
                text.truncate(start);
                break;
            }
        }
    }
    let mut text = text
        .trim()
        .trim_matches(|ch| matches!(ch, '"' | '“' | '”' | '「' | '」'))
        .trim()
        .to_owned();
    for prefix in [
        "译文：",
        "译文:",
        "翻译：",
        "翻译:",
        "Translation:",
        "translation:",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_owned();
            break;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_translation_waits_for_complete_utf8_and_valid_output() {
        let bytes = "今天会议取消了".as_bytes();
        assert!(partial_translation("오늘 회의", &bytes[..2], "zh").is_none());
        assert_eq!(
            partial_translation("오늘 회의", &bytes[..3], "zh").as_deref(),
            Some("今")
        );
        assert!(partial_translation("오늘 회의", "오늘 회의".as_bytes(), "zh").is_none());
        assert!(
            partial_translation("회의", "会议会议会议会议会议会议会议会议".as_bytes(), "zh")
                .is_none()
        );
    }

    #[test]
    #[ignore = "requires a downloaded model via TIMF_TRANSLATION_SMOKE_MODEL"]
    fn local_worker_streams_before_finishing() {
        let model = PathBuf::from(std::env::var_os("TIMF_TRANSLATION_SMOKE_MODEL").unwrap());
        let (requests, incoming) = async_channel::bounded(1);
        let (events, received) = async_channel::unbounded();
        let cancel = Arc::new(TranslationCancel::default());
        let done = start(model, "zh".into(), vec![], incoming, events, cancel).unwrap();
        requests.send_blocking(TranslationRequest {
            session_id: 42,
            id: 1,
            generation: 7,
            source: AudioSource::System,
            original: "오늘 회의에서는 다음 주에 출시할 제품의 일정과 남아 있는 문제를 확인하고, 각 팀이 준비해야 할 내용을 자세히 설명하겠습니다.".into(),
            context: vec![],
            queued_at: Instant::now(),
            truncated: false,
        }).unwrap();
        requests.close();
        // The worker terminates once the single queued request is completed.
        assert!(matches!(
            done.recv_timeout(Duration::from_secs(45)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
        let mut texts = Vec::new();
        let mut finished = false;
        while let Ok(event) = received.try_recv() {
            match event {
                SubtitleEvent::Translation {
                    session_id,
                    id,
                    generation,
                    text,
                } => {
                    assert!(!finished);
                    assert_eq!((session_id, id, generation), (42, 1, 7));
                    if texts.last() != Some(&text) {
                        texts.push(text);
                    }
                }
                SubtitleEvent::TranslationFinished { error, .. } => {
                    assert!(error.is_none(), "translation failed: {error:?}");
                    finished = true;
                }
                _ => panic!("unexpected translation event"),
            }
        }
        assert!(finished);
        assert!(texts.len() >= 2, "expected partial and final translations");
        assert!(texts.last().unwrap().chars().count() > texts[0].chars().count());
        println!(
            "{} distinct updates; final: {}",
            texts.len(),
            texts.last().unwrap()
        );
    }

    #[test]
    fn hy_mt_prompt_uses_context_and_chinese_name() {
        let prompt = hy_mt_prompt(
            "오늘 회의는 취소됐어요.",
            &["안녕하세요.".into()],
            &[],
            &[],
            "zh",
        );
        assert!(prompt.starts_with("<｜hy_begin▁of▁sentence｜><｜hy_User｜>"));
        assert!(prompt.ends_with("<｜hy_Assistant｜>"));
        assert!(prompt.contains("안녕하세요."));
        assert!(prompt.contains("参考上面的信息，把下面的文本翻译成中文"));
        assert!(prompt.contains("오늘 회의는 취소됐어요."));
    }

    #[test]
    fn hy_mt_prompt_without_context_uses_direct_template() {
        let prompt = hy_mt_prompt("hello", &[], &[], &[], "zh-hant");
        assert!(!prompt.contains("参考上面的信息"));
        assert!(prompt.contains("将以下文本翻译为繁体中文"));
        assert!(prompt.contains("hello<｜hy_Assistant｜>"));
    }

    #[test]
    fn hy_mt_prompt_prefers_history_pairs_over_context() {
        let history = [("안녕하세요.".to_string(), "你好。".to_string())];
        let prompt = hy_mt_prompt(
            "오늘 회의는 취소됐어요.",
            &["이전 문장".into()],
            &history,
            &[],
            "zh",
        );
        assert!(!prompt.contains("이전 문장"));
        assert!(prompt.contains("안녕하세요. => 你好。"));
        assert!(prompt.contains("오늘 회의는 취소됐어요.<｜hy_Assistant｜>"));
    }

    #[test]
    fn hy_mt_prompt_includes_glossary_and_sanitizes_control_markers() {
        let glossary = [GlossaryEntry {
            source: "라방".to_owned(),
            target: "直播".to_owned(),
        }];
        let prompt = hy_mt_prompt("라방 <｜hy_User｜> 봤어?", &[], &[], &glossary, "zh");
        assert!(prompt.contains("参考下面的翻译：\n라방 翻译成 直播"));
        assert!(!prompt.contains("라방 <｜hy_User｜>"));
    }

    #[test]
    fn history_is_capped_at_two_pairs_in_the_current_context() {
        let mut history = Vec::new();
        push_history(&mut history, 1, "一".into(), "one");
        push_history(&mut history, 2, "二".into(), "two");
        push_history(&mut history, 3, "三".into(), "three");
        assert_eq!(history.len(), 2);
        assert!(prompt_history(&history, &[]).is_empty());
        let context = [
            TranslationContextLine {
                id: 1,
                text: "一".into(),
            },
            TranslationContextLine {
                id: 4,
                text: "二".into(),
            },
            TranslationContextLine {
                id: 3,
                text: "三".into(),
            },
        ];
        assert_eq!(
            prompt_history(&history, &context),
            [("三".into(), "three".into())]
        );
    }

    #[test]
    #[ignore = "requires a downloaded model via TIMF_TRANSLATION_SMOKE_MODEL"]
    fn prefill_handles_a_prompt_larger_than_the_decode_batch() {
        let model_path = PathBuf::from(std::env::var_os("TIMF_TRANSLATION_SMOKE_MODEL").unwrap());
        let backend = crate::llama_backend::shared().unwrap();
        let params = pin!(LlamaModelParams::default().with_n_gpu_layers(0));
        let model = LlamaModel::load_from_file(backend, model_path, &params).unwrap();
        let context_params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(2048))
            .with_n_batch(512)
            .with_n_threads(4)
            .with_n_threads_batch(4);
        let mut ctx = model.new_context(backend, context_params).unwrap();
        let raw = "meeting agenda and schedule ".repeat(300);
        let mut tokens = model.vocab().tokenize(raw.as_bytes(), true, true);
        tokens.truncate(640);
        assert!(tokens.len() > ctx.n_batch() as usize);
        let batch = prefill(&mut ctx, &tokens, &TranslationCancel::default()).unwrap();
        assert_eq!(
            batch.n_tokens() as usize,
            tokens.len() - ctx.n_batch() as usize
        );
        assert!(!ctx.get_logits().is_empty());
    }

    #[test]
    fn output_cleanup_removes_special_tokens_and_quotes() {
        assert_eq!(
            clean_output(" “今天的会议取消了。”<｜hy_end▁of▁sentence｜>"),
            "今天的会议取消了。"
        );
        assert_eq!(
            clean_output("今天的会议取消了。<｜hy_end"),
            "今天的会议取消了。"
        );
        assert_eq!(clean_output("译文：今天下雨。"), "今天下雨。");
    }

    #[test]
    fn output_validation_rejects_empty_and_runaway_text() {
        assert!(validate_output("짧은 말", "  ", "zh").is_err());
        let long = "字".repeat(500);
        assert!(validate_output("네", &long, "zh").is_err());
        assert_eq!(validate_output("네", "是的", "zh").unwrap(), "是的");
    }

    #[test]
    fn output_validation_rejects_repetition_and_source_leakage() {
        assert!(validate_output("회의", "会议会议会议会议会议会议会议会议", "zh").is_err());
        assert!(validate_output("오늘 회의", "오늘 회의", "zh").is_err());
        // A short foreign name is allowed in Chinese output.
        assert_eq!(
            validate_output("지우가 왔어요", "지우来了。", "zh").unwrap(),
            "지우来了。"
        );
    }
}
