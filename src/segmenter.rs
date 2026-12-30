//! Voice-activity segmentation on 16 kHz mono audio (TEN-VAD via sherpa-onnx).

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use sherpa_onnx::{TenVadModelConfig, VadModelConfig, VoiceActivityDetector};

const SAMPLE_RATE: usize = 16_000;
const WINDOW: usize = 256;
const PRE_ROLL: usize = 8_000;
const FIRST_PREVIEW: usize = 8_000;
const PREVIEW_STEP: usize = 8_000;
const MAX_PREVIEW_WINDOW: usize = 8 * SAMPLE_RATE;

/// Prefer a clear 30 ms energy valley near a forced boundary. Require speech
/// energy on both sides so steady audio, silence and gradual fades keep the
/// original boundary; do not shorten small chunks by more than half.
fn forced_cut(samples: &[f32]) -> usize {
    const FRAME: usize = SAMPLE_RATE * 30 / 1_000;
    const LOOKBACK: usize = SAMPLE_RATE * 720 / 1_000;
    const CONTEXT: usize = 2;

    let start = samples
        .len()
        .saturating_sub(LOOKBACK)
        .max(samples.len() / 2);
    let energy: Vec<f64> = samples[start..]
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| frame.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>())
        .collect();
    let mut cut = samples.len();
    let mut best_ratio = 0.25;
    // Prefer the later valley when relative depths are equal.
    for i in (CONTEXT..energy.len().saturating_sub(CONTEXT)).rev() {
        let before = energy[i - CONTEXT..i].iter().sum::<f64>() / CONTEXT as f64;
        let after = energy[i + 1..i + 1 + CONTEXT].iter().sum::<f64>() / CONTEXT as f64;
        let surrounding = before.min(after);
        if surrounding > 0.0 && energy[i] < surrounding * best_ratio {
            best_ratio = energy[i] / surrounding;
            cut = start + i * FRAME + FRAME / 2;
        }
    }
    cut
}

/// One detected speech segment, in 16 kHz mono samples.
pub struct SpeechChunk {
    pub id: u64,
    pub samples: Vec<f32>,
    pub start_sample: u64,
    /// Estimated wall-clock start including the retained pre-roll.
    pub started_at: Instant,
    pub queued_at: Instant,
    /// True only when our explicit maximum-duration flush ended speech.
    pub truncated: bool,
}

pub enum SpeechUpdate {
    Preview(SpeechChunk),
    Final(SpeechChunk),
    Ended(u64),
}

struct GrowingSpeech {
    chunk: SpeechChunk,
    next_preview: usize,
    continuation: bool,
}

impl GrowingSpeech {
    fn preview(&mut self) -> Option<SpeechChunk> {
        if self.chunk.samples.len() < self.next_preview {
            return None;
        }
        self.next_preview = self.chunk.samples.len() + PREVIEW_STEP;
        let offset = self.chunk.samples.len().saturating_sub(MAX_PREVIEW_WINDOW);
        Some(SpeechChunk {
            id: self.chunk.id,
            start_sample: self.chunk.start_sample + offset as u64,
            samples: self.chunk.samples[offset..].to_vec(),
            started_at: self.chunk.started_at,
            queued_at: Instant::now(),
            truncated: false,
        })
    }
}

/// Suppress DC and low-frequency rumble before speech detection and decoding.
#[derive(Default)]
struct SpeechHighPass {
    previous_input: f32,
    previous_output: f32,
}

impl SpeechHighPass {
    fn process(&mut self, input: f32) -> f32 {
        let input = if input.is_finite() { input } else { 0.0 };
        // First-order high-pass with a cutoff near 80 Hz at 16 kHz.
        let output = 0.969 * (self.previous_output + input - self.previous_input);
        let output = if output.is_finite() { output } else { 0.0 };
        self.previous_input = input;
        self.previous_output = output;
        output
    }
}

pub struct Segmenter {
    vad: VoiceActivityDetector,
    speech_filter: Option<SpeechHighPass>,
    pending: VecDeque<f32>,
    history: VecDeque<f32>,
    active: Option<GrowingSpeech>,
    position: u64,
    segment_floor: u64,
    vad_offset: u64,
    next_id: u64,
    max_samples: usize,
}

impl Segmenter {
    pub fn for_capture(
        vad_model: &Path,
        min_silence_seconds: f32,
        max_speech_seconds: f32,
    ) -> Result<Self> {
        let mut segmenter = Self::new(
            vad_model,
            0.5,
            min_silence_seconds,
            0.25,
            max_speech_seconds,
        )?;
        segmenter.speech_filter = Some(SpeechHighPass::default());
        Ok(segmenter)
    }

    pub fn new(
        vad_model: &Path,
        threshold: f32,
        min_silence_seconds: f32,
        min_speech_seconds: f32,
        max_speech_seconds: f32,
    ) -> Result<Self> {
        let config = VadModelConfig {
            ten_vad: TenVadModelConfig {
                model: Some(vad_model.to_string_lossy().into_owned()),
                threshold,
                min_silence_duration: min_silence_seconds,
                min_speech_duration: min_speech_seconds,
                window_size: WINDOW as i32,
                max_speech_duration: max_speech_seconds,
            },
            sample_rate: SAMPLE_RATE as i32,
            num_threads: 1,
            ..Default::default()
        };
        let vad = VoiceActivityDetector::create(&config, max_speech_seconds + 2.0)
            .context("create TEN-VAD (check the model path)")?;
        Ok(Self {
            vad,
            speech_filter: None,
            pending: VecDeque::new(),
            history: VecDeque::new(),
            active: None,
            position: 0,
            segment_floor: 0,
            vad_offset: 0,
            next_id: 0,
            max_samples: ((max_speech_seconds * SAMPLE_RATE as f32) as usize).max(WINDOW),
        })
    }

    /// Process individual VAD windows so transitions inside a capture packet
    /// cannot attach the next utterance to the previous preview.
    pub fn push(&mut self, samples: &[f32]) -> Vec<SpeechUpdate> {
        if let Some(filter) = &mut self.speech_filter {
            self.pending
                .extend(samples.iter().map(|&sample| filter.process(sample)));
        } else {
            self.pending.extend(samples);
        }
        let mut updates = Vec::new();
        let mut window = [0.0f32; WINDOW];
        while self.pending.len() >= WINDOW {
            for (dst, src) in window.iter_mut().zip(self.pending.drain(..WINDOW)) {
                *dst = src;
            }
            self.accept(&window, &mut updates, true);
        }
        updates
    }

    fn accept(&mut self, samples: &[f32], updates: &mut Vec<SpeechUpdate>, enforce_max: bool) {
        self.position += samples.len() as u64;
        self.history.extend(samples);
        while self.history.len() > PRE_ROLL {
            self.history.pop_front();
        }
        if let Some(active) = &mut self.active {
            active.chunk.samples.extend_from_slice(samples);
        }
        // Only the detector sees window padding; all application clocks and
        // retained audio count real capture samples exclusively.
        if samples.len() < WINDOW {
            let mut window = [0.0; WINDOW];
            window[..samples.len()].copy_from_slice(samples);
            self.vad.accept_waveform(&window);
        } else {
            self.vad.accept_waveform(samples);
        }
        self.drain(updates, self.position, false);
        if self.vad.detected() && self.active.is_none() {
            let count = self
                .history
                .len()
                .min((self.position - self.segment_floor) as usize);
            self.next_id += 1;
            self.active = Some(GrowingSpeech {
                chunk: SpeechChunk {
                    id: self.next_id,
                    samples: self
                        .history
                        .iter()
                        .skip(self.history.len() - count)
                        .copied()
                        .collect(),
                    start_sample: self.position - count as u64,
                    started_at: Instant::now()
                        - Duration::from_secs_f64(count as f64 / SAMPLE_RATE as f64),
                    queued_at: Instant::now(),
                    truncated: false,
                },
                next_preview: FIRST_PREVIEW,
                continuation: false,
            });
        }
        if enforce_max
            && self
                .active
                .as_ref()
                .is_some_and(|s| s.chunk.samples.len() >= self.max_samples)
        {
            let active = self.active.as_mut().unwrap();
            let cut = forced_cut(&active.chunk.samples);
            let boundary = active.chunk.start_sample + cut as u64;
            let started_at =
                active.chunk.started_at + Duration::from_secs_f64(cut as f64 / SAMPLE_RATE as f64);
            // A moved boundary can precede the usual 0.5 s history. Replay
            // enough real audio to include the entire retained continuation,
            // plus available context, while keeping the clock at position.
            let history: Vec<_> = if cut < active.chunk.samples.len() {
                let replay_len = (PRE_ROLL + active.chunk.samples.len() - cut)
                    .min(active.chunk.samples.len())
                    / WINDOW
                    * WINDOW;
                active.chunk.samples[active.chunk.samples.len() - replay_len..].to_vec()
            } else {
                self.history.iter().copied().collect()
            };
            // finish_active truncates: detach the tail first so every sample
            // after the chosen boundary belongs exclusively to the next id.
            let tail = active.chunk.samples.split_off(cut);
            // A native flush must be followed by reset before more input:
            // flush does not reset detection state or the native input clock.
            self.finish_active(updates, boundary, true);
            self.vad.flush();
            self.vad.reset();
            // Replay only real recent samples to restore VAD context and
            // speech onset latency. The floor prevents already finalized audio
            // appearing again; the native clock includes the retained tail.
            let replay_len = history.len() / WINDOW * WINDOW;
            self.vad_offset = self.position - replay_len as u64;
            for window in history[history.len() - replay_len..].chunks(WINDOW) {
                self.vad.accept_waveform(window);
            }
            self.vad.clear();
            self.segment_floor = boundary;
            // A forced boundary is still ongoing speech. Retain even a tiny
            // continuation until an actual endpoint or stop, independently of
            // whether replay has already re-established native detection.
            self.next_id += 1;
            self.active = Some(GrowingSpeech {
                chunk: SpeechChunk {
                    id: self.next_id,
                    samples: tail,
                    start_sample: boundary,
                    started_at,
                    queued_at: Instant::now(),
                    truncated: false,
                },
                next_preview: FIRST_PREVIEW,
                continuation: true,
            });
            return;
        }
        if !self.vad.detected() {
            if self.active.as_ref().is_some_and(|s| s.continuation) {
                self.finish_active(updates, self.position, false);
            } else if let Some(active) = self.active.take() {
                updates.push(SpeechUpdate::Ended(active.chunk.id));
                self.segment_floor = self.position;
            }
        } else if let Some(preview) = self.active.as_mut().and_then(GrowingSpeech::preview) {
            updates.push(SpeechUpdate::Preview(preview));
        }
    }

    /// Flush the partial window too; padding is removed from final audio.
    pub fn flush(&mut self) -> Vec<SpeechUpdate> {
        let mut updates = Vec::new();
        if !self.pending.is_empty() {
            let tail: Vec<_> = self.pending.drain(..).collect();
            if let Some(active) = &mut self.active {
                // Stop is the endpoint. Padding must not let VAD discard a
                // real continuation shorter than its minimum speech duration.
                self.position += tail.len() as u64;
                active.chunk.samples.extend_from_slice(&tail);
            } else {
                self.accept(&tail, &mut updates, false);
            }
        }
        self.finish_active(&mut updates, self.position, false);
        self.vad.flush();
        self.drain(&mut updates, self.position, false);
        // Flush is terminal for this native stream. Reset before accepting
        // more audio (packetless idle may call flush repeatedly).
        self.vad.reset();
        self.vad_offset = self.position;
        self.segment_floor = self.position;
        self.history.clear();
        if let Some(filter) = &mut self.speech_filter {
            *filter = SpeechHighPass::default();
        }
        updates
    }

    fn finish_active(&mut self, updates: &mut Vec<SpeechUpdate>, end: u64, truncated: bool) {
        if let Some(mut active) = self.active.take() {
            active
                .chunk
                .samples
                .truncate(end.saturating_sub(active.chunk.start_sample) as usize);
            if active.chunk.samples.is_empty() {
                updates.push(SpeechUpdate::Ended(active.chunk.id));
            } else {
                self.segment_floor = active.chunk.start_sample + active.chunk.samples.len() as u64;
                active.chunk.truncated = truncated;
                active.chunk.queued_at = Instant::now();
                updates.push(SpeechUpdate::Final(active.chunk));
            }
        }
    }

    fn drain(&mut self, updates: &mut Vec<SpeechUpdate>, end: u64, truncated: bool) {
        while let Some(segment) = self.vad.front() {
            let raw_start = self.vad_offset + segment.start().max(0) as u64;
            let segment_end = (raw_start + segment.samples().len() as u64).min(end);
            if self
                .active
                .as_ref()
                .is_some_and(|s| s.chunk.start_sample < segment_end)
            {
                // Keep the exact pre-roll already shown in previews, trimming
                // only the trailing silence excluded by the native endpoint.
                self.finish_active(updates, segment_end, truncated);
            } else if segment_end > self.segment_floor {
                let start = raw_start.max(self.segment_floor);
                if start < segment_end {
                    self.next_id += 1;
                    updates.push(SpeechUpdate::Final(SpeechChunk {
                        id: self.next_id,
                        samples: segment.samples()
                            [(start - raw_start) as usize..(segment_end - raw_start) as usize]
                            .to_vec(),
                        start_sample: start,
                        started_at: Instant::now()
                            - Duration::from_secs_f64((end - start) as f64 / SAMPLE_RATE as f64),
                        queued_at: Instant::now(),
                        truncated,
                    }));
                }
            }
            self.segment_floor = self.segment_floor.max(segment_end);
            self.vad.pop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_cut_selects_a_valley_and_preserves_the_tail() {
        const FRAME: usize = SAMPLE_RATE * 30 / 1_000;
        let len = SAMPLE_RATE * 3;
        assert_eq!(forced_cut(&vec![0.5; len]), len);
        assert_eq!(forced_cut(&vec![0.0; len]), len);
        // A gradual fade is not a valley bounded by speech on both sides.
        let fade: Vec<_> = (0..len).map(|i| (len - i) as f32 / len as f32).collect();
        assert_eq!(forced_cut(&fade), len);
        assert_eq!(forced_cut(&[0.0; WINDOW]), WINDOW);

        let mut original: Vec<_> = (0..len).map(|i| 0.5 + (i % 97) as f32 / 1_000.0).collect();
        let valley_start = len - 8 * FRAME;
        original[valley_start..valley_start + FRAME].fill(0.01);
        let cut = forced_cut(&original);
        assert_eq!(cut, valley_start + FRAME / 2);
        // This is the same ownership transfer performed before finish_active
        // truncates. A preview may already include the transferred samples.
        let mut head = original.clone();
        let tail = head.split_off(cut);
        let start_sample = 123_u64;
        let boundary = start_sample + head.len() as u64;
        assert_eq!(boundary, start_sample + cut as u64);
        assert_eq!(boundary + tail.len() as u64, start_sample + len as u64);
        assert_eq!(head.as_slice(), &original[..cut]);
        assert_eq!(tail.as_slice(), &original[cut..]);
        head.extend_from_slice(&tail);
        assert_eq!(head, original);
        // A dip without a clear energy reduction keeps the original boundary.
        original[valley_start..valley_start + FRAME].fill(0.4);
        assert_eq!(forced_cut(&original), len);
    }

    #[test]
    fn preview_uses_sample_growth_and_keeps_the_beginning() {
        let mut speech = GrowingSpeech {
            chunk: SpeechChunk {
                id: 7,
                start_sample: 42,
                samples: vec![1.0; FIRST_PREVIEW - 1],
                started_at: Instant::now(),
                queued_at: Instant::now(),
                truncated: false,
            },
            next_preview: FIRST_PREVIEW,
            continuation: false,
        };
        assert!(speech.preview().is_none());
        speech.chunk.samples.push(2.0);
        let first = speech.preview().unwrap();
        assert!(!first.truncated);
        // Preview never inherits a final boundary's forced-cut marker.
        speech.chunk.truncated = true;
        assert_eq!(
            (first.id, first.start_sample, first.samples.len()),
            (7, 42, FIRST_PREVIEW)
        );
        speech.chunk.samples.extend(vec![3.0; PREVIEW_STEP - 1]);
        assert!(speech.preview().is_none());
        speech.chunk.samples.push(4.0);
        let second = speech.preview().unwrap();
        assert!(!second.truncated);
        assert_eq!(second.samples.len(), FIRST_PREVIEW + PREVIEW_STEP);
        assert_eq!(&second.samples[..FIRST_PREVIEW], first.samples.as_slice());
    }

    #[test]
    fn high_pass_sanitizes_non_finite_samples() {
        let mut filter = SpeechHighPass::default();
        assert!(filter.process(0.5).is_finite());
        assert!(filter.process(f32::NAN).is_finite());
        assert!(filter.process(f32::INFINITY).is_finite());
        let next = filter.process(0.25);
        assert!(next.is_finite());
    }
}
