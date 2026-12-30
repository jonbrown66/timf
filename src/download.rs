//! Explicit, cancellable, verified file download shared by model managers.
//!
//! Large files are split into small range chunks fetched over many parallel
//! connections: CDNs throttle a single connection hard, while 16 connections
//! measured ~20 MB/s on a route where one delivered ~5 MB/s. Workers pull
//! chunks from a shared queue, so a slow connection only delays the tail by
//! one chunk. A file may offer several mirrors: the fastest one is probed up
//! front, a stalled source is abandoned, and the user can switch sources
//! mid-download. Completed byte ranges live in a sidecar chunk file, so
//! switching never restarts the transfer from zero.

use std::collections::{HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

#[cfg(not(test))]
const SEGMENT_THRESHOLD: u64 = 8 * 1024 * 1024;
// Tests force the segmented path on a small, known file.
#[cfg(test)]
const SEGMENT_THRESHOLD: u64 = 1024;
/// Bytes per range request. Chunks are small so one slow connection can only
/// hold up the tail by a few megabytes instead of a fixed eighth of the file.
#[cfg(not(test))]
const CHUNK_BYTES: u64 = 4 * 1024 * 1024;
#[cfg(test)]
const CHUNK_BYTES: u64 = 256 * 1024;
/// Concurrent range requests. Measured on the same route: 8 connections
/// reached ~12 MB/s, 16 reached ~20 MB/s, 32 added nothing.
#[cfg(not(test))]
const CONNECTIONS: usize = 16;
#[cfg(test)]
const CONNECTIONS: usize = 4;
/// Per-source sample used to rank mirrors before a long transfer starts.
const PROBE_BYTES: u64 = 512 * 1024;
const PROBE_MIN_BYTES: u64 = 64 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// A source that delivers nothing for this long is skipped for the next one.
const STALL_TIMEOUT: Duration = Duration::from_secs(15);

/// One mirror of the same file. Labels stay static so the UI can show them.
#[derive(Clone, Debug)]
pub struct Source {
    pub label: &'static str,
    pub url: String,
}

impl Source {
    pub fn new(label: &'static str, url: impl Into<String>) -> Self {
        Self {
            label,
            url: url.into(),
        }
    }
}

/// Live download state shown in the settings row and the status line.
#[derive(Clone, Copy, Default)]
pub struct DownloadStatus {
    pub received: u64,
    pub total: u64,
    pub speed: u64,
    pub source: Option<&'static str>,
}

impl DownloadStatus {
    pub fn percent(&self) -> u64 {
        self.received.saturating_mul(100) / self.total.max(1)
    }

    /// "测速中" only before the first byte; afterwards a real rate.
    pub fn speed_label(&self) -> String {
        if self.received == 0 {
            "测速中".to_owned()
        } else {
            speed_text(self.speed)
        }
    }
}

pub fn speed_text(bytes_per_second: u64) -> String {
    match bytes_per_second {
        speed if speed >= 1_000_000 => format!("{:.1} MB/s", speed as f64 / 1_000_000.0),
        speed => format!("{:.0} KB/s", (speed as f64 / 1_000.0).max(0.0)),
    }
}

/// Shared handle for one in-flight download: cancel, source switch, live speed.
pub struct DownloadControl {
    labels: Mutex<Vec<&'static str>>,
    cancel: AtomicBool,
    /// 0 = no request; otherwise target source index + 1.
    switch: AtomicUsize,
    current: AtomicUsize,
    speed: AtomicU64,
}

impl Default for DownloadControl {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadControl {
    pub fn new() -> Self {
        Self {
            labels: Mutex::new(Vec::new()),
            cancel: AtomicBool::new(false),
            switch: AtomicUsize::new(0),
            current: AtomicUsize::new(0),
            speed: AtomicU64::new(0),
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn switch_requested(&self) -> bool {
        self.switch.load(Ordering::Acquire) != 0
    }

    fn take_switch(&self) -> Option<usize> {
        match self.switch.swap(0, Ordering::AcqRel) {
            0 => None,
            raw => Some(raw - 1),
        }
    }

    /// Ask the running transfer to continue from the next mirror. Returns its
    /// label, or `None` when there is nothing to switch to. Repeated calls
    /// while a switch is already in flight keep the same target.
    pub fn cycle_source(&self) -> Option<&'static str> {
        let labels = self.labels.lock().unwrap();
        if labels.len() < 2 || self.is_cancelled() {
            return None;
        }
        if let Some(index) = self.pending_switch() {
            return labels.get(index).copied();
        }
        let target = (self.current.load(Ordering::Acquire) + 1) % labels.len();
        let label = labels[target];
        drop(labels);
        self.switch.store(target + 1, Ordering::Release);
        Some(label)
    }

    fn pending_switch(&self) -> Option<usize> {
        match self.switch.load(Ordering::Acquire) {
            0 => None,
            raw => Some(raw - 1),
        }
    }

    pub fn label(&self) -> Option<&'static str> {
        let labels = self.labels.lock().unwrap();
        labels.get(self.current.load(Ordering::Acquire)).copied()
    }

    pub fn speed(&self) -> u64 {
        self.speed.load(Ordering::Acquire)
    }

    pub fn status(&self, received: u64, total: u64) -> DownloadStatus {
        DownloadStatus {
            received,
            total,
            speed: self.speed(),
            source: self.label(),
        }
    }

    fn reset(&self, sources: &[Source]) {
        *self.labels.lock().unwrap() = sources.iter().map(|source| source.label).collect();
        self.current.store(0, Ordering::Release);
        self.switch.store(0, Ordering::Release);
        self.speed.store(0, Ordering::Release);
    }
}

// Each transfer owns its sidecars through cancellation, including the final
// checkpoint after all range workers have joined. Use the .part path because
// different destination extensions can map to the same sidecars.
static ACTIVE_PARTS: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

struct TargetWriter(PathBuf);

impl TargetWriter {
    fn acquire(destination: &Path) -> Result<Self> {
        let part = part_path(destination);
        let parent = part
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = part.file_name().context("无效的模型文件路径")?;
        let mut key = parent
            .canonicalize()
            .context("无法解析模型目录")?
            .join(name);
        if cfg!(windows) {
            key.as_mut_os_str().make_ascii_lowercase();
        }
        if !ACTIVE_PARTS.lock().unwrap().insert(key.clone()) {
            bail!("同一目标仍有下载任务，请等待其退出后重试");
        }
        Ok(Self(key))
    }
}

impl Drop for TargetWriter {
    fn drop(&mut self) {
        ACTIVE_PARTS.lock().unwrap().remove(&self.0);
    }
}

/// Download `expected` bytes into `destination`, trying mirrors in the order
/// that measures fastest first and switching when one fails or stalls.
pub fn fetch<F>(
    client: &Client,
    sources: &[Source],
    destination: &Path,
    expected: u64,
    sha256: &str,
    control: &Arc<DownloadControl>,
    mut progress: F,
) -> Result<()>
where
    F: FnMut(u64) + Send,
{
    if control.is_cancelled() {
        bail!("下载已取消");
    }
    if sources.is_empty() {
        bail!("没有可用的下载源");
    }
    let _writer = TargetWriter::acquire(destination)?;
    control.reset(sources);
    let valid = valid_file(destination, expected, sha256);
    if control.is_cancelled() {
        bail!("下载已取消");
    }
    if valid {
        remove_partial_files(destination);
        progress(expected);
        return Ok(());
    }
    if destination.exists() {
        let _ = std::fs::remove_file(destination);
    }
    ensure_disk_space(destination, expected)?;

    let mut order: Vec<usize> = if expected >= SEGMENT_THRESHOLD && sources.len() > 1 {
        probe(client, sources, expected, control)
    } else {
        (0..sources.len()).collect()
    };
    if order.is_empty() {
        order = (0..sources.len()).collect();
    }

    let mut last_error: Option<anyhow::Error> = None;
    let mut retried = vec![false; sources.len()];
    while let Some(index) = order.first().copied() {
        if control.is_cancelled() {
            bail!("下载已取消");
        }
        // A switch requested while probing or between attempts is honored first.
        if let Some(target) = control.take_switch()
            && target < sources.len()
            && target != index
        {
            order.retain(|candidate| *candidate != target);
            order.insert(0, target);
            continue;
        }
        match attempt_source(
            client,
            sources,
            index,
            destination,
            expected,
            sha256,
            control,
            &mut progress,
        ) {
            Ok(()) => return Ok(()),
            Err(AttemptError::Cancelled) => bail!("下载已取消"),
            Err(AttemptError::Switch(target)) => {
                order.retain(|candidate| *candidate != target);
                order.insert(0, target);
            }
            Err(AttemptError::Corrupt(error)) => {
                tracing::warn!("download source {}: {error:#}", sources[index].label);
                last_error = Some(error);
                order.remove(0);
            }
            Err(AttemptError::Failed(error)) => {
                tracing::warn!("download source {} failed: {error:#}", sources[index].label);
                last_error = Some(error);
                // A stall or reset is normally transient and progress is on
                // disk, so retrying the same mirror beats dropping to a much
                // slower one. A corrupt file is never retried.
                if retried[index] {
                    order.remove(0);
                } else {
                    retried[index] = true;
                    std::thread::sleep(Duration::from_millis(800));
                }
            }
        }
    }
    match last_error {
        Some(error) => Err(error.context("所有下载源均失败，已完成部分会保留，可稍后继续")),
        None => bail!("下载失败"),
    }
}

enum AttemptError {
    Cancelled,
    Switch(usize),
    /// The bytes did not verify; another mirror may hold the right file.
    Corrupt(anyhow::Error),
    Failed(anyhow::Error),
}

#[allow(clippy::too_many_arguments)]
fn attempt_source<F>(
    client: &Client,
    sources: &[Source],
    index: usize,
    destination: &Path,
    expected: u64,
    sha256: &str,
    control: &Arc<DownloadControl>,
    progress: &mut F,
) -> std::result::Result<(), AttemptError>
where
    F: FnMut(u64) + Send,
{
    let source = &sources[index];
    control.current.store(index, Ordering::Release);
    control.speed.store(0, Ordering::Release);
    let part = part_path(destination);
    let segmented = expected >= SEGMENT_THRESHOLD && range_supported(client, &source.url);
    if control.is_cancelled() {
        return Err(AttemptError::Cancelled);
    }
    if let Some(target) = control.take_switch()
        && target < sources.len()
        && target != index
    {
        return Err(AttemptError::Switch(target));
    }
    let outcome = if segmented {
        fetch_parallel(client, &source.url, &part, expected, control, progress)
    } else {
        fetch_single(client, &source.url, &part, expected, control, progress)
    };
    if control.is_cancelled() {
        return Err(AttemptError::Cancelled);
    }
    if let Err(error) = outcome {
        if let Some(target) = control.take_switch()
            && target < sources.len()
        {
            return Err(AttemptError::Switch(target));
        }
        return Err(AttemptError::Failed(error));
    }
    let valid = valid_file(&part, expected, sha256);
    if control.is_cancelled() {
        return Err(AttemptError::Cancelled);
    }
    if !valid {
        remove_partial_files(destination);
        return Err(AttemptError::Corrupt(anyhow::anyhow!(
            "模型文件校验失败，请重试"
        )));
    }
    std::fs::rename(&part, destination)
        .context("move model file into place")
        .map_err(AttemptError::Failed)?;
    let _ = std::fs::remove_file(state_path(destination));
    Ok(())
}

/// Measure each mirror with one small range request and rank them by measured
/// throughput. Failures score zero and keep their original relative order.
fn probe(
    client: &Client,
    sources: &[Source],
    expected: u64,
    control: &Arc<DownloadControl>,
) -> Vec<usize> {
    let speeds: Vec<u64> = std::thread::scope(|scope| {
        let handles: Vec<_> = sources
            .iter()
            .map(|source| {
                let client = client.clone();
                let control = Arc::clone(control);
                let url = source.url.clone();
                scope.spawn(move || measure_source(&client, &url, expected, &control))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(0))
            .collect()
    });
    let mut order: Vec<usize> = (0..sources.len()).collect();
    order.sort_by(|left, right| speeds[*right].cmp(&speeds[*left]));
    tracing::debug!(
        "download source probe: {:?}",
        order
            .iter()
            .map(|index| (sources[*index].label, speeds[*index]))
            .collect::<Vec<_>>()
    );
    order
}

fn measure_source(client: &Client, url: &str, expected: u64, control: &DownloadControl) -> u64 {
    if control.is_cancelled() {
        return 0;
    }
    let want = PROBE_BYTES.min(expected);
    if want == 0 {
        return 0;
    }
    let started = Instant::now();
    let Ok(mut response) = client
        .get(url)
        .header("Range", format!("bytes=0-{}", want - 1))
        .timeout(PROBE_TIMEOUT)
        .send()
    else {
        return 0;
    };
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return 0;
    }
    let mut buffer = vec![0u8; 32 * 1024];
    let mut received = 0u64;
    loop {
        if control.is_cancelled() || started.elapsed() >= PROBE_TIMEOUT {
            break;
        }
        match response.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                received += count as u64;
                if received >= want {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    if received < PROBE_MIN_BYTES.min(want) {
        return 0;
    }
    (received as f64 / started.elapsed().as_secs_f64().max(0.001)) as u64
}

fn range_supported(client: &Client, url: &str) -> bool {
    client
        .get(url)
        .header("Range", "bytes=0-0")
        .send()
        .map(|response| response.status() == StatusCode::PARTIAL_CONTENT)
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
struct Segment {
    start: u64,
    end: u64,
    /// Next byte that still has to be fetched.
    next: u64,
}

struct Tracker<F> {
    callback: F,
    last_emit: Instant,
    last_sample: Instant,
    sample_bytes: u64,
}

struct DownloadCtx<F> {
    segments: Mutex<Vec<Segment>>,
    /// Chunk indices that still need work, claimed by whichever worker is free.
    queue: Mutex<VecDeque<usize>>,
    state_path: PathBuf,
    write_lock: Mutex<()>,
    received: AtomicU64,
    expected: u64,
    stalled: AtomicBool,
    /// Set when a worker gives up for good; the rest stop early.
    aborted: AtomicBool,
    /// The error that stopped the whole transfer, kept for the final report.
    fatal: Mutex<Option<anyhow::Error>>,
    finished: AtomicBool,
    control: Arc<DownloadControl>,
    tracker: Mutex<Tracker<F>>,
}

fn fetch_parallel<F>(
    client: &Client,
    url: &str,
    part: &Path,
    expected: u64,
    control: &Arc<DownloadControl>,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(u64) + Send,
{
    let state_path = state_path_from_part(part);
    let segments = prepare_segments(part, &state_path, expected);
    let resumed: u64 = segments
        .iter()
        .map(|segment| segment.next - segment.start)
        .sum();
    if !part.exists() {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(part)
            .context("create partial model file")?;
        file.set_len(expected).context("reserve model file")?;
        drop(file);
    }

    let queue: VecDeque<usize> = segments
        .iter()
        .enumerate()
        .filter(|(_, segment)| segment.next <= segment.end)
        .map(|(index, _)| index)
        .collect();
    let worker_count = queue.len().min(CONNECTIONS);
    let now = Instant::now();
    let ctx = DownloadCtx {
        segments: Mutex::new(segments),
        queue: Mutex::new(queue),
        state_path,
        write_lock: Mutex::new(()),
        received: AtomicU64::new(resumed),
        expected,
        stalled: AtomicBool::new(false),
        aborted: AtomicBool::new(false),
        fatal: Mutex::new(None),
        finished: AtomicBool::new(false),
        control: Arc::clone(control),
        tracker: Mutex::new(Tracker {
            callback: progress,
            last_emit: now,
            last_sample: now,
            sample_bytes: resumed,
        }),
    };
    emit_progress(&ctx, true);

    if resumed == expected {
        ctx.finished.store(true, Ordering::Release);
        return Ok(());
    }

    let mut first_error: Option<anyhow::Error> = None;
    std::thread::scope(|scope| {
        let ctx = &ctx;
        let watchdog = scope.spawn(move || watch(ctx));
        let mut handles = Vec::new();
        for _ in 0..worker_count {
            let client = client.clone();
            let url = url.to_owned();
            let part = part.to_path_buf();
            handles.push(scope.spawn(move || work(ctx, &client, &url, &part)));
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
                Err(_) => {
                    if first_error.is_none() {
                        first_error = Some(anyhow::anyhow!("下载线程异常退出"));
                    }
                }
            }
        }
        ctx.finished.store(true, Ordering::Release);
        let _ = watchdog.join();
    });
    persist(&ctx);

    if let Some(error) = ctx.fatal.lock().unwrap().take() {
        return Err(error);
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    let missing = ctx
        .segments
        .lock()
        .unwrap()
        .iter()
        .any(|segment| segment.next <= segment.end);
    if missing {
        bail!("模型下载分段不完整");
    }
    Ok(())
}

/// Pull chunks until the queue is empty. A failed chunk gets one immediate
/// retry from its persisted offset, which covers transient socket resets and
/// stalls without dropping to the next (possibly much slower) mirror.
fn work<F>(ctx: &DownloadCtx<F>, client: &Client, url: &str, part: &Path) -> Result<()>
where
    F: FnMut(u64),
{
    loop {
        if stop_requested(ctx) {
            bail!("下载已取消");
        }
        let Some(index) = ctx.queue.lock().unwrap().pop_front() else {
            return Ok(());
        };
        let mut attempt = 0u8;
        loop {
            match download_chunk(ctx, client, url, part, index) {
                Ok(()) => break,
                Err(error) => {
                    if stop_requested(ctx) {
                        return Err(error);
                    }
                    attempt += 1;
                    if attempt >= 2 {
                        let mut fatal = ctx.fatal.lock().unwrap();
                        if fatal.is_none() {
                            *fatal = Some(error);
                        }
                        ctx.aborted.store(true, Ordering::Release);
                        return Err(anyhow::anyhow!("下载源不可用"));
                    }
                    tracing::warn!("download chunk failed, retrying: {error:#}");
                    std::thread::sleep(Duration::from_millis(600));
                }
            }
        }
    }
}

fn stop_requested<F>(ctx: &DownloadCtx<F>) -> bool {
    ctx.control.is_cancelled()
        || ctx.control.switch_requested()
        || ctx.stalled.load(Ordering::Acquire)
        || ctx.aborted.load(Ordering::Acquire)
}

fn download_chunk<F>(
    ctx: &DownloadCtx<F>,
    client: &Client,
    url: &str,
    part: &Path,
    index: usize,
) -> Result<()>
where
    F: FnMut(u64),
{
    let (end, mut next) = {
        let segments = ctx.segments.lock().unwrap();
        let Some(segment) = segments.get(index) else {
            return Ok(());
        };
        (segment.end, segment.next)
    };
    if next > end {
        return Ok(());
    }
    let mut response = client
        .get(url)
        .header("Range", format!("bytes={next}-{end}"))
        .send()
        .context("模型下载请求失败")?
        .error_for_status()
        .context("模型下载服务器返回错误")?;
    if stop_requested(ctx) {
        bail!("下载已取消");
    }
    if response.status() != StatusCode::PARTIAL_CONTENT {
        bail!("下载服务器不支持分段请求");
    }
    let mut file = OpenOptions::new()
        .write(true)
        .open(part)
        .context("open partial model file")?;
    file.seek(SeekFrom::Start(next))
        .context("seek partial model file")?;

    let mut buffer = vec![0u8; 64 * 1024];
    let mut last_persist = Instant::now();
    loop {
        if stop_requested(ctx) {
            bail!("下载已取消");
        }
        let count = response.read(&mut buffer).context("读取模型下载数据失败")?;
        if stop_requested(ctx) {
            bail!("下载已取消");
        }
        if count == 0 {
            break;
        }
        if next + count as u64 > end + 1 {
            bail!("模型下载分段越界");
        }
        file.write_all(&buffer[..count])
            .context("写入模型文件失败")?;
        next += count as u64;
        ctx.received.fetch_add(count as u64, Ordering::AcqRel);
        if let Some(segment) = ctx.segments.lock().unwrap().get_mut(index) {
            segment.next = next;
        }
        if last_persist.elapsed() >= Duration::from_millis(500) {
            last_persist = Instant::now();
            persist(ctx);
        }
        emit_progress(ctx, false);
    }
    if next != end + 1 {
        bail!("模型下载分段不完整");
    }
    file.sync_all().context("flush model file")?;
    persist(ctx);
    Ok(())
}

fn watch<F>(ctx: &DownloadCtx<F>) {
    let mut last = ctx.received.load(Ordering::Acquire);
    let mut quiet_since = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(2));
        if ctx.finished.load(Ordering::Acquire) {
            return;
        }
        if ctx.control.is_cancelled() || ctx.control.switch_requested() {
            return;
        }
        let current = ctx.received.load(Ordering::Acquire);
        if current != last {
            last = current;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= STALL_TIMEOUT {
            tracing::warn!("download source stalled, trying the next one");
            ctx.stalled.store(true, Ordering::Release);
            return;
        }
    }
}

fn emit_progress<F>(ctx: &DownloadCtx<F>, force: bool)
where
    F: FnMut(u64),
{
    let total = ctx.received.load(Ordering::Acquire);
    let mut tracker = ctx.tracker.lock().unwrap();
    let now = Instant::now();
    if now.duration_since(tracker.last_sample) >= Duration::from_millis(400) {
        let elapsed = now
            .duration_since(tracker.last_sample)
            .as_secs_f64()
            .max(0.001);
        let delta = total.saturating_sub(tracker.sample_bytes);
        ctx.control
            .speed
            .store((delta as f64 / elapsed) as u64, Ordering::Release);
        tracker.sample_bytes = total;
        tracker.last_sample = now;
    }
    if force
        || total == ctx.expected
        || now.duration_since(tracker.last_emit) >= Duration::from_millis(100)
    {
        tracker.last_emit = now;
        (tracker.callback)(total);
    }
}

fn persist<F>(ctx: &DownloadCtx<F>) {
    let _guard = ctx.write_lock.lock().unwrap();
    let text: String = {
        let segments = ctx.segments.lock().unwrap();
        segments
            .iter()
            .map(|segment| format!("{} {} {}\n", segment.start, segment.end, segment.next))
            .collect()
    };
    let _ = std::fs::write(&ctx.state_path, text);
}

/// Resume plan from the sidecar file. A matching plan is used as-is; a plan
/// written by the earlier fixed-segment layout keeps every chunk it completed
/// and re-fetches the rest. Anything unreadable restarts the file cleanly.
fn prepare_segments(part: &Path, state_path: &Path, expected: u64) -> Vec<Segment> {
    let bounds = chunk_bounds(expected);
    let fresh = || {
        bounds
            .iter()
            .map(|&(start, end)| Segment {
                start,
                end,
                next: start,
            })
            .collect::<Vec<_>>()
    };
    let reset = || {
        let _ = std::fs::remove_file(part);
        let _ = std::fs::remove_file(state_path);
    };
    let usable = part
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() == expected);
    if !usable {
        reset();
        return fresh();
    }
    let Ok(text) = std::fs::read_to_string(state_path) else {
        return fresh();
    };
    let Some(saved) = parse_state(&text) else {
        reset();
        return fresh();
    };
    let matches = saved.len() == bounds.len()
        && saved.iter().zip(&bounds).all(|(segment, &(start, end))| {
            segment.start == start
                && segment.end == end
                && segment.next >= start
                && segment.next <= end + 1
        });
    if matches {
        return saved;
    }
    // Migration: only ranges the old plan had fully finished are trusted.
    bounds
        .iter()
        .map(|&(start, end)| {
            let complete = saved
                .iter()
                .any(|segment| segment.start <= start && segment.end >= end && segment.next > end);
            Segment {
                start,
                end,
                next: if complete { end + 1 } else { start },
            }
        })
        .collect()
}

fn chunk_bounds(expected: u64) -> Vec<(u64, u64)> {
    if expected == 0 {
        return Vec::new();
    }
    let count = expected.div_ceil(CHUNK_BYTES);
    (0..count)
        .map(|index| {
            let start = index * CHUNK_BYTES;
            (start, (start + CHUNK_BYTES - 1).min(expected - 1))
        })
        .collect()
}

fn parse_state(text: &str) -> Option<Vec<Segment>> {
    text.lines()
        .map(|line| {
            let mut fields = line.split_whitespace();
            let start = fields.next()?.parse().ok()?;
            let end = fields.next()?.parse().ok()?;
            let next = fields.next()?.parse().ok()?;
            if fields.next().is_some() {
                return None;
            }
            Some(Segment { start, end, next })
        })
        .collect()
}

fn fetch_single<F>(
    client: &Client,
    url: &str,
    part: &Path,
    expected: u64,
    control: &Arc<DownloadControl>,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(u64),
{
    let mut response = client
        .get(url)
        .send()
        .context("模型下载请求失败")?
        .error_for_status()
        .context("模型下载服务器返回错误")?;
    if control.is_cancelled() || control.switch_requested() {
        bail!("下载已取消");
    }
    if let Some(len) = response.content_length()
        && len != expected
    {
        bail!("模型文件声明大小与预期不符，已中止下载");
    }
    let mut file = File::create(part).context("create partial model file")?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut received = 0u64;
    let started = Instant::now();

    loop {
        if control.is_cancelled() || control.switch_requested() {
            drop(file);
            bail!("下载已取消");
        }
        let count = response.read(&mut buffer).context("读取模型下载数据失败")?;
        if control.is_cancelled() || control.switch_requested() {
            bail!("下载已取消");
        }
        if count == 0 {
            break;
        }
        let next_received = received.saturating_add(count as u64);
        if next_received > expected {
            drop(file);
            let _ = std::fs::remove_file(part);
            bail!("模型文件超出预期大小，已中止下载");
        }
        file.write_all(&buffer[..count])
            .context("写入模型文件失败")?;
        received = next_received;
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        control
            .speed
            .store((received as f64 / elapsed) as u64, Ordering::Release);
        progress(received);
    }
    file.sync_all().context("flush model file")?;
    drop(file);

    if received != expected {
        let _ = std::fs::remove_file(part);
        bail!("模型文件大小不符，请重试");
    }
    Ok(())
}

fn part_path(destination: &Path) -> PathBuf {
    destination.with_extension("part")
}

fn state_path(destination: &Path) -> PathBuf {
    state_path_from_part(&part_path(destination))
}

fn state_path_from_part(part: &Path) -> PathBuf {
    part.with_extension("state")
}

fn remove_partial_files(destination: &Path) {
    let _ = std::fs::remove_file(part_path(destination));
    let _ = std::fs::remove_file(state_path(destination));
}

fn valid_file(path: &Path, expected: u64, sha256: &str) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() != expected {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => hasher.update(&buffer[..count]),
            Err(_) => return false,
        }
    }
    format!("{:x}", hasher.finalize()) == sha256
}

/// Fail fast before downloading large models when the target volume lacks space.
/// Adds a small safety margin (32 MiB) for temp/state files and atomic rename.
fn ensure_disk_space(destination: &Path, expected: u64) -> Result<()> {
    let required = expected.saturating_add(32 * 1024 * 1024);
    let Some(free) = available_disk_bytes(destination) else {
        return Ok(());
    };
    if free < required {
        bail!(
            "磁盘空间不足：需要约 {:.1} MB，当前可用 {:.1} MB",
            required as f64 / (1024.0 * 1024.0),
            free as f64 / (1024.0 * 1024.0)
        );
    }
    Ok(())
}

#[cfg(windows)]
fn available_disk_bytes(destination: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt as _;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_bytes_available: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }
    let dir = destination.parent().filter(|p| !p.as_os_str().is_empty())?;
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated and out pointers are valid stack locals.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) } != 0 {
        Some(available)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn available_disk_bytes(_destination: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::AtomicU64;

    fn sha256_hex(data: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data);
        format!("{:x}", hasher.finalize())
    }

    /// Minimal range-capable HTTP server; counts the bytes it actually serves.
    fn serve(data: Arc<Vec<u8>>) -> (String, Arc<AtomicU64>, std::thread::JoinHandle<()>) {
        serve_with(data, Duration::ZERO, Duration::ZERO)
    }

    /// `base` delays the response once, `chunk` slows the body evenly so a
    /// transfer takes long enough to switch sources in the middle.
    fn serve_with(
        data: Arc<Vec<u8>>,
        base: Duration,
        chunk: Duration,
    ) -> (String, Arc<AtomicU64>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let served = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&served);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let data = Arc::clone(&data);
                let counter = Arc::clone(&counter);
                std::thread::spawn(move || {
                    let _ = answer(&mut stream, &data, &counter, base, chunk);
                });
            }
        });
        (format!("http://{address}/model.bin"), served, handle)
    }

    fn answer(
        stream: &mut TcpStream,
        data: &[u8],
        served: &AtomicU64,
        base: Duration,
        chunk: Duration,
    ) -> std::io::Result<()> {
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = stream.read(&mut buffer)?;
            if count == 0 {
                return Ok(());
            }
            request.extend_from_slice(&buffer[..count]);
            if request.len() > 16 * 1024 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&request).to_string();
        let range = text
            .lines()
            .find_map(|line| line.strip_prefix("Range: bytes=").map(str::to_owned))
            .or_else(|| {
                text.lines()
                    .find_map(|line| line.strip_prefix("range: bytes=").map(str::to_owned))
            });
        let Some(range) = range else {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                data.len()
            )?;
            send_body(stream, data, served, base, chunk)?;
            return Ok(());
        };
        let (start, end) = range.split_once('-').unwrap_or(("0", ""));
        let start: u64 = start.trim().parse().unwrap_or(0);
        let end: u64 = if end.trim().is_empty() {
            data.len() as u64 - 1
        } else {
            end.trim().parse().unwrap_or(data.len() as u64 - 1)
        };
        let end = end.min(data.len() as u64 - 1);
        let body = &data[start as usize..=end as usize];
        write!(
            stream,
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len(),
            body.len()
        )?;
        send_body(stream, body, served, base, chunk)?;
        Ok(())
    }

    fn send_body(
        stream: &mut TcpStream,
        body: &[u8],
        served: &AtomicU64,
        base: Duration,
        chunk: Duration,
    ) -> std::io::Result<()> {
        if !base.is_zero() {
            std::thread::sleep(base);
        }
        if chunk.is_zero() {
            stream.write_all(body)?;
            served.fetch_add(body.len() as u64, Ordering::AcqRel);
            return Ok(());
        }
        for slice in body.chunks(64 * 1024) {
            stream.write_all(slice)?;
            served.fetch_add(slice.len() as u64, Ordering::AcqRel);
            std::thread::sleep(chunk);
        }
        Ok(())
    }

    fn test_data(size: usize) -> Arc<Vec<u8>> {
        let mut state = 0x9E37_79B9u32;
        let data = (0..size)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        Arc::new(data)
    }

    fn client() -> Client {
        Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("timf-test/0.1")
            .build()
            .unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("timf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cancelled_fetch_keeps_target_until_it_returns() {
        let dir = scratch("target-writer");
        let destination = dir.join("model.bin");
        let alias = dir.join(".").join(if cfg!(windows) {
            "MODEL.BIN"
        } else {
            "model.bin"
        });
        let data = b"already verified model";
        std::fs::write(&destination, data).unwrap();
        let expected = data.len() as u64;
        let sha = sha256_hex(data);
        let client = client();
        // Both successful calls reuse the local file. No HTTP request is made.
        let sources = [Source::new("unused", "")];
        let first = Arc::new(DownloadControl::new());
        let retry = Arc::new(DownloadControl::new());

        fetch(
            &client,
            &sources,
            &destination,
            expected,
            &sha,
            &first,
            |_| {
                first.cancel();
                let error =
                    fetch(&client, &sources, &alias, expected, &sha, &retry, |_| {}).unwrap_err();
                assert!(error.to_string().contains("同一目标仍有下载任务"));
            },
        )
        .unwrap();
        fetch(&client, &sources, &alias, expected, &sha, &retry, |_| {}).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fastest_source_is_tried_first() {
        let data = test_data(2 * 1024 * 1024);
        let (slow_url, _, _slow_server) = serve_with(
            Arc::clone(&data),
            Duration::from_millis(400),
            Duration::ZERO,
        );
        let (fast_url, _, _fast_server) = serve(Arc::clone(&data));
        let sources = vec![Source::new("slow", slow_url), Source::new("fast", fast_url)];
        let control = Arc::new(DownloadControl::new());
        let order = probe(&client(), &sources, data.len() as u64, &control);
        assert_eq!(order, vec![1, 0], "the faster mirror is ranked first");
    }

    #[test]
    fn download_resumes_after_cancel() {
        let data = test_data(4 * 1024 * 1024);
        let sha = sha256_hex(&data);
        let dir = scratch("resume");
        let destination = dir.join("model.bin");
        // Slow first mirror so the cancel lands mid-transfer.
        let (slow_url, _, _slow_server) =
            serve_with(Arc::clone(&data), Duration::ZERO, Duration::from_millis(20));

        let control = Arc::new(DownloadControl::new());
        let cancel_flag = Arc::clone(&control);
        let mut cancelled = false;
        let first = fetch(
            &client(),
            &[Source::new("slow", slow_url)],
            &destination,
            data.len() as u64,
            &sha,
            &control,
            |received| {
                if !cancelled && received > 512 * 1024 {
                    cancelled = true;
                    cancel_flag.cancel();
                }
            },
        );
        assert!(first.is_err(), "first attempt should stop early");
        let part = part_path(&destination);
        assert!(part.exists(), "partial bytes are kept for a later resume");

        let (fast_url, fast_served, _fast_server) = serve(Arc::clone(&data));
        let control = Arc::new(DownloadControl::new());
        fetch(
            &client(),
            &[Source::new("fast", fast_url)],
            &destination,
            data.len() as u64,
            &sha,
            &control,
            |_| {},
        )
        .unwrap();
        assert!(valid_file(&destination, data.len() as u64, &sha));
        assert!(!part.exists());
        assert!(!state_path(&destination).exists());
        assert!(
            fast_served.load(Ordering::Acquire) < data.len() as u64,
            "the resumed transfer skips bytes already on disk"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_source_keeps_progress() {
        let data = test_data(4 * 1024 * 1024);
        // Both mirrors trickle at the same rate, so probing keeps their order.
        let (first_url, first_served, _first_server) =
            serve_with(Arc::clone(&data), Duration::ZERO, Duration::from_millis(20));
        let (second_url, second_served, _second_server) =
            serve_with(Arc::clone(&data), Duration::ZERO, Duration::from_millis(20));
        let sha = sha256_hex(&data);
        let dir = scratch("switch");
        let destination = dir.join("model.bin");
        let sources = vec![
            Source::new("first", first_url),
            Source::new("second", second_url),
        ];

        let control = Arc::new(DownloadControl::new());
        let switch_flag = Arc::clone(&control);
        let mut switched_to = None;
        fetch(
            &client(),
            &sources,
            &destination,
            data.len() as u64,
            &sha,
            &control,
            |received| {
                if switched_to.is_none() && received > 0 && received < data.len() as u64 {
                    switched_to = switch_flag.cycle_source();
                }
            },
        )
        .unwrap();

        assert!(valid_file(&destination, data.len() as u64, &sha));
        assert_eq!(
            control.label(),
            switched_to,
            "the transfer continued from the requested mirror"
        );
        assert!(
            second_served.load(Ordering::Acquire) > 0,
            "second mirror was used"
        );
        assert!(
            first_served.load(Ordering::Acquire) + second_served.load(Ordering::Acquire)
                < data.len() as u64 * 2,
            "bytes were not downloaded twice"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_segment_state_keeps_finished_chunks() {
        let data = test_data(4 * 1024 * 1024);
        let dir = scratch("migrate");
        let part = part_path(&dir.join("model.bin"));
        let state = state_path_from_part(&part);
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part)
            .unwrap();
        file.set_len(data.len() as u64).unwrap();
        drop(file);
        // The earlier layout: eight equal segments, the first one half done.
        let segment = data.len() as u64 / 8;
        let mut lines = String::new();
        for index in 0..8u64 {
            let start = index * segment;
            let end = if index == 7 {
                data.len() as u64 - 1
            } else {
                start + segment - 1
            };
            let next = if index == 0 {
                start + segment / 2
            } else {
                end + 1
            };
            lines.push_str(&format!("{start} {end} {next}\n"));
        }
        std::fs::write(&state, lines).unwrap();

        let segments = prepare_segments(&part, &state, data.len() as u64);
        assert_eq!(segments.len(), chunk_bounds(data.len() as u64).len());
        let kept: u64 = segments
            .iter()
            .map(|segment| segment.next - segment.start)
            .sum();
        assert_eq!(
            kept,
            data.len() as u64 - CHUNK_BYTES,
            "only the unfinished half of the first old segment is fetched again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires network access"]
    fn modelscope_parallel_download_assembles_and_verifies() {
        let url = "https://modelscope.cn/api/v1/models/pfnet/plamo-3-translate-0.8b-GGUF/repo?Revision=master&FilePath=README.md";
        let expected = 45_558u64;
        let sha = "bed9e42001f64cef73b8c5c236d9eaf73eae3eddfdfa694e8cce99bf285420bb";
        let dir = scratch("ms-download");
        let destination = dir.join("README.md");
        let control = Arc::new(DownloadControl::new());
        let mut total = 0u64;
        fetch(
            &client(),
            &[Source::new("ModelScope", url)],
            &destination,
            expected,
            sha,
            &control,
            |received| total = received,
        )
        .unwrap();
        assert_eq!(total, expected);
        assert!(valid_file(&destination, expected, sha));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires network access"]
    fn parallel_download_assembles_and_verifies() {
        let url = "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17/resolve/2365baeacb507f821a0c8120fcee3d484dba7a07/tokens.txt";
        let expected = 315_894u64;
        let sha = "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc";
        let dir = scratch("hf-download");
        let destination = dir.join("tokens.txt");
        let control = Arc::new(DownloadControl::new());
        let mut total = 0u64;
        fetch(
            &client(),
            &[Source::new("Hugging Face", url)],
            &destination,
            expected,
            sha,
            &control,
            |received| total = received,
        )
        .unwrap();
        assert_eq!(total, expected);
        assert!(valid_file(&destination, expected, sha));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
