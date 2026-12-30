//! Events that drive the subtitle overlay.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_channel::{Sender, TrySendError};

#[derive(Debug, Clone)]
pub enum SubtitleEvent {
    /// Models are loaded and capture has been started.
    Ready { session_id: u64 },
    /// Capture is gated and current VAD speech has been finalized into the
    /// existing decode queue. Earlier ASR/translation results may still arrive.
    Paused { session_id: u64 },
    /// The same session accepts only audio captured after the resume boundary.
    /// This acknowledges the control change, not the arrival of fresh audio.
    Resumed { session_id: u64 },
    /// All ASR and translation workers have stopped publishing.
    Stopped { session_id: u64 },
    /// A transient status message ("loading model", "waiting for audio", ...).
    Status { session_id: u64, text: String },
    /// Source/voice association, published before its preview or segment.
    Metadata {
        session_id: u64,
        id: u64,
        source: crate::audio::AudioSource,
        speaker: Option<u32>,
    },
    SourceStatus {
        session_id: u64,
        source: crate::audio::AudioSource,
        text: String,
    },
    /// Temporary text while speech is still in progress.
    Preview {
        session_id: u64,
        id: u64,
        text: String,
        translation: Option<String>,
    },
    /// Speech finished without a usable transcription.
    SpeechEnded { session_id: u64, id: u64 },
    /// One finalized ASR segment, optionally with an inline translation result.
    Segment {
        session_id: u64,
        id: u64,
        original: String,
        translation: Option<Result<String, String>>,
        start_seconds: f64,
        end_seconds: f64,
        translation_expected: bool,
        truncated: bool,
    },
    /// Chinese translation for a specific segment.
    Translation {
        session_id: u64,
        id: u64,
        /// Accept only the current PipelineHandle::translation_generation().
        generation: u64,
        text: String,
    },
    /// Terminal translation state, including queue rejection and empty output.
    TranslationFinished {
        session_id: u64,
        id: u64,
        generation: u64,
        error: Option<String>,
    },
    /// Recoverable or fatal error to show in the overlay.
    Error { session_id: u64, text: String },
}

impl SubtitleEvent {
    pub fn session_id(&self) -> u64 {
        match self {
            Self::Ready { session_id }
            | Self::Paused { session_id }
            | Self::Resumed { session_id }
            | Self::Stopped { session_id }
            | Self::TranslationFinished { session_id, .. }
            | Self::Status { session_id, .. }
            | Self::Metadata { session_id, .. }
            | Self::SourceStatus { session_id, .. }
            | Self::Preview { session_id, .. }
            | Self::SpeechEnded { session_id, .. }
            | Self::Segment { session_id, .. }
            | Self::Translation { session_id, .. }
            | Self::Error { session_id, .. } => *session_id,
        }
    }
}

/// Tracks revisions independently of rendering; finalized segments never reopen.
#[derive(Default)]
pub(crate) struct PreviewState {
    current_id: Option<u64>,
    active: BTreeMap<u64, (String, Option<String>)>,
    finalized: HashSet<u64>,
    pub text: String,
    pub translation: String,
    pub stable_prefix: usize,
}

impl PreviewState {
    #[cfg(test)]
    pub fn update(&mut self, id: u64, text: String) -> bool {
        self.update_bilingual(id, text, None)
    }

    pub fn update_bilingual(&mut self, id: u64, text: String, translation: Option<String>) -> bool {
        if id == 0
            || self.finalized.contains(&id)
            || self
                .active
                .get(&id)
                .is_some_and(|prev| prev.0 == text && prev.1 == translation)
        {
            return false;
        }
        self.stable_prefix = if self.current_id == Some(id) {
            stable_prefix(&self.text, &text)
        } else {
            0
        };
        self.translation = translation.clone().unwrap_or_default();
        self.active.insert(id, (text.clone(), translation));
        self.current_id = Some(id);
        self.text = text;
        true
    }

    pub fn finish(&mut self, id: u64) -> bool {
        self.finalized.insert(id);
        let removed = self.active.remove(&id).is_some();
        if self.current_id == Some(id) {
            if let Some((&next_id, (next_text, next_translation))) = self.active.iter().next_back()
            {
                self.current_id = Some(next_id);
                self.text = next_text.clone();
                self.translation = next_translation.clone().unwrap_or_default();
            } else {
                self.current_id = None;
                self.text.clear();
                self.translation.clear();
            }
            self.stable_prefix = 0;
            return true;
        }
        removed
    }
}

fn stable_prefix(previous: &str, current: &str) -> usize {
    let common = previous
        .chars()
        .zip(current.chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum::<usize>();
    // Keep the last word mutable, including a word cut in the middle.
    let prefix = &current[..common];
    prefix
        .char_indices()
        .rev()
        .find_map(|(index, ch)| {
            (!ch.is_alphabetic() && !ch.is_numeric() && ch != '\''
                || matches!(ch as u32, 0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7A3))
            .then_some(index + ch.len_utf8())
        })
        .unwrap_or(0)
}

/// Preserve events under backpressure, but let stopped workers exit even if
/// the UI no longer drains a bounded event channel.
pub(crate) fn publish(events: &Sender<SubtitleEvent>, mut event: SubtitleEvent, stop: &AtomicBool) {
    while !stop.load(Ordering::Acquire) {
        match events.try_send(event) {
            Ok(()) | Err(TrySendError::Closed(_)) => return,
            Err(TrySendError::Full(pending)) => event = pending,
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn bilingual_preview_updates_translation_without_changing_the_original() {
        let mut state = PreviewState::default();
        assert!(state.update_bilingual(1, "Hello".into(), Some("你".into())));
        assert!(state.update_bilingual(1, "Hello".into(), Some("你好".into())));
        assert_eq!(state.translation, "你好");
        assert!(state.update(2, "다음".into()));
        assert!(state.translation.is_empty());
        assert!(state.finish(2));
        assert_eq!(state.translation, "你好");
        assert!(state.finish(1));
        assert!(!state.update_bilingual(1, "Hello".into(), Some("你好".into())));
    }

    #[test]
    fn revisions_keep_word_boundaries_and_allow_correction() {
        let mut state = PreviewState::default();
        assert!(state.update(1, "hello wor".into()));
        assert!(state.update(1, "hello world".into()));
        assert_eq!(&state.text[..state.stable_prefix], "hello ");
        assert!(!state.update(1, "hello world".into()));
        assert!(state.update(1, "yellow world".into()));
        assert_eq!(state.stable_prefix, 0);
        assert!(state.update(2, "日本語の字幕".into()));
        assert!(state.update(2, "日本語の字幕です".into()));
        assert_eq!(&state.text[..state.stable_prefix], "日本語の字幕");
    }

    #[test]
    fn late_results_cannot_reopen_or_clear_newer_speech() {
        let mut state = PreviewState::default();
        assert!(state.update(1, "first".into()));
        assert!(state.finish(1));
        assert!(!state.update(1, "late".into()));
        assert!(state.update(2, "second".into()));
        assert!(!state.finish(1));
        assert_eq!(state.text, "second");
        assert!(state.finish(2));
        assert!(state.text.is_empty());
        assert!(state.update(3, "third".into()));
        assert_eq!(state.stable_prefix, 0);
    }

    #[test]
    fn concurrent_sources_preserve_ongoing_preview_when_short_utterance_finishes() {
        let mut state = PreviewState::default();
        assert!(state.update(1, "ongoing system speech".into()));
        assert!(state.update(2, "mic short".into()));
        assert_eq!(state.text, "mic short");
        assert!(state.finish(2));
        assert_eq!(state.text, "ongoing system speech");
        assert!(state.update(1, "ongoing system speech continues".into()));
        assert_eq!(state.text, "ongoing system speech continues");
        assert!(state.finish(1));
        assert!(state.text.is_empty());
    }
}
