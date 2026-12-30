//! Pipeline: loopback capture -> VAD -> one ASR worker -> translation/subtitles.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{
    Arc, Condvar, Mutex,
    mpsc::{Receiver, RecvTimeoutError, SyncSender},
};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use async_channel::Sender as EventSender;

use crate::asr::{Recognizer, RecognizerSession};
use crate::audio::{
    AudioMessage, AudioSource, CaptureControl, CaptureGate, CaptureHandle, CaptureSpec,
};
use crate::segmenter::{Segmenter, SpeechChunk, SpeechUpdate};
use crate::subtitle::{SubtitleEvent, publish};
use crate::translator::{
    self, TranslationCancel, TranslationContextLine, TranslationRequest, TranslatorConfig,
};

fn lock_unpoison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const CONTEXT_SENTENCES: usize = 4;
const CONTEXT_CHARS: usize = 480;
const CONTEXT_IDLE: Duration = Duration::from_secs(8);
const SENTENCE_IDLE: Duration = Duration::from_millis(1200);
const SAMPLE_RATE: u64 = 16_000;

/// Session-local original text only; no asynchronous translation history.
#[derive(Default)]
struct ContextWindow {
    sentences: Vec<TranslationContextLine>,
    last_end_sample: Option<u64>,
    last_queued_at: Option<Instant>,
}

impl ContextWindow {
    #[cfg(test)]
    fn observe(&mut self, chunk: &SpeechChunk) -> bool {
        self.observe_span(
            chunk.start_sample,
            chunk.start_sample + chunk.samples.len() as u64,
            chunk.started_at,
            chunk.queued_at,
        )
    }

    fn observe_span(
        &mut self,
        start_sample: u64,
        end_sample: u64,
        started_at: Instant,
        queued_at: Instant,
    ) -> bool {
        let sample_idle = self.last_end_sample.is_some_and(|end| {
            start_sample.saturating_sub(end) > CONTEXT_IDLE.as_secs() * SAMPLE_RATE
        });
        // Capture timestamps also cover WASAPI silence with no sample packets.
        // Use the previous enqueue time, never an estimated end in the future.
        let capture_idle = self
            .last_queued_at
            .is_some_and(|end| started_at.saturating_duration_since(end) > CONTEXT_IDLE);
        let reset = sample_idle || capture_idle;
        if reset {
            self.sentences.clear();
        }
        self.last_end_sample = Some(end_sample);
        self.last_queued_at = Some(queued_at);
        reset
    }

    fn push(&mut self, id: u64, text: String) {
        let count = text.chars().count();
        let text = if count > CONTEXT_CHARS {
            text.chars().skip(count - CONTEXT_CHARS).collect()
        } else {
            text
        };
        self.sentences.push(TranslationContextLine { id, text });
        while self.sentences.len() > CONTEXT_SENTENCES || self.chars() > CONTEXT_CHARS {
            self.sentences.remove(0);
        }
    }

    fn chars(&self) -> usize {
        self.sentences
            .iter()
            .map(|line| line.text.chars().count())
            .sum()
    }

    #[cfg(test)]
    fn request(
        &self,
        session_id: u64,
        generation: u64,
        source: AudioSource,
        chunk: &SpeechChunk,
        original: String,
    ) -> TranslationRequest {
        self.request_parts(
            session_id,
            generation,
            source,
            chunk.id,
            original,
            chunk.truncated,
        )
    }

    fn request_parts(
        &self,
        session_id: u64,
        generation: u64,
        source: AudioSource,
        id: u64,
        original: String,
        truncated: bool,
    ) -> TranslationRequest {
        TranslationRequest {
            session_id,
            id,
            generation,
            source,
            original,
            context: self.sentences.clone(),
            queued_at: Instant::now(),
            truncated,
        }
    }
}
const AUDIO_QUEUE_CAPACITY: usize = 20;
const MAX_PENDING_FINALS: usize = 16;
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

pub struct PipelineOptions {
    pub sources: Vec<CaptureSpec>,
    pub speaker_model: Option<PathBuf>,
    pub asr_config: crate::config::AsrConfig,
    pub asr_model: &'static crate::asr_models::AsrModelSpec,
    pub cloud: Option<CloudOptions>,
    /// Source terms/names forwarded to the ASR model as hotwords.
    pub asr_hotwords: Vec<String>,
    pub translate: Option<TranslatorConfig>,
    /// None: automatic detection; supported explicit languages: ko, ja, en.
    pub language: Option<String>,
}

pub enum CloudOptions {
    Api {
        endpoint: reqwest::Url,
        key: Option<String>,
        model: String,
        stream: bool,
    },
    AntLing {
        endpoint: reqwest::Url,
        key: Option<String>,
        model: String,
        target: String,
    },
    Gemini {
        endpoint: reqwest::Url,
        key: Option<String>,
        target: String,
    },
}

/// Stopping never waits for decoding or HTTP requests.
pub struct PipelineHandle {
    session_id: u64,
    stop: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    control: Arc<CaptureControl>,
    translations: Arc<TranslationControl>,
    inline_translation: bool,
}

impl PipelineHandle {
    pub fn translates_inline(&self) -> bool {
        self.inline_translation
    }

    pub fn input_level(&self) -> f32 {
        self.control.input_level()
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    /// Replace translation without restarting capture, ASR or speaker attribution.
    /// Identical configurations are a no-op. Already-issued blocking HTTP calls
    /// cannot be revoked; their readers are released by the configured timeout.
    pub fn set_translation(&self, config: Option<TranslatorConfig>) -> Result<()> {
        if self.inline_translation {
            return Ok(());
        }
        self.translations
            .set(config, false, &self.stop, &self.finish)
    }

    pub fn translation_generation(&self) -> u64 {
        lock_unpoison(&self.translations.state).generation
    }

    /// Request pause without waiting. VAD confirms with `SubtitleEvent::Paused`
    /// after finalizing current speech; queued ASR/translation may still arrive.
    /// Repeating the current requested state is a no-op.
    pub fn pause(&self) {
        self.control.set_paused(true);
    }

    /// Resume this session, retaining models, speaker identities and segment IDs.
    /// Wait for `SubtitleEvent::Resumed` before presenting the running state.
    pub fn resume(&self) {
        self.control.set_paused(false);
    }

    /// Stop capture and drain all pending work without blocking the caller.
    /// Works while paused; subsequent pause/resume requests are ignored.
    pub fn finish(&self) {
        self.control.close();
        self.finish.store(true, Ordering::Release);
    }

    pub fn stop(&self) {
        self.control.close();
        self.stop.store(true, Ordering::Release);
        self.translations.cancel();
    }
}

impl Drop for PipelineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct TranslationTarget {
    sender: EventSender<TranslationRequest>,
    cancel: Arc<TranslationCancel>,
    generation: u64,
}

struct TranslationRuntime {
    config: TranslatorConfig,
    target: TranslationTarget,
    done: Option<std::sync::mpsc::Receiver<()>>,
}

#[derive(Default)]
struct TranslationState {
    generation: u64,
    current: Option<TranslationRuntime>,
    retired: Vec<std::sync::mpsc::Receiver<()>>,
    closed: bool,
}

struct TranslationControl {
    state: Mutex<TranslationState>,
    events: EventSender<SubtitleEvent>,
}

impl TranslationControl {
    fn new(events: EventSender<SubtitleEvent>) -> Self {
        Self {
            state: Mutex::new(TranslationState::default()),
            events,
        }
    }

    fn set(
        &self,
        config: Option<TranslatorConfig>,
        initial: bool,
        stop: &AtomicBool,
        finish: &AtomicBool,
    ) -> Result<()> {
        let mut state = lock_unpoison(&self.state);
        anyhow::ensure!(
            config.is_none()
                || (!state.closed
                    && !stop.load(Ordering::Acquire)
                    && !finish.load(Ordering::Acquire)),
            "pipeline is stopping or finishing"
        );
        if state.current.as_ref().map(|runtime| &runtime.config) == config.as_ref() {
            return Ok(());
        }
        let generation = if initial {
            0
        } else {
            state
                .generation
                .checked_add(1)
                .context("translation generation exhausted")?
        };
        // Workers receive no requests until startup succeeds; failure keeps the old service.
        let next = if let Some(config) = config {
            let (sender, requests) = async_channel::bounded(8);
            let cancel = Arc::new(TranslationCancel::default());
            let done = translator::start(
                config.clone(),
                requests,
                self.events.clone(),
                cancel.clone(),
            )?;
            Some(TranslationRuntime {
                config,
                target: TranslationTarget {
                    sender,
                    cancel,
                    generation,
                },
                done: Some(done),
            })
        } else {
            None
        };
        if let Some(old) = state.current.take() {
            old.target.cancel.cancel();
            old.target.sender.close();
            if let Some(done) = old.done {
                state.retired.push(done);
            }
        }
        state.current = next;
        state.generation = generation;
        state
            .retired
            .retain(|done| matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        Ok(())
    }

    fn snapshot(&self) -> Option<TranslationTarget> {
        lock_unpoison(&self.state)
            .current
            .as_ref()
            .map(|runtime| runtime.target.clone())
    }

    fn cancel(&self) {
        let mut state = lock_unpoison(&self.state);
        state.closed = true;
        if let Some(runtime) = &state.current {
            runtime.target.cancel.cancel();
            runtime.target.sender.close();
        }
    }

    fn complete(&self) {
        let workers = {
            let mut state = lock_unpoison(&self.state);
            state.closed = true;
            if let Some(runtime) = &mut state.current {
                runtime.target.sender.close();
                if let Some(done) = runtime.done.take() {
                    state.retired.push(done);
                }
            }
            std::mem::take(&mut state.retired)
        };
        for done in workers {
            let _ = done.recv();
        }
    }
}

struct QueuedFinal {
    source: AudioSource,
    chunk: SpeechChunk,
    // At most one boundary per source between consecutive finals.
    boundaries: HashMap<AudioSource, DecodeBoundary>,
}

#[derive(Default)]
struct DecodeBoundary {
    reset_context: bool,
    close_preview: Option<u64>,
}

impl DecodeBoundary {
    fn combine(&mut self, other: Self) {
        self.reset_context |= other.reset_context;
        self.close_preview = self.close_preview.or(other.close_preview);
    }
}

struct DroppedFinals {
    count: u64,
    start_sample: u64,
    end_sample: u64,
    close_preview: Option<u64>,
}

enum DecodeWork {
    Final(SpeechChunk),
    Preview(SpeechChunk),
    Boundary(DecodeBoundary),
    Dropped(DroppedFinals),
}

/// Keep bounded final audio and just the latest speculative preview per source.
#[derive(Default)]
struct DecodeQueue {
    finals: VecDeque<QueuedFinal>,
    boundaries: HashMap<AudioSource, DecodeBoundary>,
    dropped: HashMap<AudioSource, DroppedFinals>,
    previews: HashMap<AudioSource, SpeechChunk>,
    active: HashMap<AudioSource, u64>,
    // Raw previews committed by the worker, until their terminal work is taken.
    rendered: HashMap<AudioSource, u64>,
    closed: bool,
}

impl DecodeQueue {
    fn submit(&mut self, source: AudioSource, update: SpeechUpdate) {
        match update {
            SpeechUpdate::Preview(chunk) => {
                self.active.insert(source, chunk.id);
                self.previews.insert(source, chunk);
            }
            SpeechUpdate::Final(chunk) => {
                self.invalidate_preview(source, chunk.id);
                if self.finals.len() == MAX_PENDING_FINALS {
                    let oldest = self.finals.pop_front().unwrap();
                    self.record_drop(oldest);
                }
                self.finals.push_back(QueuedFinal {
                    source,
                    chunk,
                    boundaries: std::mem::take(&mut self.boundaries),
                });
            }
            SpeechUpdate::Ended(id) => {
                self.invalidate_preview(source, id);
                let close_preview = self.take_rendered(source, id);
                self.boundaries
                    .entry(source)
                    .or_default()
                    .combine(DecodeBoundary {
                        reset_context: false,
                        close_preview,
                    });
            }
        }
    }

    fn boundary(&mut self, source: AudioSource, boundary: DecodeBoundary) {
        self.boundaries.entry(source).or_default().combine(boundary);
    }

    fn invalidate_preview(&mut self, source: AudioSource, id: u64) {
        if self.active.get(&source) == Some(&id) {
            self.active.remove(&source);
            self.previews.remove(&source);
        }
    }

    fn take_rendered(&mut self, source: AudioSource, id: u64) -> Option<u64> {
        if self.rendered.get(&source) == Some(&id) {
            self.rendered.remove(&source)
        } else {
            None
        }
    }

    fn record_drop(&mut self, oldest: QueuedFinal) {
        let QueuedFinal {
            source,
            chunk,
            boundaries,
        } = oldest;
        let start_sample = chunk.start_sample;
        let end_sample = start_sample + chunk.samples.len() as u64;
        let close_preview = self.take_rendered(source, chunk.id);
        let dropped = self.dropped.entry(source).or_insert(DroppedFinals {
            count: 0,
            start_sample,
            end_sample,
            close_preview: None,
        });
        dropped.count += 1;
        dropped.start_sample = dropped.start_sample.min(start_sample);
        dropped.end_sample = dropped.end_sample.max(end_sample);
        dropped.close_preview = dropped.close_preview.or(close_preview);
        // The evicted final's preceding boundaries still precede every survivor.
        let next = &mut self.finals.front_mut().unwrap().boundaries;
        for (source, boundary) in boundaries {
            next.entry(source).or_default().combine(boundary);
        }
    }

    fn has_priority(&self) -> bool {
        !self.dropped.is_empty() || !self.finals.is_empty() || !self.boundaries.is_empty()
    }

    fn commit_preview(&mut self, source: AudioSource, id: u64) -> bool {
        if self.has_priority() || self.active.get(&source) != Some(&id) {
            return false;
        }
        self.rendered.insert(source, id);
        true
    }

    #[cfg(test)]
    fn pop(&mut self) -> Option<(AudioSource, DecodeWork)> {
        self.pop_ready(Duration::ZERO, &HashMap::new()).0
    }

    /// Pop highest-priority work, or the oldest preview whose source is past its
    /// cooldown. Previews still cooling down stay queued so the latest partial is
    /// never dropped; the returned duration tells the caller when to wake next.
    fn pop_ready(
        &mut self,
        preview_interval: Duration,
        last_preview_at: &HashMap<AudioSource, Instant>,
    ) -> (Option<(AudioSource, DecodeWork)>, Option<Duration>) {
        if let Some(&source) = self.dropped.keys().next() {
            return (
                Some((
                    source,
                    DecodeWork::Dropped(self.dropped.remove(&source).unwrap()),
                )),
                None,
            );
        }
        if let Some(final_work) = self.finals.front_mut() {
            if let Some(&source) = final_work.boundaries.keys().next() {
                return (
                    Some((
                        source,
                        DecodeWork::Boundary(final_work.boundaries.remove(&source).unwrap()),
                    )),
                    None,
                );
            }
            let QueuedFinal { source, chunk, .. } = self.finals.pop_front().unwrap();
            self.take_rendered(source, chunk.id);
            return (Some((source, DecodeWork::Final(chunk))), None);
        }
        if let Some(&source) = self.boundaries.keys().next() {
            return (
                Some((
                    source,
                    DecodeWork::Boundary(self.boundaries.remove(&source).unwrap()),
                )),
                None,
            );
        }
        let mut ready_source = None;
        let mut earliest_wait: Option<Duration> = None;
        for (&source, chunk) in &self.previews {
            let remaining = if preview_interval.is_zero() {
                Duration::ZERO
            } else {
                last_preview_at
                    .get(&source)
                    .map(|at| preview_interval.saturating_sub(at.elapsed()))
                    .unwrap_or(Duration::ZERO)
            };
            if remaining.is_zero() {
                let replace = match ready_source {
                    None => true,
                    Some((_, best_time)) => chunk.queued_at < best_time,
                };
                if replace {
                    ready_source = Some((source, chunk.queued_at));
                }
            } else {
                earliest_wait = Some(match earliest_wait {
                    Some(current) => current.min(remaining),
                    None => remaining,
                });
            }
        }
        if let Some((source, _)) = ready_source {
            return (
                self.previews
                    .remove(&source)
                    .map(|chunk| (source, DecodeWork::Preview(chunk))),
                None,
            );
        }
        (None, earliest_wait)
    }
}

type SharedQueue = Arc<(Mutex<DecodeQueue>, Condvar)>;

#[derive(Default)]
struct SegmentIds {
    next: u64,
    local: HashMap<(AudioSource, u64), u64>,
}

impl SegmentIds {
    fn get(&mut self, source: AudioSource, local: u64) -> u64 {
        *self.local.entry((source, local)).or_insert_with(|| {
            self.next += 1;
            self.next
        })
    }

    fn finish(&mut self, source: AudioSource, local: u64) -> u64 {
        self.local.remove(&(source, local)).unwrap_or_else(|| {
            self.next += 1;
            self.next
        })
    }
}

struct SourceState {
    segmenter: Segmenter,
    position: u64,
    offset: i128,
    last_audio_end: Option<Instant>,
    failed: bool,
}

fn session_sample(epoch: Instant, captured_at: Instant) -> u64 {
    (captured_at.saturating_duration_since(epoch).as_secs_f64() * SAMPLE_RATE as f64).round() as u64
}

fn submit_updates(
    queue: &SharedQueue,
    ids: &mut SegmentIds,
    source: AudioSource,
    offset: i128,
    epoch: Instant,
    updates: Vec<SpeechUpdate>,
    boundary: Option<DecodeBoundary>,
) {
    if updates.is_empty() && boundary.is_none() {
        return;
    }
    let mut pending = lock_unpoison(&queue.0);
    for mut update in updates {
        let chunk = match &mut update {
            SpeechUpdate::Preview(chunk) => {
                chunk.id = ids.get(source, chunk.id);
                Some(chunk)
            }
            SpeechUpdate::Final(chunk) => {
                chunk.id = ids.finish(source, chunk.id);
                Some(chunk)
            }
            SpeechUpdate::Ended(id) => {
                *id = ids.finish(source, *id);
                None
            }
        };
        if let Some(chunk) = chunk {
            chunk.start_sample = (chunk.start_sample as i128 + offset).max(0) as u64;
            chunk.started_at =
                epoch + Duration::from_secs_f64(chunk.start_sample as f64 / SAMPLE_RATE as f64);
        }
        pending.submit(source, update);
    }
    if let Some(boundary) = boundary {
        pending.boundary(source, boundary);
    }
    drop(pending);
    queue.1.notify_one();
}

fn capture_gap(last_audio_end: Option<Instant>, now: Instant, idle_limit: Duration) -> bool {
    last_audio_end.is_some_and(|end| now.saturating_duration_since(end) >= idle_limit)
}

fn split_source(
    source: AudioSource,
    state: &mut SourceState,
    queue: &SharedQueue,
    ids: &mut SegmentIds,
    epoch: Instant,
    reset_context: bool,
) {
    let updates = state.segmenter.flush();
    let boundary = DecodeBoundary {
        reset_context,
        close_preview: None,
    };
    submit_updates(
        queue,
        ids,
        source,
        state.offset,
        epoch,
        updates,
        Some(boundary),
    );
    state.last_audio_end = None;
}

/// Commands are independent of the bounded audio queue and are processed even
/// under ASR backpressure. In particular, pause/resume cannot collapse to one bit.
#[allow(clippy::too_many_arguments)]
fn apply_capture_changes(
    control: &CaptureControl,
    sources: &mut HashMap<AudioSource, SourceState>,
    queue: &SharedQueue,
    ids: &mut SegmentIds,
    epoch: Instant,
    events: &EventSender<SubtitleEvent>,
    session_id: u64,
    stop: &AtomicBool,
) -> CaptureGate {
    let (changes, gate) = control.take_changes();
    for change in changes {
        if change.paused {
            for (&source, state) in sources.iter_mut().filter(|(_, state)| !state.failed) {
                split_source(source, state, queue, ids, epoch, true);
            }
        }
        publish(
            events,
            if change.paused {
                SubtitleEvent::Paused { session_id }
            } else {
                SubtitleEvent::Resumed { session_id }
            },
            stop,
        );
    }
    gate
}

/// Model/capture failures arrive as session-scoped Error events.
pub fn start(
    options: PipelineOptions,
    events: EventSender<SubtitleEvent>,
) -> Result<PipelineHandle> {
    anyhow::ensure!(
        matches!(options.language.as_deref(), None | Some("ko" | "ja" | "en")),
        "source language must be auto (None), ko, ja, or en"
    );
    let stop = Arc::new(AtomicBool::new(false));
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let finish = Arc::new(AtomicBool::new(false));
    let control = Arc::new(CaptureControl::default());
    let translations = Arc::new(TranslationControl::new(events.clone()));
    translations.set(options.translate.clone(), true, &stop, &finish)?;
    let handle = PipelineHandle {
        session_id,
        stop: stop.clone(),
        finish: finish.clone(),
        control: control.clone(),
        translations: translations.clone(),
        inline_translation: matches!(
            options.cloud,
            Some(CloudOptions::AntLing { .. } | CloudOptions::Gemini { .. })
        ),
    };
    let (audio_tx, audio_rx) = std::sync::mpsc::sync_channel(AUDIO_QUEUE_CAPACITY);
    std::thread::Builder::new()
        .name("timf-vad".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(
                    options,
                    audio_tx,
                    audio_rx,
                    events.clone(),
                    translations.clone(),
                    session_id,
                    stop.clone(),
                    finish,
                    control.clone(),
                )
            }));
            let result = match outcome {
                Ok(res) => res,
                Err(_) => Err(anyhow::anyhow!("识别管线意外中止 (panic)")),
            };
            if let Err(err) = result {
                tracing::error!("pipeline failed: {err:#}");
                publish(
                    &events,
                    SubtitleEvent::Error {
                        session_id,
                        text: format!("识别流程失败：{err:#}"),
                    },
                    &stop,
                );
            }
            translations.complete();
            control.close();
            // Terminal notification must survive cancellation and backpressure.
            // Only this background supervisor waits; the UI never joins it.
            let _ = events.send_blocking(SubtitleEvent::Stopped { session_id });
        })
        .context("spawn VAD thread")?;
    Ok(handle)
}

#[allow(clippy::too_many_arguments)]
fn run(
    options: PipelineOptions,
    audio_tx: SyncSender<AudioMessage>,
    audio_rx: Receiver<AudioMessage>,
    events: EventSender<SubtitleEvent>,
    translator: Arc<TranslationControl>,
    session_id: u64,
    stop: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    control: Arc<CaptureControl>,
) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let asr_is_warm =
        options.cloud.is_some() || crate::asr::is_cached(options.asr_model, &options.asr_config);
    publish(
        &events,
        SubtitleEvent::Status {
            session_id,
            text: if matches!(options.cloud, Some(CloudOptions::Gemini { .. })) {
                "正在准备 Gemini 音频服务…"
            } else if asr_is_warm {
                "正在启动采集…"
            } else {
                "正在启动监听与识别模型…"
            }
            .into(),
        },
        &stop,
    );
    let specs = if options.sources.is_empty() {
        vec![CaptureSpec {
            source: AudioSource::System,
            device_id: None,
        }]
    } else {
        options.sources.clone()
    };
    let mut max_segment_seconds = options.asr_config.max_segment_seconds;
    let mut trailing_silence_ms = options.asr_config.trailing_silence_ms;
    if options.cloud.is_some() {
        max_segment_seconds = max_segment_seconds.max(8.0);
        trailing_silence_ms = trailing_silence_ms.max(500);
    }
    let mut sources = HashMap::new();
    for spec in &specs {
        if sources.contains_key(&spec.source) {
            continue;
        }
        match Segmenter::for_capture(
            &crate::asr_models::vad_path(&options.asr_config),
            trailing_silence_ms as f32 / 1000.0,
            max_segment_seconds,
        ) {
            Ok(segmenter) => {
                sources.insert(
                    spec.source,
                    SourceState {
                        segmenter,
                        position: 0,
                        offset: 0,
                        last_audio_end: None,
                        failed: false,
                    },
                );
            }
            Err(err) => publish(
                &events,
                SubtitleEvent::SourceStatus {
                    session_id,
                    source: spec.source,
                    text: format!("VAD 不可用：{err}"),
                },
                &stop,
            ),
        }
    }
    anyhow::ensure!(!sources.is_empty(), "没有可用的音源 VAD");
    let queue = Arc::new((Mutex::new(DecodeQueue::default()), Condvar::new()));
    let worker_queue = queue.clone();
    let worker_stop = stop.clone();
    let worker_events = events.clone();
    let (asr_ready_tx, asr_ready_rx) = std::sync::mpsc::sync_channel(1);
    let asr_load_guard = (!asr_is_warm).then(crate::asr::begin_loading);
    let worker = std::thread::Builder::new()
        .name("timf-asr".into())
        .spawn(move || {
            let mut load_guard = asr_load_guard;
            let run = |backend: DecodeBackend<'_>| {
                let mut speaker = match options.speaker_model.as_ref() {
                    Some(path) if path.is_file() => {
                        match crate::speaker::SpeakerAttributor::new(path) {
                            Ok(model) => Some(model),
                            Err(err) => {
                                tracing::warn!("voiceprint unavailable: {err:#}");
                                None
                            }
                        }
                    }
                    Some(path) => {
                        tracing::info!(
                            path = %path.display(),
                            "voiceprint model not downloaded; speaker attribution skipped"
                        );
                        None
                    }
                    None => None,
                };
                // ASR (and optional speaker model) is now ready; release the disk I/O gate
                // so any deferred local translation model can load without contention.
                drop(load_guard.take());
                if asr_ready_tx.send(Ok(())).is_ok() {
                    decode_loop(
                        backend,
                        worker_queue,
                        worker_events,
                        translator,
                        session_id,
                        worker_stop,
                        &mut speaker,
                    );
                }
            };
            let initialized = match options.cloud {
                Some(CloudOptions::Api {
                    endpoint,
                    key,
                    model,
                    stream,
                }) => crate::asr_api::AsrApi::new(endpoint, key, model, options.language, stream)
                    .map(|client| run(DecodeBackend::Api(client))),
                Some(CloudOptions::AntLing {
                    endpoint,
                    key,
                    model,
                    target,
                }) => crate::ant_ling::AntLing::new(endpoint, key, model, options.language, target)
                    .map(|client| run(DecodeBackend::AntLing(client))),
                Some(CloudOptions::Gemini {
                    endpoint,
                    key,
                    target,
                }) => crate::gemini::Gemini::new(endpoint, key, options.language, target)
                    .map(|client| run(DecodeBackend::Gemini(client))),
                None => Recognizer::with_session(
                    options.asr_model,
                    &options.asr_config,
                    options.asr_config.num_threads,
                    options.language,
                    options.asr_hotwords,
                    |session| run(DecodeBackend::Local(session)),
                ),
            };
            if let Err(err) = initialized {
                let _ = asr_ready_tx.send(Err(err));
            }
        })
        .context("spawn ASR worker")?;

    let idle_limit = Duration::from_millis(trailing_silence_ms as u64 + 200);
    let mut captures = Vec::new();
    let result = (|| -> Result<()> {
        // Start WASAPI capture as soon as lightweight TEN-VAD is ready so early speech
        // is buffered in DecodeQueue while cold ASR initialization finishes in parallel.
        if stop.load(Ordering::Acquire) || finish.load(Ordering::Acquire) {
            return Ok(());
        }
        let epoch = Instant::now();
        let mut last_source_error: Option<String> = None;
        for spec in specs {
            if !sources.contains_key(&spec.source)
                || captures.iter().any(|(source, _)| *source == spec.source)
            {
                continue;
            }
            let source = spec.source;
            match CaptureHandle::start(spec, audio_tx.clone(), stop.clone(), control.clone()) {
                Ok(capture) => captures.push((source, capture)),
                Err(err) => {
                    sources.get_mut(&source).unwrap().failed = true;
                    let msg = format!("无法启动采集：{err}");
                    last_source_error = Some(msg.clone());
                    publish(
                        &events,
                        SubtitleEvent::SourceStatus {
                            session_id,
                            source,
                            text: msg,
                        },
                        &stop,
                    );
                }
            }
        }
        if captures.is_empty() {
            anyhow::bail!(
                "{}",
                last_source_error.unwrap_or_else(|| "没有可用的音频采集设备".into())
            );
        }
        drop(audio_tx);

        let mut ids = SegmentIds::default();
        let mut capture_ready = false;
        let mut asr_ready = false;
        let mut emitted_ready = false;
        let mut next_audio = None;
        while !stop.load(Ordering::Acquire) {
            if !asr_ready {
                match asr_ready_rx.try_recv() {
                    Ok(Ok(())) => {
                        asr_ready = true;
                        if capture_ready && !emitted_ready && !finish.load(Ordering::Acquire) {
                            emitted_ready = true;
                            publish(&events, SubtitleEvent::Ready { session_id }, &stop);
                        }
                    }
                    Ok(Err(err)) => return Err(err),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        anyhow::bail!("ASR worker exited during startup");
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            } else {
                anyhow::ensure!(!worker.is_finished(), "ASR worker exited during capture");
            }
            if finish.load(Ordering::Acquire) {
                for (_, capture) in &captures {
                    capture.stop();
                }
            }
            apply_capture_changes(
                &control,
                &mut sources,
                &queue,
                &mut ids,
                epoch,
                &events,
                session_id,
                &stop,
            );
            match next_audio
                .take()
                .map_or_else(|| audio_rx.recv_timeout(Duration::from_millis(100)), Ok)
            {
                Ok(AudioMessage::Ready(source)) => {
                    publish(
                        &events,
                        SubtitleEvent::SourceStatus {
                            session_id,
                            source,
                            text: "正在采集".into(),
                        },
                        &stop,
                    );
                    if !capture_ready && !finish.load(Ordering::Acquire) {
                        capture_ready = true;
                        if asr_ready {
                            emitted_ready = true;
                            publish(&events, SubtitleEvent::Ready { session_id }, &stop);
                        } else {
                            publish(
                                &events,
                                SubtitleEvent::Status {
                                    session_id,
                                    text: "正在监听（识别模型就绪中…）".into(),
                                },
                                &stop,
                            );
                        }
                    }
                }
                Ok(AudioMessage::Samples {
                    source,
                    samples,
                    captured_at,
                    discontinuity,
                    generation,
                }) => {
                    // Recheck after receiving: a request may arrive while the
                    // bounded audio receive is waiting. Old queued packets must
                    // never reopen a flushed utterance, even after fast resume.
                    let gate = apply_capture_changes(
                        &control,
                        &mut sources,
                        &queue,
                        &mut ids,
                        epoch,
                        &events,
                        session_id,
                        &stop,
                    );
                    if !gate.accepts(generation, captured_at) {
                        continue;
                    }
                    let Some(state) = sources.get_mut(&source) else {
                        continue;
                    };
                    if state.failed {
                        continue;
                    }
                    if discontinuity || capture_gap(state.last_audio_end, captured_at, idle_limit) {
                        split_source(source, state, &queue, &mut ids, epoch, discontinuity);
                    }
                    if state.last_audio_end.is_none() {
                        state.offset =
                            session_sample(epoch, captured_at) as i128 - state.position as i128;
                    }
                    state.last_audio_end = Some(
                        captured_at
                            + Duration::from_secs_f64(samples.len() as f64 / SAMPLE_RATE as f64),
                    );
                    state.position += samples.len() as u64;
                    submit_updates(
                        &queue,
                        &mut ids,
                        source,
                        state.offset,
                        epoch,
                        state.segmenter.push(&samples),
                        None,
                    );
                }
                Ok(AudioMessage::Error(source, text)) => {
                    last_source_error = Some(text.clone());
                    if let Some(state) = sources.get_mut(&source) {
                        state.failed = true;
                        split_source(source, state, &queue, &mut ids, epoch, true);
                    }
                    publish(
                        &events,
                        SubtitleEvent::SourceStatus {
                            session_id,
                            source,
                            text,
                        },
                        &stop,
                    );
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            // Use wall time for packetless sources only after consuming queued
            // packets, so a stalled VAD thread cannot split continuous audio.
            if let Ok(message) = audio_rx.try_recv() {
                next_audio = Some(message);
                continue;
            }
            let now = Instant::now();
            for (&source, state) in &mut sources {
                if !state.failed && capture_gap(state.last_audio_end, now, idle_limit) {
                    split_source(source, state, &queue, &mut ids, epoch, false);
                }
            }
        }
        // Graceful finish drains the capture queue before flushing both tails.
        if !stop.load(Ordering::Acquire) {
            if !asr_ready {
                match asr_ready_rx.try_recv() {
                    Ok(Ok(())) => asr_ready = true,
                    Ok(Err(err)) => return Err(err),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        anyhow::bail!("ASR worker exited during startup");
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            for (&source, state) in &mut sources {
                if state.last_audio_end.is_some() {
                    split_source(source, state, &queue, &mut ids, epoch, false);
                }
            }
        }
        if !stop.load(Ordering::Acquire)
            && !finish.load(Ordering::Acquire)
            && sources.values().all(|state| state.failed)
            && let Some(err) = last_source_error
        {
            anyhow::bail!("{err}");
        }
        if !asr_ready && !stop.load(Ordering::Acquire) {
            match asr_ready_rx.recv() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err),
                Err(_) => anyhow::bail!("ASR worker exited during startup"),
            }
        }
        Ok(())
    })();
    for (_, capture) in &captures {
        capture.stop();
    }
    lock_unpoison(&queue.0).closed = true;
    queue.1.notify_one();
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("ASR worker panicked"))?;
    result
}

struct DecodeState<'a> {
    events: &'a EventSender<SubtitleEvent>,
    translator: &'a TranslationControl,
    contexts: &'a mut HashMap<AudioSource, ContextWindow>,
    sentence_pending: &'a mut HashMap<AudioSource, PendingUnit>,
    session_id: u64,
    stop: &'a AtomicBool,
    speaker: &'a mut Option<crate::speaker::SpeakerAttributor>,
    recent: &'a mut VecDeque<FinalText>,
}

impl DecodeState<'_> {
    fn split(&mut self, source: AudioSource, close_preview: Option<u64>, reset_context: bool) {
        if let Some(id) = close_preview {
            publish(
                self.events,
                SubtitleEvent::SpeechEnded {
                    session_id: self.session_id,
                    id,
                },
                self.stop,
            );
        }
        flush_unit(
            source,
            self.sentence_pending,
            self.events,
            self.translator,
            self.contexts,
            self.session_id,
            self.stop,
        );
        if reset_context {
            self.contexts.remove(&source);
        }
    }
}

enum DecodeBackend<'a> {
    Local(RecognizerSession<'a>),
    Api(crate::asr_api::AsrApi),
    AntLing(crate::ant_ling::AntLing),
    Gemini(crate::gemini::Gemini),
}

fn decode_loop(
    mut backend: DecodeBackend<'_>,
    queue: SharedQueue,
    events: EventSender<SubtitleEvent>,
    translator: Arc<TranslationControl>,
    session_id: u64,
    stop: Arc<AtomicBool>,
    speaker: &mut Option<crate::speaker::SpeakerAttributor>,
) {
    let mut contexts: HashMap<AudioSource, ContextWindow> = HashMap::new();
    let mut recent = VecDeque::new();
    let mut sentence_pending: HashMap<AudioSource, PendingUnit> = HashMap::new();
    let mut last_preview_id = None;
    let preview_interval = match &backend {
        DecodeBackend::Local(session) => session.recognizer().preview_interval(),
        DecodeBackend::Api(_) | DecodeBackend::AntLing(_) | DecodeBackend::Gemini(_) => {
            Duration::ZERO
        }
    };
    let mut last_preview_at: HashMap<AudioSource, Instant> = HashMap::new();
    while !stop.load(Ordering::Acquire) {
        let next = {
            let mut pending = lock_unpoison(&queue.0);
            loop {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let (ready, preview_wait) = pending.pop_ready(preview_interval, &last_preview_at);
                if let Some(update) = ready {
                    break Some(update);
                }
                if pending.closed {
                    drop(pending);
                    flush_all(
                        &mut sentence_pending,
                        &events,
                        &translator,
                        &mut contexts,
                        session_id,
                        &stop,
                    );
                    return;
                }
                let wait_for = preview_wait
                    .map(|d| d.min(Duration::from_millis(100)))
                    .unwrap_or(Duration::from_millis(100));
                pending = queue
                    .1
                    .wait_timeout(pending, wait_for)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
                if !sentence_pending.is_empty() {
                    // Drop the queue lock before publishing flushed sentences so slow
                    // UI channels never block the VAD thread.
                    break None;
                }
            }
        };
        if !sentence_pending.is_empty() {
            flush_due(
                &mut sentence_pending,
                &events,
                &translator,
                &mut contexts,
                session_id,
                &stop,
            );
        }
        let Some((source, update)) = next else {
            continue;
        };
        if matches!(&update, DecodeWork::Preview(_)) {
            if lock_unpoison(&queue.0).has_priority() {
                continue;
            }
            last_preview_at.insert(source, Instant::now());
        }
        let mut state = DecodeState {
            events: &events,
            translator: &translator,
            contexts: &mut contexts,
            sentence_pending: &mut sentence_pending,
            session_id,
            stop: &stop,
            speaker,
            recent: &mut recent,
        };
        match update {
            DecodeWork::Preview(chunk) => {
                let DecodeBackend::Local(session) = &mut backend else {
                    continue;
                };
                let recognizer = session.recognizer();
                let started = Instant::now();
                let queue_wait_ms = chunk.queued_at.elapsed().as_millis();
                match session.transcribe_interruptible(
                    recognizer.preview_samples(&chunk.samples),
                    || {
                        let pending = lock_unpoison(&queue.0);
                        stop.load(Ordering::Acquire)
                            || pending.has_priority()
                            || pending.active.get(&source) != Some(&chunk.id)
                    },
                ) {
                    Ok(Some(text)) => {
                        let text = clean_recognized_text(&text);
                        if has_meaningful_text(&text)
                            && lock_unpoison(&queue.0).commit_preview(source, chunk.id)
                        {
                            tracing::debug!(
                                session_id,
                                id = chunk.id,
                                first_preview = last_preview_id != Some(chunk.id),
                                audio_seconds = chunk.samples.len() as f32 / 16_000.0,
                                queue_wait_ms,
                                decode_ms = started.elapsed().as_millis(),
                                estimated_from_start_ms = chunk.started_at.elapsed().as_millis(),
                                "preview decoded"
                            );
                            last_preview_id = Some(chunk.id);
                            let text = if let Some(previous) = state.sentence_pending.get(&source) {
                                let gap = chunk.start_sample.saturating_sub(previous.end_sample);
                                if gap < SENTENCE_IDLE.as_millis() as u64 * SAMPLE_RATE / 1000 {
                                    let join = if needs_space(&previous.text, &text) {
                                        " "
                                    } else {
                                        ""
                                    };
                                    format!("{}{join}{text}", previous.text)
                                } else {
                                    text
                                }
                            } else {
                                text
                            };
                            publish(
                                &events,
                                SubtitleEvent::Metadata {
                                    session_id,
                                    id: chunk.id,
                                    source,
                                    speaker: None,
                                },
                                &stop,
                            );
                            publish(
                                &events,
                                SubtitleEvent::Preview {
                                    session_id,
                                    id: chunk.id,
                                    text,
                                    translation: None,
                                },
                                &stop,
                            );
                        }
                    }
                    Ok(None) => tracing::debug!(id = chunk.id, "preview yielded to final speech"),
                    Err(err) => tracing::debug!("preview failed: {err:#}"),
                }
            }
            DecodeWork::Final(chunk) => match &mut backend {
                DecodeBackend::Local(session) => merge_final(&mut state, session, source, &chunk),
                DecodeBackend::Api(client) => transcribe_cloud(
                    &mut state,
                    source,
                    &chunk,
                    "自定义 API",
                    false,
                    |stop, partial| {
                        client
                            .transcribe(&chunk.samples, stop, |text| partial(text, None))
                            .map(|original| {
                                Some(crate::cloud_audio::Transcript {
                                    original,
                                    translation: None,
                                })
                            })
                    },
                ),
                DecodeBackend::AntLing(client) => transcribe_cloud(
                    &mut state,
                    source,
                    &chunk,
                    "音频对话",
                    true,
                    |stop, partial| client.transcribe_streaming(&chunk.samples, stop, partial),
                ),
                DecodeBackend::Gemini(client) => transcribe_cloud(
                    &mut state,
                    source,
                    &chunk,
                    "Gemini",
                    true,
                    |stop, partial| client.transcribe_streaming(&chunk.samples, stop, partial),
                ),
            },
            DecodeWork::Boundary(boundary) => {
                state.split(source, boundary.close_preview, boundary.reset_context);
            }
            DecodeWork::Dropped(gap) => {
                state.split(source, gap.close_preview, true);
                let start = gap.start_sample as f64 / SAMPLE_RATE as f64;
                let end = gap.end_sample as f64 / SAMPLE_RATE as f64;
                let text = format!(
                    "识别积压导致部分记录失败：{}，会话开始后 {start:.2}–{end:.2} 秒内漏记 {} 段",
                    source.label(),
                    gap.count,
                );
                tracing::warn!(session_id, "{text}");
                publish(&events, SubtitleEvent::Error { session_id, text }, &stop);
            }
        }
    }
}

/// Remove ASR control tags such as `<|Speech|>` that occasionally leak
/// into the transcript.
fn clean_recognized_text(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<|") {
        cleaned.push_str(&rest[..start]);
        match rest[start + 2..].find("|>") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => {
                cleaned.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    cleaned.push_str(rest);
    cleaned.trim().to_owned()
}

/// Punctuation-only recognitions (VAD noise, split sentence tails) add no
/// readable content; keep them out of the subtitle history.
fn has_meaningful_text(text: &str) -> bool {
    text.chars().any(|ch| ch.is_alphanumeric())
}

struct FinalText {
    source: AudioSource,
    start: u64,
    end: u64,
    text: String,
}

fn duplicate_final(
    recent: &mut VecDeque<FinalText>,
    source: AudioSource,
    chunk: &SpeechChunk,
    text: &str,
) -> bool {
    let normalized: String = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    let start = chunk.start_sample;
    let end = start + chunk.samples.len() as u64;
    // Exact normalized text is deliberately stricter than fuzzy similarity.
    // Require substantial speech, overlapping audio and onset proximity.
    let duplicate = normalized.chars().count() >= 12
        && recent.iter().any(|old| {
            old.source != source
                && old.text == normalized
                && old.start.abs_diff(start) <= SAMPLE_RATE
                && old.start < end
                && start < old.end
        });
    if !duplicate {
        recent.push_back(FinalText {
            source,
            start,
            end,
            text: normalized,
        });
        while recent.len() > 32 {
            recent.pop_front();
        }
    }
    duplicate
}

fn recognize_final(
    state: &mut DecodeState<'_>,
    source: AudioSource,
    chunk: &SpeechChunk,
    recognize: impl FnOnce() -> Result<String>,
) -> Option<Recognized> {
    if state.stop.load(Ordering::Acquire) {
        return None;
    }
    let started = Instant::now();
    let text = match recognize() {
        Ok(text) => clean_recognized_text(&text),
        Err(err) => {
            tracing::warn!("transcribe failed: {err:#}");
            publish(
                state.events,
                SubtitleEvent::SpeechEnded {
                    session_id: state.session_id,
                    id: chunk.id,
                },
                state.stop,
            );
            return None;
        }
    };
    if !has_meaningful_text(&text) || duplicate_final(state.recent, source, chunk, &text) {
        publish(
            state.events,
            SubtitleEvent::SpeechEnded {
                session_id: state.session_id,
                id: chunk.id,
            },
            state.stop,
        );
        return None;
    }
    let voice = match state
        .speaker
        .as_mut()
        .map(|model| model.assign(&chunk.samples))
    {
        Some(Ok(voice)) => voice,
        Some(Err(err)) => {
            tracing::warn!("voiceprint evaluation failed for segment: {err:#}");
            None
        }
        None => None,
    };
    Some(Recognized {
        id: chunk.id,
        source,
        text,
        translation: None,
        start_sample: chunk.start_sample,
        end_sample: chunk.start_sample + chunk.samples.len() as u64,
        started_at: chunk.started_at,
        queued_at: chunk.queued_at,
        truncated: chunk.truncated,
        speaker: voice,
        decode_ms: started.elapsed().as_millis(),
    })
}

fn transcribe_cloud(
    state: &mut DecodeState<'_>,
    source: AudioSource,
    chunk: &SpeechChunk,
    provider: &str,
    inline_translation: bool,
    transcribe: impl FnOnce(
        &AtomicBool,
        &mut dyn FnMut(&str, Option<&str>),
    ) -> Result<Option<crate::cloud_audio::Transcript>>,
) {
    let mut translation = None;
    let (events, session_id, stop) = (state.events, state.session_id, state.stop);
    let mut partial = |original: &str, translation: Option<&str>| {
        let text = clean_recognized_text(original);
        if has_meaningful_text(&text) {
            publish(
                events,
                SubtitleEvent::Preview {
                    session_id,
                    id: chunk.id,
                    text,
                    translation: translation.map(str::to_owned),
                },
                stop,
            );
        }
    };
    let unit = recognize_final(state, source, chunk, || {
        match transcribe(stop, &mut partial) {
            Ok(Some(result)) => {
                translation = result.translation;
                Ok(result.original)
            }
            Ok(None) => Ok(String::new()),
            Err(err) => {
                if !stop.load(Ordering::Acquire) {
                    publish(
                        events,
                        SubtitleEvent::Error {
                            session_id,
                            text: format!("{provider} 识别失败（{}）：{err:#}", source.label()),
                        },
                        stop,
                    );
                }
                Err(err)
            }
        }
    });
    if let Some(mut unit) = unit {
        if inline_translation {
            unit.translation = Some(translation.ok_or_else(|| format!("{provider} 响应缺少译文")));
        }
        emit_unit(
            unit,
            events,
            state.translator,
            state.contexts.entry(source).or_default(),
            session_id,
            stop,
        );
    }
}

struct Recognized {
    id: u64,
    translation: Option<Result<String, String>>,
    source: AudioSource,
    text: String,
    start_sample: u64,
    end_sample: u64,
    started_at: Instant,
    queued_at: Instant,
    truncated: bool,
    speaker: Option<u32>,
    decode_ms: u128,
}

struct PendingUnit {
    source: AudioSource,
    ids: Vec<u64>,
    text: String,
    start_sample: u64,
    end_sample: u64,
    started_at: Instant,
    queued_at: Instant,
    truncated: bool,
    speaker: Option<u32>,
    updated_at: Instant,
}

fn emit_unit(
    unit: Recognized,
    events: &EventSender<SubtitleEvent>,
    translator: &TranslationControl,
    context: &mut ContextWindow,
    session_id: u64,
    stop: &AtomicBool,
) {
    publish(
        events,
        SubtitleEvent::Metadata {
            session_id,
            id: unit.id,
            source: unit.source,
            speaker: unit.speaker,
        },
        stop,
    );
    let reset = context.observe_span(
        unit.start_sample,
        unit.end_sample,
        unit.started_at,
        unit.queued_at,
    );
    tracing::info!(
        id = unit.id,
        session_id,
        start_seconds = unit.start_sample as f32 / 16_000.0,
        audio_seconds = (unit.end_sample - unit.start_sample) as f32 / 16_000.0,
        decode_ms = unit.decode_ms,
        context_reset = reset,
        "segment decoded"
    );
    let translation = unit
        .translation
        .is_none()
        .then(|| translator.snapshot())
        .flatten();
    publish(
        events,
        SubtitleEvent::Segment {
            session_id,
            id: unit.id,
            original: unit.text.clone(),
            translation: unit.translation,
            start_seconds: unit.start_sample as f64 / 16_000.0,
            end_seconds: unit.end_sample as f64 / 16_000.0,
            translation_expected: translation.is_some(),
            truncated: unit.truncated,
        },
        stop,
    );
    if !stop.load(Ordering::Acquire)
        && let Some(target) = translation
    {
        let request = context.request_parts(
            session_id,
            target.generation,
            unit.source,
            unit.id,
            unit.text.clone(),
            unit.truncated,
        );
        if target.sender.try_send(request).is_err() {
            target.cancel.publish(
                events,
                SubtitleEvent::TranslationFinished {
                    session_id,
                    id: unit.id,
                    generation: target.generation,
                    error: Some("翻译队列不可用或已满".into()),
                },
            );
        }
    }
    context.push(unit.id, unit.text);
}

fn flush_unit(
    source: AudioSource,
    pending: &mut HashMap<AudioSource, PendingUnit>,
    events: &EventSender<SubtitleEvent>,
    translator: &TranslationControl,
    contexts: &mut HashMap<AudioSource, ContextWindow>,
    session_id: u64,
    stop: &AtomicBool,
) {
    let Some(unit) = pending.remove(&source) else {
        return;
    };
    if unit.text.trim().is_empty() {
        return;
    }
    let Some(&id) = unit.ids.last() else {
        return;
    };
    for old in &unit.ids[..unit.ids.len().saturating_sub(1)] {
        publish(
            events,
            SubtitleEvent::SpeechEnded {
                session_id,
                id: *old,
            },
            stop,
        );
    }
    emit_unit(
        Recognized {
            id,
            source: unit.source,
            text: unit.text,
            translation: None,
            start_sample: unit.start_sample,
            end_sample: unit.end_sample,
            started_at: unit.started_at,
            queued_at: unit.queued_at,
            truncated: unit.truncated,
            speaker: unit.speaker,
            decode_ms: 0,
        },
        events,
        translator,
        contexts.entry(source).or_default(),
        session_id,
        stop,
    );
}

fn flush_due(
    pending: &mut HashMap<AudioSource, PendingUnit>,
    events: &EventSender<SubtitleEvent>,
    translator: &TranslationControl,
    contexts: &mut HashMap<AudioSource, ContextWindow>,
    session_id: u64,
    stop: &AtomicBool,
) {
    let due: Vec<AudioSource> = pending
        .iter()
        .filter(|(_, unit)| unit.updated_at.elapsed() >= SENTENCE_IDLE)
        .map(|(&source, _)| source)
        .collect();
    for source in due {
        flush_unit(
            source, pending, events, translator, contexts, session_id, stop,
        );
    }
}

fn flush_all(
    pending: &mut HashMap<AudioSource, PendingUnit>,
    events: &EventSender<SubtitleEvent>,
    translator: &TranslationControl,
    contexts: &mut HashMap<AudioSource, ContextWindow>,
    session_id: u64,
    stop: &AtomicBool,
) {
    let sources: Vec<AudioSource> = pending.keys().copied().collect();
    for source in sources {
        flush_unit(
            source, pending, events, translator, contexts, session_id, stop,
        );
    }
}

fn merge_final(
    state: &mut DecodeState<'_>,
    session: &mut RecognizerSession<'_>,
    source: AudioSource,
    chunk: &SpeechChunk,
) {
    // Worker timing controls how long we wait to emit. Only captured sample
    // positions determine whether queued fragments are close enough to merge.
    if state.sentence_pending.get(&source).is_some_and(|old| {
        chunk.start_sample.saturating_sub(old.end_sample)
            >= (SENTENCE_IDLE.as_millis() as u64 * SAMPLE_RATE / 1000)
    }) {
        state.split(source, None, false);
    }
    let Some(unit) = recognize_final(state, source, chunk, || session.transcribe(&chunk.samples))
    else {
        return;
    };
    if state
        .sentence_pending
        .get(&source)
        .is_some_and(|old| matches!((old.speaker, unit.speaker), (Some(a), Some(b)) if a != b))
    {
        state.split(source, None, false);
    }
    let complete = if let Some(old) = state.sentence_pending.get_mut(&source) {
        if needs_space(&old.text, &unit.text) {
            old.text.push(' ');
        }
        old.text.push_str(&unit.text);
        old.end_sample = unit.end_sample;
        old.queued_at = unit.queued_at;
        old.truncated = unit.truncated;
        old.updated_at = Instant::now();
        if old.speaker.is_none() {
            old.speaker = unit.speaker;
        }
        old.ids.push(unit.id);
        (old.end_sample.saturating_sub(old.start_sample) >= 2 * SAMPLE_RATE
            && sentence_end(&old.text))
            || old.text.chars().count() >= 180
            || old.end_sample.saturating_sub(old.start_sample) >= 15 * SAMPLE_RATE
    } else {
        let complete = unit.end_sample.saturating_sub(unit.start_sample) >= 2 * SAMPLE_RATE
            && sentence_end(&unit.text);
        state.sentence_pending.insert(
            source,
            PendingUnit {
                source,
                ids: vec![unit.id],
                text: unit.text,
                start_sample: unit.start_sample,
                end_sample: unit.end_sample,
                started_at: unit.started_at,
                queued_at: unit.queued_at,
                truncated: unit.truncated,
                speaker: unit.speaker,
                updated_at: Instant::now(),
            },
        );
        complete
    };
    if complete {
        flush_unit(
            source,
            state.sentence_pending,
            state.events,
            state.translator,
            state.contexts,
            state.session_id,
            state.stop,
        );
    } else if let Some(unit) = state.sentence_pending.get(&source) {
        // Show the recognized original now; only translation and history wait
        // for the sentence boundary. The final Segment closes this preview.
        let id = *unit.ids.last().unwrap();
        publish(
            state.events,
            SubtitleEvent::Metadata {
                session_id: state.session_id,
                id,
                source,
                speaker: unit.speaker,
            },
            state.stop,
        );
        publish(
            state.events,
            SubtitleEvent::Preview {
                session_id: state.session_id,
                id,
                text: unit.text.clone(),
                translation: None,
            },
            state.stop,
        );
    }
}

fn needs_space(left: &str, right: &str) -> bool {
    let (Some(last), Some(first)) = (left.chars().next_back(), right.chars().next()) else {
        return false;
    };
    let punctuation = |c: char| {
        matches!(
            c,
            '.' | ',' | '!' | '?' | '。' | '，' | '！' | '？' | '、' | '…' | '·'
        )
    };
    if punctuation(last) || punctuation(first) {
        return false;
    }
    let compact = |c: char| matches!(c as u32, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0x4E00..=0x9FFF);
    !(compact(last) || compact(first))
}

fn sentence_end(text: &str) -> bool {
    let text = text.trim_end();
    if text.is_empty() {
        return false;
    }
    if text.ends_with(['.', '!', '?', '。', '！', '？', '…']) {
        return true;
    }
    let last = text.split_whitespace().next_back().unwrap_or(text);
    const KO: &[&str] = &[
        "습니다",
        "입니다",
        "이에요",
        "에요",
        "예요",
        "아요",
        "어요",
        "해요",
        "까요",
        "네요",
        "니다",
        "죠",
        "다",
        "요",
        "까",
        "네",
        "지",
        "야",
        "어",
        "아",
    ];
    const JA: &[&str] = &[
        "です",
        "ます",
        "でした",
        "ました",
        "ません",
        "だ",
        "よ",
        "ね",
        "か",
        "わ",
        "の",
    ];
    KO.iter()
        .chain(JA.iter())
        .any(|suffix| last.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_translation_control(
        sender: EventSender<TranslationRequest>,
    ) -> Arc<TranslationControl> {
        let (events, _) = async_channel::unbounded();
        let control = Arc::new(TranslationControl::new(events));
        control.state.lock().unwrap().current = Some(TranslationRuntime {
            config: TranslatorConfig::from(&crate::config::TranslateConfig::default()),
            target: TranslationTarget {
                sender,
                cancel: Arc::new(TranslationCancel::default()),
                generation: 0,
            },
            done: None,
        });
        control
    }

    fn chunk(id: u64, size: usize) -> SpeechChunk {
        SpeechChunk {
            id,
            start_sample: 0,
            samples: vec![0.0; size],
            started_at: Instant::now(),
            queued_at: Instant::now(),
            truncated: false,
        }
    }

    #[test]
    fn sentence_merge_joins_incomplete_korean() {
        assert!(!sentence_end("저희는 줄 서서"));
        assert!(!sentence_end("경쟁 상"));
        assert!(sentence_end("팝콘을 먹었습니다."));
        assert!(sentence_end("좋아요"));
        assert!(sentence_end("そうですね"));
        assert!(needs_space("안녕하세요", "반갑습니다"));
        assert!(!needs_space("こんにちは", "世界"));
    }

    #[test]
    fn merged_sentence_closes_fragment_previews_and_translates_once() {
        let (events, received) = async_channel::unbounded();
        let (requests, translations) = async_channel::bounded(8);
        let translator = test_translation_control(requests);
        let mut contexts = HashMap::new();
        let mut pending = HashMap::new();
        pending.insert(
            AudioSource::System,
            PendingUnit {
                source: AudioSource::System,
                ids: vec![10, 11],
                text: "저희는 줄 서서 기다리고 있어요".into(),
                start_sample: 0,
                end_sample: 32_000,
                started_at: Instant::now(),
                queued_at: Instant::now(),
                truncated: false,
                speaker: None,
                updated_at: Instant::now(),
            },
        );
        let stop = AtomicBool::new(false);
        flush_unit(
            AudioSource::System,
            &mut pending,
            &events,
            &translator,
            &mut contexts,
            42,
            &stop,
        );
        let mut previews = crate::subtitle::PreviewState::default();
        previews.update(10, "저희는 줄 서서".into());
        previews.update(11, "저희는 줄 서서 기다리고 있어요".into());
        let mut segments = 0;
        while let Ok(event) = received.try_recv() {
            match event {
                SubtitleEvent::SpeechEnded { id, .. } => {
                    previews.finish(id);
                }
                SubtitleEvent::Segment { id, original, .. } => {
                    assert_eq!(id, 11);
                    assert_eq!(original, "저희는 줄 서서 기다리고 있어요");
                    previews.finish(id);
                    segments += 1;
                }
                _ => {}
            }
        }
        assert_eq!(segments, 1);
        assert!(previews.text.is_empty());
        assert!(!previews.update(10, "late".into()));
        assert!(!previews.update(11, "late".into()));
        assert!(pending.is_empty());
        assert_eq!(translations.try_recv().unwrap().id, 11);
        assert!(translations.try_recv().is_err());
    }

    #[test]
    fn runtime_translation_cancels_queued_and_inflight_work_across_generations() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = TranslatorConfig::from(&crate::config::TranslateConfig::default());
        config.base_url = format!("http://{}", listener.local_addr().unwrap());
        config.max_concurrency = 1;
        config.timeout_seconds = 3;
        let (arrived, arrival) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            for index in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8(body).unwrap();
                if index == 0 {
                    assert!(body.contains("first"));
                    arrived.send(()).unwrap();
                    released.recv_timeout(Duration::from_secs(3)).unwrap();
                } else {
                    assert!(body.contains("new-generation"));
                    assert!(!body.contains("queued-old"));
                }
                let body = r#"{"choices":[{"message":{"content":"译文"},"finish_reason":"stop"}]}"#;
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            }
            listener.set_nonblocking(true).unwrap();
            assert!(listener.accept().is_err());
        });
        let (events, received) = async_channel::unbounded();
        let stop = AtomicBool::new(false);
        let finish = AtomicBool::new(false);
        let runtime = TranslationControl::new(events);
        assert!(runtime.snapshot().is_none());
        assert_eq!(runtime.state.lock().unwrap().generation, 0);
        runtime.set(None, false, &stop, &finish).unwrap();
        runtime
            .set(Some(config.clone()), false, &stop, &finish)
            .unwrap();
        let old = runtime.snapshot().unwrap();
        assert_eq!(old.generation, 1);
        runtime
            .set(Some(config.clone()), false, &stop, &finish)
            .unwrap();
        assert_eq!(runtime.snapshot().unwrap().generation, 1);
        let context = ContextWindow::default();
        old.sender
            .try_send(context.request(42, 1, AudioSource::System, &chunk(1, 100), "first".into()))
            .unwrap();
        arrival.recv_timeout(Duration::from_secs(3)).unwrap();
        old.sender
            .try_send(context.request(
                42,
                1,
                AudioSource::System,
                &chunk(2, 100),
                "queued-old".into(),
            ))
            .unwrap();
        runtime.set(None, false, &stop, &finish).unwrap();
        assert!(runtime.snapshot().is_none());
        assert!(
            old.sender
                .try_send(context.request(
                    42,
                    1,
                    AudioSource::System,
                    &chunk(3, 100),
                    "disabled".into()
                ))
                .is_err()
        );
        runtime.set(Some(config), false, &stop, &finish).unwrap();
        let new = runtime.snapshot().unwrap();
        assert_eq!(new.generation, 3);
        new.sender
            .try_send(context.request(
                42,
                3,
                AudioSource::System,
                &chunk(4, 100),
                "new-generation".into(),
            ))
            .unwrap();
        release.send(()).unwrap();
        runtime.complete();
        server.join().unwrap();
        let mut translated = false;
        let mut finished = false;
        while let Ok(event) = received.try_recv() {
            match event {
                SubtitleEvent::Translation {
                    id: 4,
                    generation: 3,
                    ..
                } => translated = true,
                SubtitleEvent::TranslationFinished {
                    id: 4,
                    generation: 3,
                    error: None,
                    ..
                } => finished = true,
                other => panic!("stale or unexpected event: {other:?}"),
            }
        }
        assert!(translated && finished);
    }

    #[test]
    fn context_keeps_four_recent_complete_segments_within_unicode_budget() {
        let mut context = ContextWindow::default();
        for (id, text) in ["old", "one", "two", "three", "four"]
            .into_iter()
            .enumerate()
        {
            context.push(id as u64, text.into());
        }
        assert_eq!(
            context
                .sentences
                .iter()
                .map(|line| line.text.clone())
                .collect::<Vec<_>>(),
            vec!["one", "two", "three", "four"]
        );
        context.push(5, "近".repeat(240));
        context.push(6, "🙂".repeat(240));
        assert_eq!(
            context
                .sentences
                .iter()
                .map(|line| line.text.clone())
                .collect::<Vec<_>>(),
            vec!["近".repeat(240), "🙂".repeat(240)]
        );
        assert_eq!(context.chars(), 480);
        context.push(7, "new".into());
        assert_eq!(
            context
                .sentences
                .iter()
                .map(|line| line.text.clone())
                .collect::<Vec<_>>(),
            vec!["🙂".repeat(240), "new".into()]
        );
    }

    #[test]
    fn context_retains_unicode_tail_of_one_oversized_segment() {
        let mut context = ContextWindow::default();
        context.push(1, format!("{}{}", "古".repeat(30), "🙂한".repeat(240)));
        assert_eq!(
            context
                .sentences
                .iter()
                .map(|line| line.text.clone())
                .collect::<Vec<_>>(),
            vec!["🙂한".repeat(240)]
        );
        assert_eq!(context.chars(), 480);
    }

    #[test]
    fn context_resets_only_after_more_than_eight_seconds_of_audio_idle() {
        let mut context = ContextWindow::default();
        let first = chunk(1, 16_000);
        assert!(!context.observe(&first));
        context.push(1, "previous".into());
        let mut next = chunk(2, 16_000);
        next.start_sample = 16_000 + 8 * 16_000;
        assert!(!context.observe(&next));
        next.start_sample += 16_000 + 8 * 16_000 + 1;
        assert!(context.observe(&next));
        assert!(context.sentences.is_empty());
    }

    #[test]
    fn context_capture_clock_covers_packetless_silence_and_sessions_are_isolated() {
        let mut context = ContextWindow::default();
        let first = chunk(1, 16_000);
        context.observe(&first);
        context.push(1, "previous".into());
        let mut next = chunk(2, 16_000);
        next.start_sample = 16_000;
        next.started_at = first.queued_at + Duration::from_secs(9);
        next.queued_at = next.started_at;
        assert!(context.observe(&next));
        assert!(context.sentences.is_empty());
        assert!(!ContextWindow::default().observe(&next));
        // A large decode backlog cannot change the capture timestamps.
        context.push(2, "current".into());
        next.start_sample += 16_000;
        assert!(!context.observe(&next));
    }

    #[test]
    fn translation_request_snapshots_original_context_and_forwards_truncation() {
        let mut context = ContextWindow::default();
        context.push(6, "original context".into());
        let mut speech = chunk(7, 48_000);
        for truncated in [false, true] {
            speech.truncated = truncated;
            let before = Instant::now();
            let request =
                context.request(42, 0, AudioSource::Microphone, &speech, "current".into());
            assert_eq!((request.session_id, request.id), (42, 7));
            assert_eq!(request.original, "current");
            assert_eq!(
                request.context,
                vec![TranslationContextLine {
                    id: 6,
                    text: "original context".into()
                }]
            );
            assert_eq!(request.truncated, truncated);
            assert!(request.queued_at >= before);
            context.push(8, "next".into());
            assert_eq!(
                request.context,
                vec![TranslationContextLine {
                    id: 6,
                    text: "original context".into()
                }]
            );
            context.sentences.pop();
        }
    }

    #[test]
    fn finish_is_non_cancelling_and_drop_still_cancels() {
        let stop = Arc::new(AtomicBool::new(false));
        let finish = Arc::new(AtomicBool::new(false));
        let (tx, rx) = async_channel::bounded(1);
        let handle = PipelineHandle {
            session_id: 1,
            stop: stop.clone(),
            finish: finish.clone(),
            control: Arc::new(CaptureControl::default()),
            translations: test_translation_control(tx),
            inline_translation: false,
        };
        handle.finish();
        assert!(finish.load(Ordering::Acquire));
        assert!(!stop.load(Ordering::Acquire));
        assert!(!rx.is_closed());
        drop(handle);
        assert!(stop.load(Ordering::Acquire));
        assert!(rx.is_closed());
    }

    #[test]
    fn pause_resume_acknowledges_every_transition_without_closing_translation() {
        let (tx, rx) = async_channel::bounded(1);
        let control = Arc::new(CaptureControl::default());
        let handle = PipelineHandle {
            session_id: 42,
            stop: Arc::new(AtomicBool::new(false)),
            finish: Arc::new(AtomicBool::new(false)),
            control: control.clone(),
            translations: test_translation_control(tx),
            inline_translation: false,
        };
        let before_pause = Instant::now();
        handle.pause();
        handle.pause();
        assert!(control.snapshot().paused);
        handle.resume();
        handle.resume();
        let (events, received) = async_channel::unbounded();
        let queue = Arc::new((Mutex::new(DecodeQueue::default()), Condvar::new()));
        let mut ids = SegmentIds::default();
        assert_eq!(ids.get(AudioSource::System, 1), 1);
        let gate = apply_capture_changes(
            &control,
            &mut HashMap::new(),
            &queue,
            &mut ids,
            before_pause,
            &events,
            handle.session_id(),
            &handle.stop,
        );
        assert!(matches!(
            received.try_recv().unwrap(),
            SubtitleEvent::Paused { session_id: 42 }
        ));
        assert!(matches!(
            received.try_recv().unwrap(),
            SubtitleEvent::Resumed { session_id: 42 }
        ));
        assert!(received.try_recv().is_err());
        assert_eq!(gate.generation, 2);
        assert!(!gate.accepts(0, Instant::now()));
        assert!(!gate.accepts(2, before_pause));
        assert!(gate.accepts(2, Instant::now()));
        assert_eq!(ids.get(AudioSource::System, 1), 1);
        assert_eq!(ids.get(AudioSource::System, 2), 2);
        assert!(!queue.0.lock().unwrap().closed);
        assert!(!rx.is_closed());
        assert!(!handle.stop.load(Ordering::Acquire));

        // Finishing while paused must not resume capture or close translation.
        handle.pause();
        handle.finish();
        handle.resume();
        let (changes, gate) = control.take_changes();
        assert_eq!(changes.len(), 1);
        assert!(changes[0].paused);
        assert!(gate.paused);
        assert!(handle.finish.load(Ordering::Acquire));
        assert!(!rx.is_closed());
        assert!(!handle.stop.load(Ordering::Acquire));
    }

    #[test]
    fn boundary_follows_queued_pre_pause_speech_and_precedes_post_resume_speech() {
        let mut queue = DecodeQueue::default();
        let source = AudioSource::System;
        queue.submit(source, SpeechUpdate::Final(chunk(1, 100)));
        queue.boundary(
            source,
            DecodeBoundary {
                reset_context: true,
                close_preview: None,
            },
        );
        queue.submit(source, SpeechUpdate::Final(chunk(2, 100)));
        queue.closed = true;
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Final(c))) if c.id == 1));
        assert!(matches!(
            queue.pop(),
            Some((
                AudioSource::System,
                DecodeWork::Boundary(DecodeBoundary {
                    reset_context: true,
                    ..
                })
            ))
        ));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Final(c))) if c.id == 2));
        assert!(queue.pop().is_none());
    }

    #[test]
    fn preview_is_latest_only_and_final_has_priority() {
        let mut queue = DecodeQueue::default();
        let source = AudioSource::System;
        queue.submit(source, SpeechUpdate::Preview(chunk(1, 12_800)));
        queue.submit(source, SpeechUpdate::Preview(chunk(1, 22_400)));
        assert_eq!(queue.previews[&source].samples.len(), 22_400);
        queue.submit(source, SpeechUpdate::Final(chunk(1, 24_000)));
        assert!(queue.previews.is_empty());
        queue.submit(source, SpeechUpdate::Preview(chunk(2, 12_800)));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Final(c))) if c.id == 1));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Preview(c))) if c.id == 2));
    }

    #[test]
    fn ended_invalidates_an_inflight_preview_without_erasing_the_next_segment() {
        let mut queue = DecodeQueue::default();
        let source = AudioSource::System;
        queue.submit(source, SpeechUpdate::Preview(chunk(1, 12_800)));
        let _inflight = queue.pop().unwrap();
        queue.submit(source, SpeechUpdate::Ended(1));
        assert!(!queue.commit_preview(source, 1));
        assert_eq!(queue.active.get(&source), None);
        queue.submit(source, SpeechUpdate::Preview(chunk(2, 12_800)));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Boundary(_)))));
        assert_eq!(queue.active.get(&source), Some(&2));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Preview(c))) if c.id == 2));
    }

    #[test]
    fn saturated_queue_reports_evicted_finals_and_closes_the_rendered_preview() {
        let mut queue = DecodeQueue::default();
        let source = AudioSource::System;
        queue.submit(source, SpeechUpdate::Preview(chunk(1, 100)));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Preview(_)))));
        assert!(queue.commit_preview(source, 1));
        queue.boundary(AudioSource::Microphone, DecodeBoundary::default());
        for id in 1..=MAX_PENDING_FINALS as u64 + 2 {
            let mut speech = chunk(id, 100);
            speech.start_sample = id * 100;
            queue.submit(source, SpeechUpdate::Final(speech));
        }
        queue.submit(source, SpeechUpdate::Ended(MAX_PENDING_FINALS as u64 + 3));
        assert_eq!(queue.finals.len(), MAX_PENDING_FINALS);
        let Some((AudioSource::System, DecodeWork::Dropped(gap))) = queue.pop() else {
            panic!("expected a loss notice before the surviving finals");
        };
        assert_eq!(
            (
                gap.count,
                gap.start_sample,
                gap.end_sample,
                gap.close_preview
            ),
            (2, 100, 300, Some(1))
        );
        assert!(matches!(
            queue.pop(),
            Some((AudioSource::Microphone, DecodeWork::Boundary(_)))
        ));
        assert!(matches!(queue.pop(), Some((_, DecodeWork::Final(c))) if c.id == 3));
    }

    #[test]
    fn capture_gap_uses_packet_end_and_next_capture_timestamp() {
        let end = Instant::now();
        let idle_limit = Duration::from_millis(800);
        assert!(!capture_gap(
            Some(end),
            end + Duration::from_millis(799),
            idle_limit
        ));
        assert!(capture_gap(Some(end), end + idle_limit, idle_limit));
    }

    #[test]
    fn punctuation_only_recognitions_are_not_subtitles() {
        assert!(!has_meaningful_text("?"));
        assert!(!has_meaningful_text("。"));
        assert!(!has_meaningful_text(" …！ "));
        assert!(has_meaningful_text("あ。"));
        assert!(has_meaningful_text("Yes."));
        assert!(has_meaningful_text("字幕"));
        assert!(has_meaningful_text("네."));
    }

    #[test]
    fn control_tags_are_stripped_before_display() {
        assert_eq!(clean_recognized_text("<|Speech|>"), "");
        assert_eq!(clean_recognized_text(" <|Speech|> "), "");
        assert_eq!(clean_recognized_text("<|zh|><|Speech|>你好。"), "你好。");
        assert_eq!(clean_recognized_text("hello<|NEUTRAL|>"), "hello");
        assert_eq!(clean_recognized_text("a < b"), "a < b");
        assert_eq!(clean_recognized_text("unclosed <|tag"), "unclosed <|tag");
    }
    #[test]
    fn source_local_ids_share_one_stable_session_namespace() {
        let mut ids = SegmentIds::default();
        assert_eq!(ids.get(AudioSource::System, 1), 1);
        assert_eq!(ids.get(AudioSource::Microphone, 1), 2);
        assert_eq!(ids.get(AudioSource::System, 1), 1);
        assert_eq!(ids.get(AudioSource::Microphone, 2), 3);
    }

    #[test]
    fn packet_clock_mapping_preserves_gaps_and_both_previews() {
        let epoch = Instant::now();
        let queue = Arc::new((Mutex::new(DecodeQueue::default()), Condvar::new()));
        let mut ids = SegmentIds::default();
        let first = session_sample(epoch, epoch + Duration::from_secs(2));
        let after_gap = session_sample(epoch, epoch + Duration::from_secs(9));
        assert_eq!((first, after_gap), (32_000, 144_000));
        submit_updates(
            &queue,
            &mut ids,
            AudioSource::System,
            first as i128,
            epoch,
            vec![SpeechUpdate::Preview(chunk(1, 16_000))],
            None,
        );
        submit_updates(
            &queue,
            &mut ids,
            AudioSource::Microphone,
            after_gap as i128,
            epoch,
            vec![SpeechUpdate::Preview(chunk(1, 16_000))],
            None,
        );
        let mut pending = queue.0.lock().unwrap();
        assert_eq!(pending.previews.len(), 2);
        assert_eq!(
            pending.previews[&AudioSource::Microphone].start_sample,
            144_000
        );
        assert_eq!(pending.previews[&AudioSource::System].start_sample, 32_000);
        let (a, _) = pending.pop().unwrap();
        let (b, _) = pending.pop().unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn duplicate_requires_cross_source_long_text_and_near_overlapping_audio() {
        let mut recent = VecDeque::new();
        let mut speech = chunk(1, 32_000);
        let text = "this is a sufficiently long sentence";
        assert!(!duplicate_final(
            &mut recent,
            AudioSource::System,
            &speech,
            text
        ));
        assert!(!duplicate_final(
            &mut recent,
            AudioSource::System,
            &speech,
            text
        ));
        assert!(duplicate_final(
            &mut recent,
            AudioSource::Microphone,
            &speech,
            text
        ));
        assert!(!duplicate_final(
            &mut recent,
            AudioSource::Microphone,
            &speech,
            "yes"
        ));
        assert!(!duplicate_final(
            &mut recent,
            AudioSource::Microphone,
            &speech,
            "this is a different sentence"
        ));
        speech.start_sample = 160_000;
        assert!(!duplicate_final(
            &mut recent,
            AudioSource::Microphone,
            &speech,
            text
        ));
    }

    #[test]
    fn preview_cooldown_keeps_latest_preview_and_isolates_sources() {
        let mut queue = DecodeQueue::default();
        queue.submit(AudioSource::System, SpeechUpdate::Preview(chunk(1, 0)));
        queue.submit(AudioSource::Microphone, SpeechUpdate::Preview(chunk(2, 0)));
        let mut last = HashMap::new();
        let interval = Duration::from_secs(5);
        // System is cooling down; Microphone should still pop immediately while System stays queued.
        last.insert(AudioSource::System, Instant::now());
        let (work, wait) = queue.pop_ready(interval, &last);
        assert!(
            matches!(work, Some((AudioSource::Microphone, DecodeWork::Preview(c))) if c.id == 2)
        );
        assert!(wait.is_none());
        // System preview was not dropped during cooldown.
        assert!(queue.previews.contains_key(&AudioSource::System));
        let (work, wait) = queue.pop_ready(interval, &last);
        assert!(work.is_none());
        assert!(wait.is_some_and(|d| d > Duration::ZERO && d <= interval));
        assert!(queue.previews.contains_key(&AudioSource::System));
    }
}
