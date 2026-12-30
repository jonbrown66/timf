use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TranslationState {
    NotRequested,
    Pending,
    Complete,
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: u64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub original: String,
    pub translation: String,
    pub state: TranslationState,
    #[serde(default)]
    pub source: crate::audio::AudioSource,
    #[serde(default)]
    pub speaker: Option<u32>,
    /// Ended at the forced duration limit, so the next segment continues it.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Session {
    pub records: Vec<Record>,
    #[serde(skip)]
    indices: HashMap<u64, usize>,
    pub revision: u64,
}

impl Session {
    /// Rebuild the skipped lookup index after deserialization, before editing.
    pub fn rebuild_indices(&mut self) {
        self.indices = self
            .records
            .iter()
            .enumerate()
            .map(|(i, record)| (record.id, i))
            .collect();
    }

    pub fn set_metadata(
        &mut self,
        id: u64,
        source: crate::audio::AudioSource,
        speaker: Option<u32>,
    ) -> Option<usize> {
        let index = *self.indices.get(&id)?;
        self.records[index].source = source;
        self.records[index].speaker = speaker;
        self.revision += 1;
        Some(index)
    }

    #[cfg(test)]
    pub fn push(
        &mut self,
        id: u64,
        original: String,
        start_seconds: f64,
        end_seconds: f64,
        expected: bool,
    ) -> Option<usize> {
        self.push_segment(id, original, start_seconds, end_seconds, expected, false)
    }

    pub fn push_segment(
        &mut self,
        id: u64,
        original: String,
        start_seconds: f64,
        end_seconds: f64,
        expected: bool,
        truncated: bool,
    ) -> Option<usize> {
        if self.indices.contains_key(&id) {
            return None;
        }
        let index = self.records.len();
        self.records.push(Record {
            id,
            original,
            start_seconds,
            end_seconds,
            translation: String::new(),
            source: Default::default(),
            speaker: None,
            truncated,
            state: if expected {
                TranslationState::Pending
            } else {
                TranslationState::NotRequested
            },
        });
        self.indices.insert(id, index);
        self.revision += 1;
        Some(index)
    }

    pub fn translate(&mut self, id: u64, text: String) -> Option<usize> {
        let index = *self.indices.get(&id)?;
        let record = &mut self.records[index];
        if record.state != TranslationState::Pending {
            return None;
        }
        record.translation = text;
        self.revision += 1;
        Some(index)
    }

    pub fn finish_translation(&mut self, id: u64, error: Option<String>) -> Option<usize> {
        let index = *self.indices.get(&id)?;
        let record = &mut self.records[index];
        if record.state != TranslationState::Pending {
            return None;
        }
        record.state = match error {
            Some(error) => TranslationState::Failed(error),
            None if record.translation.trim().is_empty() => TranslationState::Failed(
                "translation endpoint returned an empty translation".into(),
            ),
            None => TranslationState::Complete,
        };
        self.revision += 1;
        Some(index)
    }

    pub fn retry_translation(&mut self, id: u64) -> Option<usize> {
        let index = *self.indices.get(&id)?;
        let record = &mut self.records[index];
        if record.state == TranslationState::Pending {
            return None;
        }
        record.translation.clear();
        record.state = TranslationState::Pending;
        self.revision += 1;
        Some(index)
    }

    pub fn update_text(&mut self, id: u64, original: String, translation: String) -> Option<usize> {
        let index = *self.indices.get(&id)?;
        let record = &mut self.records[index];
        let trimmed_original = original.trim();
        if trimmed_original.is_empty() {
            return None;
        }
        let trimmed_translation = translation.trim();
        record.original = trimmed_original.to_owned();
        record.translation = trimmed_translation.to_owned();
        if !trimmed_translation.is_empty() {
            record.state = TranslationState::Complete;
        } else if record.state == TranslationState::Complete {
            record.state = TranslationState::NotRequested;
        }
        self.revision += 1;
        Some(index)
    }

    pub fn settle(&mut self) {
        for record in &mut self.records {
            if record.state == TranslationState::Pending {
                record.state = TranslationState::Cancelled;
            }
        }
        self.revision += 1;
    }

    /// Construct a serialization snapshot without rebuilding lookup indices.
    pub fn snapshot_with_records(records: Vec<Record>, revision: u64) -> Self {
        Self {
            records,
            indices: HashMap::new(),
            revision,
        }
    }

    pub fn text_ordered(&self, order: &[usize]) -> String {
        if order.len() == self.records.len() {
            order
                .iter()
                .filter_map(|&i| self.records.get(i))
                .map(Record::text)
                .collect::<Vec<_>>()
                .join("\n\n")
        } else {
            self.records
                .iter()
                .map(Record::text)
                .collect::<Vec<_>>()
                .join("\n\n")
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> String {
        self.text_ordered(&[])
    }
}

impl Record {
    pub(super) fn live_translation(&self) -> Option<&str> {
        (matches!(
            self.state,
            TranslationState::Pending | TranslationState::Complete
        ) && !self.translation.trim().is_empty())
        .then_some(self.translation.as_str())
    }

    pub(crate) fn completed_translation(&self) -> Option<&str> {
        (self.state == TranslationState::Complete && !self.translation.trim().is_empty())
            .then_some(self.translation.as_str())
    }

    pub fn text(&self) -> String {
        let mut text = format!(
            "[{} – {}]\n{}",
            timestamp(self.start_seconds),
            timestamp(self.end_seconds),
            self.original
        );
        if !self.translation.is_empty() {
            text.push('\n');
            text.push_str(&self.translation);
        }
        let status = match &self.state {
            TranslationState::NotRequested => Some("翻译未请求".to_owned()),
            TranslationState::Pending => Some("翻译未完成".to_owned()),
            TranslationState::Failed(error) => Some(format!("翻译失败：{error}")),
            TranslationState::Cancelled => Some("翻译已取消".to_owned()),
            TranslationState::Complete => None,
        };
        if let Some(status) = status {
            text.push_str(&format!("\n[{status}]"));
        }
        text
    }
}

pub fn timestamp(seconds: f64) -> String {
    let seconds = seconds.max(0.) as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// Summary references currently accept [mm:ss], with minutes of any length.
#[cfg(test)]
pub fn references(text: &str) -> Vec<(String, f64)> {
    let mut result = Vec::new();
    for part in text.split('[').skip(1) {
        let Some((label, _)) = part.split_once(']') else {
            continue;
        };
        let Some((minutes, seconds)) = label.split_once(':') else {
            continue;
        };
        if minutes.is_empty()
            || seconds.len() != 2
            || !minutes.bytes().all(|b| b.is_ascii_digit())
            || !seconds.bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        if let (Ok(m), Ok(s)) = (minutes.parse::<u64>(), seconds.parse::<u64>())
            && s < 60
            && !result.iter().any(|(existing, _)| existing == label)
        {
            result.push((label.to_owned(), m as f64 * 60. + s as f64));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_translation_updates_old_record_without_losing_history() {
        let mut session = Session::default();
        session.push(1, "first".into(), 0.5, 2.4, true);
        session.push(2, "second".into(), 3., 4., false);
        assert_eq!(session.translate(1, "译文".into()), Some(0));
        session.finish_translation(1, None);
        assert_eq!(session.records[0].translation, "译文");
        assert_eq!(session.records[1].original, "second");
        assert_eq!(session.push(1, "duplicate".into(), 0., 1., true), None);
        assert_eq!(session.translate(99, "unknown".into()), None);
    }
    #[test]
    fn export_exposes_terminal_and_unfinished_states_without_losing_partial() {
        let mut session = Session::default();
        for id in 1..=6 {
            session.push(id, format!("source {id}"), 0., 1., id != 6);
        }
        session.translate(1, " \n".into());
        session.finish_translation(1, None);
        assert!(
            matches!(&session.records[0].state, TranslationState::Failed(error) if error.contains("empty translation"))
        );
        session.translate(2, "部分�".into());
        assert_eq!(session.records[1].live_translation(), Some("部分�"));
        assert_eq!(session.records[1].completed_translation(), None);
        session.finish_translation(2, Some("translation endpoint timed out".into()));
        assert_eq!(session.records[1].live_translation(), None);
        assert_eq!(session.records[1].completed_translation(), None);
        assert_eq!(session.translate(2, "迟到的译文".into()), None);
        assert_eq!(session.finish_translation(2, None), None);
        session.finish_translation(3, Some("翻译队列不可用或已满".into()));
        session.translate(4, "完成".into());
        session.finish_translation(4, None);
        assert!(session.records[0].text().contains("[翻译失败："));
        assert!(
            session.records[1]
                .text()
                .contains("部分�\n[翻译失败：translation endpoint timed out]")
        );
        assert!(
            session.records[2]
                .text()
                .contains("[翻译失败：翻译队列不可用或已满]")
        );
        assert!(session.records[3].text().ends_with("\n完成"));
        assert!(session.records[4].text().contains("[翻译未完成]"));
        assert!(session.records[5].text().contains("[翻译未请求]"));
        session.translate(5, "未完片段".into());
        session.settle();
        assert!(session.records[4].text().contains("未完片段\n[翻译已取消]"));
        assert_eq!(session.records[4].live_translation(), None);
        assert_eq!(session.records[4].completed_translation(), None);
        assert_eq!(session.translate(5, "迟到的译文".into()), None);
        assert_eq!(session.records[3].state, TranslationState::Complete);
        assert_eq!(session.records[3].live_translation(), Some("完成"));
        assert_eq!(session.records[3].completed_translation(), Some("完成"));
    }

    #[test]
    fn cancellation_keeps_partial_text_and_completed_records() {
        let mut session = Session::default();
        session.push(1, "first".into(), 0., 1., true);
        session.translate(1, "partial".into());
        session.settle();
        assert_eq!(session.records[0].state, TranslationState::Cancelled);
        assert!(session.text().contains("partial"));
        assert_eq!(
            references("see [01:20] [01:20] [123:05] [00:90]"),
            vec![("01:20".into(), 80.), ("123:05".into(), 7385.)]
        );
    }

    #[test]
    fn retry_and_edit_update_record_state_cleanly() {
        let mut session = Session::default();
        session.push(1, "hello".into(), 0., 1., true);
        session.finish_translation(1, Some("timeout".into()));
        assert!(matches!(
            session.records[0].state,
            TranslationState::Failed(_)
        ));
        assert_eq!(session.retry_translation(1), Some(0));
        assert_eq!(session.records[0].state, TranslationState::Pending);
        assert!(session.records[0].translation.is_empty());
        assert_eq!(session.translate(1, "你好".into()), Some(0));
        assert_eq!(session.finish_translation(1, None), Some(0));
        assert_eq!(session.records[0].state, TranslationState::Complete);

        assert_eq!(
            session.update_text(1, " hello world ".into(), " 你好世界 ".into()),
            Some(0)
        );
        assert_eq!(session.records[0].original, "hello world");
        assert_eq!(session.records[0].translation, "你好世界");
        assert_eq!(session.update_text(1, "   ".into(), "x".into()), None);
    }
}
