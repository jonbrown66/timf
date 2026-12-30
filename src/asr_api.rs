//! OpenAI-compatible audio transcriptions, one WAV upload per segment.

use std::{
    io::Read,
    net::IpAddr,
    ops::ControlFlow,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use reqwest::{
    Url,
    blocking::{Client, multipart},
    header::{ACCEPT, CONTENT_TYPE},
};
use serde::{Deserialize, de::IgnoredAny};

use crate::cloud_audio::{pcm_wav, read_sse_cancellable};

const TRANSCRIPTIONS_PATH: &str = "/audio/transcriptions";
const EVENT_STREAM: &str = "text/event-stream";
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn service_url(base_url: &str) -> Result<Url> {
    let url = Url::parse(base_url.trim()).map_err(|_| anyhow!("invalid ASR base URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "ASR base URL must use HTTP or HTTPS"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.query().is_none(),
        "put ASR credentials in the API key field, not the URL"
    );
    ensure!(
        url.scheme() == "https" || url.host_str().is_some_and(is_local_or_private_host),
        "non-local ASR endpoint must use HTTPS"
    );
    ensure!(
        url.fragment().is_none(),
        "ASR URL must not include a fragment"
    );
    Ok(url)
}

/// Accepts a service root, API prefix, or complete transcription URL.
pub(crate) fn endpoint(base_url: &str) -> Result<Url> {
    let mut url = service_url(base_url)?;
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with(TRANSCRIPTIONS_PATH) {
        path.to_owned()
    } else {
        let prefix = if path.is_empty() { "/v1" } else { path };
        format!("{prefix}{TRANSCRIPTIONS_PATH}")
    };
    url.set_path(&path);
    Ok(url)
}

fn is_local_or_private_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    let host = host.trim_end_matches('.');
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
        Err(_) => false,
    }
}

pub(crate) struct AsrApi {
    client: Client,
    endpoint: Url,
    key: Option<String>,
    model: String,
    language: Option<String>,
    stream: bool,
}

impl AsrApi {
    pub(crate) fn new(
        endpoint: Url,
        key: Option<String>,
        model: String,
        language: Option<String>,
        stream: bool,
    ) -> Result<Self> {
        let endpoint = self::endpoint(endpoint.as_str())?;
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| anyhow!("could not build ASR HTTP client"))?;
        Ok(Self {
            client,
            endpoint,
            key,
            model,
            language,
            stream,
        })
    }

    /// Emits cumulative transcript text as SSE deltas arrive.
    pub(crate) fn transcribe(
        &self,
        samples: &[f32],
        stop: &AtomicBool,
        on_partial: impl FnMut(&str),
    ) -> Result<String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        if stop.load(Ordering::Acquire) {
            bail!("ASR request cancelled");
        }
        let audio = multipart::Part::bytes(pcm_wav(samples))
            .file_name("audio.wav")
            .mime_str("audio/wav")?;
        let mut form = multipart::Form::new()
            .part("file", audio)
            .text("model", self.model.clone());
        if let Some(language) = self.language.as_deref().filter(|s| !s.trim().is_empty()) {
            form = form.text("language", language.to_owned());
        }
        let accept = if self.stream {
            form = form.text("stream", "true");
            "text/event-stream, application/json;q=0.9"
        } else {
            "application/json"
        };
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, accept);
        if let Some(key) = self.key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            request = request.bearer_auth(key);
        }
        // Request URLs and server error bodies can contain credentials or audio data.
        let response = request.multipart(form).send().map_err(|err| {
            if err.is_timeout() {
                anyhow!("ASR endpoint timed out")
            } else if err.is_connect() {
                anyhow!("could not connect to ASR endpoint")
            } else {
                anyhow!("ASR HTTP request failed")
            }
        })?;
        if stop.load(Ordering::Acquire) {
            bail!("ASR request cancelled");
        }
        ensure!(
            response.status().is_success(),
            "ASR returned HTTP {}",
            response.status().as_u16()
        );
        let is_sse = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(EVENT_STREAM));
        if is_sse {
            stream_transcript(response, stop, on_partial)
        } else {
            let mut body = Vec::new();
            response
                .take(MAX_RESPONSE_BYTES + 1)
                .read_to_end(&mut body)
                .map_err(|_| anyhow!("could not read ASR transcription response"))?;
            ensure!(
                body.len() as u64 <= MAX_RESPONSE_BYTES,
                "ASR response exceeded size limit"
            );
            serde_json::from_slice::<Transcription>(&body)
                .map(|result| result.text)
                .map_err(|_| anyhow!("invalid ASR transcription JSON"))
        }
    }
}

#[derive(Deserialize)]
struct Transcription {
    text: String,
}

#[derive(Deserialize)]
struct StreamEvent {
    #[serde(rename = "type")]
    kind: Option<String>,
    delta: Option<String>,
    text: Option<String>,
    error: Option<IgnoredAny>,
}

fn stream_transcript(
    body: impl Read,
    stop: &AtomicBool,
    mut on_partial: impl FnMut(&str),
) -> Result<String> {
    let mut text = String::new();
    let finished = read_sse_cancellable(
        body,
        || stop.load(Ordering::Acquire),
        |event| {
            if event.trim() == "[DONE]" {
                return Ok(ControlFlow::Break(()));
            }
            let event: StreamEvent =
                serde_json::from_str(event).map_err(|_| anyhow!("invalid ASR stream JSON"))?;
            if event.error.is_some() || event.kind.as_deref() == Some("error") {
                bail!("ASR returned a stream error");
            }
            match event.kind.as_deref() {
                Some("transcript.text.delta") => {
                    let delta = event.delta.context("ASR stream delta is missing text")?;
                    if !delta.is_empty() {
                        ensure!(
                            text.len().saturating_add(delta.len()) <= MAX_RESPONSE_BYTES as usize,
                            "ASR stream text exceeded size limit"
                        );
                        text.push_str(&delta);
                        on_partial(&text);
                    }
                }
                Some("transcript.text.done") => {
                    text = event
                        .text
                        .context("ASR stream completion is missing text")?;
                    return Ok(ControlFlow::Break(()));
                }
                _ => {}
            }
            Ok(ControlFlow::Continue(()))
        },
    )?;
    ensure!(finished, "ASR stream ended before completion");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[test]
    fn normalizes_endpoint_and_rejects_insecure_urls() {
        for base in [
            "https://example.com",
            "https://example.com/v1/",
            "https://example.com/v1/audio/transcriptions/",
        ] {
            assert_eq!(
                endpoint(base).unwrap().as_str(),
                "https://example.com/v1/audio/transcriptions"
            );
        }
        assert_eq!(
            endpoint("http://[::1]:8080/audio/transcriptions")
                .unwrap()
                .as_str(),
            "http://[::1]:8080/audio/transcriptions"
        );
        for base in [
            "http://example.com/v1",
            "https://user:secret@example.com",
            "https://example.com?api_key=secret",
        ] {
            assert!(endpoint(base).is_err());
        }
    }

    #[test]
    fn transcribes_multipart_with_json_or_sse() {
        for stream in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = endpoint(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let server = thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut headers = String::new();
                loop {
                    let previous_len = headers.len();
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                    if &headers[previous_len..] == "\r\n" {
                        break;
                    }
                }
                assert!(headers.starts_with("POST /v1/audio/transcriptions HTTP/1.1\r\n"));
                let headers = headers.to_ascii_lowercase();
                assert!(headers.contains("content-type: multipart/form-data; boundary="));
                assert!(headers.contains("authorization: bearer test-key\r\n"));
                let size = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                let body = String::from_utf8_lossy(&body);
                assert!(body.contains("name=\"file\"; filename=\"audio.wav\"\r\n"));
                assert!(body.contains("audio/wav\r\n\r\nRIFF"));
                assert!(body.contains("WAVEfmt "));
                assert!(body.contains("name=\"model\"\r\n\r\nwhisper-test\r\n"));
                let (content_type, reply) = if stream {
                    assert!(body.contains("name=\"language\"\r\n\r\nen\r\n"));
                    assert!(body.contains("name=\"stream\"\r\n\r\ntrue\r\n"));
                    (
                        "text/event-stream; charset=utf-8",
                        concat!(
                            "data: {\"type\":\"transcript.text.delta\",\"delta\":\"hello\"}\n\n",
                            "data: {\"type\":\"transcript.text.delta\",\"delta\":\" world\"}\n\n",
                            "data: {\"type\":\"transcript.text.done\",\"text\":\"Hello world.\"}\n\n",
                        ),
                    )
                } else {
                    assert!(!body.contains("name=\"language\""));
                    assert!(!body.contains("name=\"stream\""));
                    ("application/json", r#"{"text":"Hello world."}"#)
                };
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            });
            let api = AsrApi::new(
                url,
                Some("test-key".to_owned()),
                "whisper-test".to_owned(),
                stream.then(|| "en".to_owned()),
                stream,
            )
            .unwrap();
            let mut partials = Vec::new();
            let stop = AtomicBool::new(false);
            let text = api.transcribe(&[0.0], &stop, |text| partials.push(text.to_owned()));
            assert_eq!(text.unwrap(), "Hello world.");
            server.join().unwrap();
            if stream {
                assert_eq!(partials, ["hello", "hello world"]);
            } else {
                assert!(partials.is_empty());
            }
        }
    }
}
