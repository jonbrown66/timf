//! WASAPI system/microphone capture -> timestamped 16 kHz mono packets.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};

use anyhow::{Context as _, Result};
use sherpa_onnx::LinearResampler;
use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WasapiError, initialize_mta};

const TARGET_SAMPLE_RATE: u32 = 16_000;
const CAPTURE_BUFFER_HNS: i64 = 1_000_000; // 100 ms

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioSource {
    #[default]
    System,
    Microphone,
}

impl AudioSource {
    pub fn label(&self) -> &str {
        match self {
            Self::System => "系统音频",
            Self::Microphone => "麦克风",
        }
    }

    fn direction(self) -> Direction {
        match self {
            Self::System => Direction::Render,
            Self::Microphone => Direction::Capture,
        }
    }
}

/// Device/source selection is applied when the next session starts.
#[derive(Clone, Debug)]
pub struct CaptureSpec {
    pub source: AudioSource,
    pub device_id: Option<String>,
}

/// Active devices as (stable WASAPI endpoint id, friendly display name).
pub fn devices(source: AudioSource) -> Result<Vec<(String, String)>> {
    // Keep COM initialization and all COM objects on one dedicated thread.
    std::thread::spawn(move || {
        let _ = initialize_mta();
        let enumerator = DeviceEnumerator::new()?;
        let collection = enumerator.get_device_collection(&source.direction())?;
        let mut devices = Vec::new();
        for index in 0..collection.get_nbr_devices()? {
            let device = collection.get_device_at_index(index)?;
            devices.push((device.get_id()?, device.get_friendlyname()?));
        }
        Ok(devices)
    })
    .join()
    .map_err(|_| anyhow::anyhow!("device enumeration thread panicked"))?
}

// WASAPI packet timestamps use QPC converted to 100 ns. Query directly rather
// than enabling an unrelated windows crate feature in Cargo.toml.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

fn qpc_hns() -> Option<u64> {
    let (mut counter, mut frequency) = (0i64, 0i64);
    // SAFETY: both out-pointers reference initialized stack locals.
    unsafe {
        if QueryPerformanceCounter(&mut counter) == 0
            || QueryPerformanceFrequency(&mut frequency) == 0
            || frequency <= 0
        {
            return None;
        }
    }
    Some((counter as u128 * 10_000_000 / frequency as u128) as u64)
}

/// One capture epoch. A generation changes on every pause/resume request,
/// including transitions too fast for a capture thread to observe individually.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CaptureGate {
    pub paused: bool,
    pub generation: u64,
    boundary: Option<Instant>,
}

impl CaptureGate {
    pub fn accepts(self, generation: u64, captured_at: Instant) -> bool {
        !self.paused
            && generation == self.generation
            && self.boundary.is_none_or(|boundary| captured_at >= boundary)
    }
}

#[derive(Default)]
struct CaptureControlState {
    gate: CaptureGate,
    changes: VecDeque<CaptureGate>,
    levels: [Option<(Instant, f32)>; 2],
    closed: bool,
}

/// Capture reads the current gate; VAD consumes every transition in order.
/// The shared lock makes updating the gate and recording its command atomic.
#[derive(Default)]
pub(crate) struct CaptureControl {
    state: Mutex<CaptureControlState>,
}

impl CaptureControl {
    pub fn set_paused(&self, paused: bool) {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.gate.paused == paused {
            return;
        }
        state.levels = [None; 2];
        state.gate = CaptureGate {
            paused,
            generation: state.gate.generation + 1,
            boundary: Some(Instant::now()),
        };
        let gate = state.gate;
        state.changes.push_back(gate);
    }

    pub fn input_level(&self) -> f32 {
        self.state
            .lock()
            .unwrap()
            .levels
            .iter()
            .flatten()
            .filter(|(at, _)| at.elapsed() < Duration::from_millis(180))
            .map(|(_, level)| *level)
            .fold(0.0, f32::max)
    }

    pub fn snapshot(&self) -> CaptureGate {
        self.state.lock().unwrap().gate
    }

    pub fn take_changes(&self) -> (VecDeque<CaptureGate>, CaptureGate) {
        let mut state = self.state.lock().unwrap();
        (std::mem::take(&mut state.changes), state.gate)
    }

    /// Finish/stop reject subsequent requests without reopening capture.
    pub fn close(&self) {
        self.state.lock().unwrap().closed = true;
    }
}

pub enum AudioMessage {
    Ready(AudioSource),
    Samples {
        source: AudioSource,
        samples: Vec<f32>,
        captured_at: Instant,
        discontinuity: bool,
        generation: u64,
    },
    Error(AudioSource, String),
}

pub struct CaptureHandle {
    stop: Arc<AtomicBool>,
}

impl CaptureHandle {
    pub(crate) fn start(
        spec: CaptureSpec,
        tx: SyncSender<AudioMessage>,
        session_stop: Arc<AtomicBool>,
        control: Arc<CaptureControl>,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        std::thread::Builder::new()
            .name(format!("timf-audio-{:?}", spec.source))
            .spawn(move || {
                if let Err(err) = capture_loop(&spec, &tx, &thread_stop, &session_stop, &control) {
                    tracing::error!("audio capture stopped: {err:#}");
                    // A full queue must not prevent cancellation or hide a capture error.
                    let mut message =
                        AudioMessage::Error(spec.source, format!("音频采集中断：{err}"));
                    while !thread_stop.load(Ordering::Acquire)
                        && !session_stop.load(Ordering::Acquire)
                    {
                        match tx.try_send(message) {
                            Ok(()) | Err(TrySendError::Disconnected(_)) => break,
                            Err(TrySendError::Full(pending)) => message = pending,
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            })
            .context("spawn audio capture thread")?;

        Ok(Self { stop })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_loop(
    spec: &CaptureSpec,
    tx: &SyncSender<AudioMessage>,
    stop: &AtomicBool,
    session_stop: &AtomicBool,
    control: &CaptureControl,
) -> Result<()> {
    if stop.load(Ordering::Acquire) || session_stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = initialize_mta();

    let enumerator = DeviceEnumerator::new().context("create device enumerator")?;
    let device = match &spec.device_id {
        Some(id) => enumerator
            .get_device(id)
            .context("get selected audio device")?,
        None => enumerator
            .get_default_device(&spec.source.direction())
            .context("get default audio device")?,
    };
    anyhow::ensure!(
        device.get_direction() == spec.source.direction(),
        "selected device has the wrong direction"
    );
    let mut client = device.get_iaudioclient().context("get audio client")?;
    let format = client.get_mixformat().context("get mix format")?;
    let sample_rate = format.get_samplespersec();
    let channels = format.get_nchannels() as usize;
    let bits = format.get_bitspersample() as usize;
    let block_align = format.get_blockalign() as usize;
    let sample_type = format.get_subformat().context("get sample subformat")?;

    tracing::info!(
        sample_rate,
        channels,
        bits,
        ?sample_type,
        "loopback capture format"
    );

    client
        .initialize_client(
            &format,
            &Direction::Capture,
            &StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: CAPTURE_BUFFER_HNS,
            },
        )
        .context("initialize loopback client")?;

    let event = client
        .set_get_eventhandle()
        .context("create event handle")?;
    let capture = client
        .get_audiocaptureclient()
        .context("get capture client")?;

    let resampler = if sample_rate != TARGET_SAMPLE_RATE {
        Some(
            LinearResampler::create(sample_rate as i32, TARGET_SAMPLE_RATE as i32)
                .context("create resampler")?,
        )
    } else {
        None
    };

    client.start_stream().context("start loopback stream")?;
    tracing::info!("loopback capture started");

    let max_frames = (sample_rate as usize / 10).max(1024);
    let mut raw = vec![0u8; max_frames * block_align];

    let clock_instant = Instant::now();
    let clock_qpc = qpc_hns();
    let mut expected_end: Option<Instant> = None;
    let mut generation = 0;
    let mut dropped = false;
    let result = (|| -> Result<()> {
        tx.send(AudioMessage::Ready(spec.source))
            .context("notify capture ready")?;
        while !stop.load(Ordering::Acquire) && !session_stop.load(Ordering::Acquire) {
            match event.wait_for_event(200) {
                Ok(()) => {}
                Err(WasapiError::EventTimeout) => continue,
                Err(err) => return Err(err).context("wait for capture event"),
            }

            while !stop.load(Ordering::Acquire) && !session_stop.load(Ordering::Acquire) {
                let frames = match capture.get_next_packet_size() {
                    Ok(Some(frames)) => frames as usize,
                    Ok(None) => 0,
                    Err(err) => return Err(err).context("get packet size"),
                };
                if frames == 0 {
                    break;
                }

                raw.resize((frames * block_align).max(raw.len()), 0);
                let bytes = frames * block_align;
                let (frames_read, info) = capture
                    .read_from_device(&mut raw[..bytes])
                    .context("read capture buffer")?;
                if frames_read == 0 {
                    break;
                }

                let duration = Duration::from_secs_f64(frames_read as f64 / sample_rate as f64);
                let captured_at = match clock_qpc
                    .filter(|_| !info.flags.timestamp_error && info.timestamp != 0)
                {
                    Some(anchor) if info.timestamp >= anchor => {
                        clock_instant
                            + Duration::from_nanos((info.timestamp - anchor).saturating_mul(100))
                    }
                    Some(anchor) => clock_instant
                        .checked_sub(Duration::from_nanos(
                            (anchor - info.timestamp).saturating_mul(100),
                        ))
                        .unwrap_or(clock_instant),
                    None => Instant::now()
                        .checked_sub(duration)
                        .unwrap_or_else(Instant::now),
                };
                let gap = expected_end.map_or(Duration::ZERO, |end| {
                    captured_at.saturating_duration_since(end)
                });
                expected_end = Some(captured_at + duration);
                let gate = control.snapshot();
                let changed = generation != gate.generation;
                generation = gate.generation;
                // Keep reading WASAPI while paused so its device buffer cannot
                // replay paused speech. Drop entire packets crossing resume.
                if !gate.accepts(generation, captured_at) {
                    dropped = true;
                    continue;
                }
                let packet_gap = gap > Duration::from_millis(20);
                let padding = loopback_padding(spec.source, gap);
                let discontinuity = info.flags.data_discontinuity
                    || dropped
                    || changed
                    || (packet_gap && padding == 0);
                if (discontinuity || packet_gap)
                    && let Some(resampler) = &resampler
                {
                    resampler.reset();
                }

                let frame_bytes = frames_read as usize * block_align;
                let mono = if info.flags.silent {
                    vec![0.0f32; frames_read as usize]
                } else {
                    to_mono(&raw[..frame_bytes], channels, bits, sample_type)
                };

                let samples = match &resampler {
                    Some(resampler) => resampler.resample(&mono, false),
                    None => mono,
                };

                if !samples.is_empty() {
                    let rms =
                        (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
                    {
                        let mut state = control.state.lock().unwrap();
                        if state.gate.accepts(generation, captured_at) {
                            state.levels[spec.source as usize] = Some((Instant::now(), rms));
                        }
                    }
                    let (samples, captured_at) = if !discontinuity && padding > 0 {
                        let mut padded = vec![0.0; padding];
                        padded.extend(samples);
                        (padded, captured_at - gap)
                    } else {
                        (samples, captured_at)
                    };
                    match tx.try_send(AudioMessage::Samples {
                        source: spec.source,
                        samples,
                        captured_at,
                        discontinuity,
                        generation,
                    }) {
                        Ok(()) => dropped = false,
                        // Prefer current audio over blocking capture behind slow ASR.
                        Err(TrySendError::Full(_)) => {
                            dropped = true;
                            tracing::debug!("audio queue full; dropping packet")
                        }
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
            }
        }

        Ok(())
    })();
    // Stop the stream on normal exit, receiver disconnect, and capture errors.
    let _ = client.stop_stream();
    tracing::info!("loopback capture stopped");
    result
}

// Loopback can stop supplying packets during silence. Preserve short gaps on
// the VAD clock while bounding the amount of silence allocated per packet.
fn loopback_padding(source: AudioSource, gap: Duration) -> usize {
    if source == AudioSource::System
        && gap > Duration::from_millis(20)
        && gap <= Duration::from_millis(200)
    {
        (gap.as_secs_f64() * f64::from(TARGET_SAMPLE_RATE)).round() as usize
    } else {
        0
    }
}

#[test]
fn short_loopback_gaps_preserve_elapsed_samples() {
    for (ms, samples) in [(20, 0), (21, 336), (100, 1600), (200, 3200), (201, 0)] {
        let gap = Duration::from_millis(ms);
        assert_eq!(loopback_padding(AudioSource::System, gap), samples);
        assert_eq!(loopback_padding(AudioSource::Microphone, gap), 0);
    }
}

fn to_mono(bytes: &[u8], channels: usize, bits: usize, sample_type: SampleType) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }

    let samples: Vec<f32> = match (sample_type, bits) {
        (SampleType::Float, 32) => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&chunk| f32::from_le_bytes(chunk))
            .collect(),
        (SampleType::Int, 16) => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| i16::from_le_bytes(chunk) as f32 / 32768.0)
            .collect(),
        (SampleType::Int, 32) => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&chunk| i32::from_le_bytes(chunk) as f32 / 2_147_483_648.0)
            .collect(),
        _ => return Vec::new(),
    };

    samples
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect()
}
