//! Shared audio encoding and response streaming for cloud ASR.

use std::{
    io::{BufRead, BufReader, Read},
    ops::ControlFlow,
};

use anyhow::{Result, bail, ensure};

pub(crate) const SAMPLE_RATE: u32 = 16_000;
const MAX_SSE_LINE_BYTES: usize = 512 * 1024;
const MAX_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;

#[derive(serde::Deserialize, PartialEq, Eq)]
pub(crate) struct Transcript {
    pub original: String,
    pub translation: Option<String>,
}

/// Reads and dispatches one complete SSE data event at a time.
/// Returns false if the body ends before the handler sees a terminal event.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn read_sse(
    body: impl Read,
    on_data: impl FnMut(&str) -> Result<ControlFlow<()>>,
) -> Result<bool> {
    read_sse_cancellable(body, || false, on_data)
}

/// Reads SSE events with cancellation checks, bounded line/event buffers, and EOF flush.
pub(crate) fn read_sse_cancellable(
    body: impl Read,
    should_stop: impl Fn() -> bool,
    mut on_data: impl FnMut(&str) -> Result<ControlFlow<()>>,
) -> Result<bool> {
    let mut reader = BufReader::new(body);
    let mut data = String::new();
    let mut raw = Vec::new();
    let mut event_error = false;
    let mut index = 0usize;
    loop {
        if should_stop() {
            bail!("请求已取消");
        }
        raw.clear();
        let count = read_bounded_line(&mut reader, &mut raw, MAX_SSE_LINE_BYTES)?;
        if should_stop() {
            bail!("请求已取消");
        }
        let line = std::str::from_utf8(&raw)
            .map_err(|_| anyhow::anyhow!("流式响应包含无效 UTF-8"))?
            .trim_end_matches(['\r', '\n']);
        let line = if index == 0 {
            line.trim_start_matches('\u{feff}')
        } else {
            line
        };
        index += 1;
        if line.is_empty() || count == 0 {
            ensure!(!event_error, "流式响应返回错误事件");
            if let Some(event) = data.strip_suffix('\n') {
                if on_data(event)?.is_break() {
                    return Ok(true);
                }
                data.clear();
            }
            event_error = false;
            if count == 0 {
                return Ok(false);
            }
        } else if line == "data" {
            ensure!(data.len() < MAX_SSE_EVENT_BYTES, "流式事件超出大小限制");
            data.push('\n');
        } else if let Some(value) = line.strip_prefix("data:") {
            let value = value.strip_prefix(' ').unwrap_or(value);
            ensure!(
                data.len().saturating_add(value.len()).saturating_add(1) <= MAX_SSE_EVENT_BYTES,
                "流式事件超出大小限制"
            );
            data.push_str(value);
            data.push('\n');
        } else if let Some(value) = line.strip_prefix("event:") {
            event_error = value.trim() == "error";
        }
    }
}

fn read_bounded_line(reader: &mut impl BufRead, out: &mut Vec<u8>, limit: usize) -> Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            ensure!(
                total.saturating_add(take) <= limit,
                "流式响应单行超出大小限制"
            );
            out.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let len = available.len();
        ensure!(
            total.saturating_add(len) <= limit,
            "流式响应单行超出大小限制"
        );
        out.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

pub(crate) fn emit_partial(
    previous: &mut Option<Transcript>,
    current: Option<Transcript>,
    on_partial: &mut impl FnMut(&str, Option<&str>),
) {
    if let Some(current) = current.filter(|current| previous.as_ref() != Some(current)) {
        on_partial(&current.original, current.translation.as_deref());
        *previous = Some(current);
    }
}

pub(crate) fn language_name(code: &str) -> &str {
    match code {
        "" | "zh" => "Simplified Chinese",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        other => other,
    }
}

pub(crate) fn pcm_wav(samples: &[f32]) -> Vec<u8> {
    let bytes = samples.len() as u32 * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(bytes + 36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&bytes.to_le_bytes());
    for &sample in samples {
        let pcm = (sample * 32_768.0).round() as i16;
        wav.extend_from_slice(&pcm.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, io};

    use super::*;

    #[test]
    fn dispatches_multiline_utf8_event_before_reading_more_body() {
        struct ByteReader<'a> {
            bytes: &'a [u8],
            emitted: &'a Cell<bool>,
        }
        impl Read for ByteReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.bytes.starts_with(b"data: [DONE]") {
                    assert!(self.emitted.get());
                }
                let len = buf.len().min(1);
                self.bytes.read(&mut buf[..len])
            }
        }
        let emitted = Cell::new(false);
        let body = ByteReader {
            bytes: "\u{feff}: comment\r\nevent: message\r\ndata: 한\r\ndata: 글\r\n\r\ndata: [DONE]\n\n".as_bytes(),
            emitted: &emitted,
        };
        assert!(
            read_sse(body, |event| {
                if event == "[DONE]" {
                    return Ok(ControlFlow::Break(()));
                }
                assert_eq!(event, "한\n글");
                emitted.set(true);
                Ok(ControlFlow::Continue(()))
            })
            .unwrap()
        );
    }

    #[test]
    fn flushes_final_event_at_eof_and_honors_cancellation() {
        let mut seen = Vec::new();
        let finished = read_sse_cancellable(
            "data: hello\ndata: [DONE]".as_bytes(),
            || false,
            |event| {
                seen.push(event.to_owned());
                Ok(ControlFlow::Break(()))
            },
        )
        .unwrap();
        assert!(finished);
        assert_eq!(seen, ["hello\n[DONE]"]);

        let cancelled = read_sse_cancellable(
            "data: hello\n\n".as_bytes(),
            || true,
            |_| panic!("should cancel before dispatching"),
        );
        assert!(cancelled.is_err());
    }
}
