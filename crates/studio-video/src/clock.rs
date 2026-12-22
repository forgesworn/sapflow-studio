//! Durable, private, bounded audio clock discontinuity log for macOS master
//! capture. Capture callbacks update integer state and push fixed-size events
//! over a bounded non-blocking channel so logging never blocks capture or
//! threatens WAV recording.
use std::{
    fs::File,
    io::Write,
    path::Path,
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const FILE_NAME: &str = "Clock-check.jsonl";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SAMPLE_RATE: u32 = 48_000;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const CHANNELS: u16 = 2;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const MAX_OPENING_PAD_FRAMES: i64 = 12_000;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const INVALID_PTS: i64 = i64::MIN;
pub(crate) const DEFAULT_QUEUE_CAPACITY: usize = 64;
const DEFAULT_FINALISE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(all(test, target_os = "macos"))]
pub(crate) enum SinkFault {
    StallBeforeDrain(mpsc::Receiver<()>),
    StallBeforeFinish(mpsc::Receiver<()>),
    FailAfterRecords(usize),
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) struct SinkConfig {
    pub capacity: usize,
    pub fault: Option<SinkFault>,
}

#[cfg(all(test, target_os = "macos"))]
impl Default for SinkConfig {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_QUEUE_CAPACITY,
            fault: None,
        }
    }
}

#[derive(Default)]
struct WriterHooks {
    #[cfg(all(test, target_os = "macos"))]
    fault: Option<SinkFault>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClockEvent {
    OpeningPad {
        wav_frame: u64,
        observed_pts: i64,
        pad_frames: u64,
        block_frames: u64,
    },
    Discontinuity {
        wav_frame: u64,
        expected_pts: i128,
        observed_pts: i64,
        delta_frames: i128,
        block_frames: u64,
    },
    InvalidPts {
        wav_frame: u64,
        expected_pts: i128,
        block_frames: u64,
    },
    PtsResumed {
        wav_frame: u64,
        invalid_start_wav_frame: u64,
        invalid_buffers: u64,
        invalid_frames: u64,
        expected_pts: i128,
        observed_pts: i64,
        delta_frames: i128,
        block_frames: u64,
    },
}

/// An observation of callback latency, independent of timestamp continuity.
/// A clock reset can affect this estimate without any delayed delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Delivery {
    buffers: u64,
    total_us: u128,
    max_us: u64,
    over_250ms: u64,
}

impl Delivery {
    fn observe(&mut self, age_us: u64) {
        self.buffers = self.buffers.saturating_add(1);
        self.total_us = self.total_us.saturating_add(u128::from(age_us));
        self.max_us = self.max_us.max(age_us);
        self.over_250ms = self.over_250ms.saturating_add(u64::from(age_us > 250_000));
    }

    fn fields(self) -> String {
        let Self {
            buffers,
            total_us,
            max_us,
            over_250ms,
        } = self;
        if buffers == 0 {
            return r#""microphone_delivery_buffers":0"#.into();
        }
        let mean_us = total_us / u128::from(buffers);
        format!(
            r#""microphone_delivery_buffers":{buffers},"mean_first_sample_age_us":{mean_us},"max_first_sample_age_us":{max_us},"over_250ms_buffers":{over_250ms}"#
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClockSummary {
    delivery: Delivery,
    clean_close: bool,
    check_timing: bool,
    total_frames: u64,
    actual_frames: u64,
    opening_pad_frames: u64,
    buffers: u64,
    discontinuities: u64,
    gap_events: u64,
    overlap_events: u64,
    gap_frames: u64,
    overlap_frames: u64,
    max_abs_delta_frames: u64,
    invalid_pts_runs: u64,
    invalid_pts_buffers: u64,
    invalid_pts_frames: u64,
    pts_resumptions: u64,
    ended_with_invalid_pts: bool,
}

struct SinkShared {
    summary: OnceLock<ClockSummary>,
    events_dropped: AtomicU64,
    failed: AtomicBool,
    overflowed: AtomicBool,
    late: AtomicBool,
    finished: Mutex<bool>,
    done_signal: Condvar,
}

impl SinkShared {
    fn new(failed: bool) -> Arc<Self> {
        Arc::new(Self {
            summary: OnceLock::new(),
            events_dropped: AtomicU64::new(0),
            failed: AtomicBool::new(failed),
            overflowed: AtomicBool::new(false),
            late: AtomicBool::new(false),
            finished: Mutex::new(failed),
            done_signal: Condvar::new(),
        })
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Release);
    }

    fn mark_overflow(&self) {
        self.events_dropped.fetch_add(1, Ordering::Release);
        self.overflowed.store(true, Ordering::Release);
    }

    fn mark_finished(&self) {
        let mut done = self.finished.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.done_signal.notify_all();
    }

    fn is_closing(&self) -> bool {
        self.summary.get().is_some()
    }

    fn is_degraded(&self) -> bool {
        self.failed.load(Ordering::Acquire)
            || self.overflowed.load(Ordering::Acquire)
            || self.late.load(Ordering::Acquire)
    }

    fn wait_until(&self, deadline: Instant) -> bool {
        let mut done = self.finished.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if *done {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, result) = self
                .done_signal
                .wait_timeout(done, remaining)
                .unwrap_or_else(|e| e.into_inner());
            done = guard;
            if result.timed_out() && !*done {
                return false;
            }
        }
    }
}

struct FinishGuard {
    shared: Arc<SinkShared>,
    completed: bool,
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.shared.fail();
        }
        self.shared.mark_finished();
    }
}

struct SinkSender {
    tx: Option<mpsc::SyncSender<ClockEvent>>,
    shared: Arc<SinkShared>,
}

impl SinkSender {
    fn open(
        dir: &Path,
        capacity: usize,
        sample_rate: u32,
        channels: u16,
        scope: &str,
        hooks: WriterHooks,
    ) -> (Self, Arc<SinkShared>) {
        let bound = capacity.max(1);
        let path = dir.join(FILE_NAME);
        let Ok(mut file) = crate::create_file(&path) else {
            return Self::failed();
        };
        let header = format_header(bound, sample_rate, channels, scope);
        if file.write_all(header.as_bytes()).is_err() || file.sync_all().is_err() {
            return Self::failed();
        }
        let (tx, rx) = mpsc::sync_channel::<ClockEvent>(bound);
        let shared = SinkShared::new(false);
        let worker_shared = shared.clone();
        let spawned = thread::Builder::new()
            .name("Studio clock".into())
            .spawn(move || writer_loop(file, rx, worker_shared, hooks));
        if spawned.is_err() {
            return Self::failed();
        }
        (
            Self {
                tx: Some(tx),
                shared: shared.clone(),
            },
            shared,
        )
    }

    fn failed() -> (Self, Arc<SinkShared>) {
        let shared = SinkShared::new(true);
        (
            Self {
                tx: None,
                shared: shared.clone(),
            },
            shared,
        )
    }

    fn send(&mut self, event: ClockEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        match tx.try_send(event) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.shared.mark_overflow();
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.shared.fail();
                self.tx = None;
            }
        }
    }

    fn close(&mut self, summary: ClockSummary) {
        let _ = self.shared.summary.set(summary);
        // Dropping the sender closes the channel immediately even when full.
        self.tx = None;
    }
}

fn writer_loop(
    mut file: File,
    rx: mpsc::Receiver<ClockEvent>,
    shared: Arc<SinkShared>,
    hooks: WriterHooks,
) {
    #[cfg(not(all(test, target_os = "macos")))]
    let _ = hooks;

    let mut guard = FinishGuard {
        shared: shared.clone(),
        completed: false,
    };

    #[cfg(all(test, target_os = "macos"))]
    if let Some(SinkFault::StallBeforeDrain(gate)) = &hooks.fault {
        let _ = gate.recv();
    }

    let mut events_logged: u64 = 0;
    #[cfg(all(test, target_os = "macos"))]
    let mut records_attempted: usize = 0;

    for event in rx {
        #[cfg(all(test, target_os = "macos"))]
        if let Some(SinkFault::FailAfterRecords(limit)) = &hooks.fault
            && records_attempted >= *limit
        {
            return;
        }
        #[cfg(all(test, target_os = "macos"))]
        {
            records_attempted += 1;
        }
        let line = format_event(&event);
        if file.write_all(line.as_bytes()).is_err() || file.sync_data().is_err() {
            return;
        }
        events_logged = events_logged.saturating_add(1);
    }

    #[cfg(all(test, target_os = "macos"))]
    if let Some(SinkFault::StallBeforeFinish(gate)) = &hooks.fault {
        let _ = gate.recv();
    }

    #[cfg(all(test, target_os = "macos"))]
    if let Some(SinkFault::FailAfterRecords(limit)) = &hooks.fault
        && records_attempted >= *limit
    {
        return;
    }

    let Some(summary) = shared.summary.get() else {
        return;
    };
    let events_dropped = shared.events_dropped.load(Ordering::Acquire);
    let finish = format_finish(summary, events_logged, events_dropped);
    if file.write_all(finish.as_bytes()).is_err() || file.sync_all().is_err() {
        return;
    }
    guard.completed = true;
}

fn format_header(queue_capacity: usize, sample_rate: u32, channels: u16, scope: &str) -> String {
    format!(
        "{{\"version\":1,\"kind\":\"header\",\"scope\":\"{scope}\",\"sample_rate\":{sample_rate},\"channels\":{channels},\"max_opening_pad_frames\":{MAX_OPENING_PAD_FRAMES},\"queue_capacity\":{queue_capacity}}}\n"
    )
}

fn format_event(event: &ClockEvent) -> String {
    match *event {
        ClockEvent::OpeningPad {
            wav_frame,
            observed_pts,
            pad_frames,
            block_frames,
        } => format!(
            "{{\"kind\":\"opening_pad\",\"wav_frame\":{wav_frame},\"observed_pts\":{observed_pts},\"pad_frames\":{pad_frames},\"block_frames\":{block_frames}}}\n"
        ),
        ClockEvent::Discontinuity {
            wav_frame,
            expected_pts,
            observed_pts,
            delta_frames,
            block_frames,
        } => format!(
            "{{\"kind\":\"discontinuity\",\"wav_frame\":{wav_frame},\"expected_pts\":{expected_pts},\"observed_pts\":{observed_pts},\"delta_frames\":{delta_frames},\"block_frames\":{block_frames}}}\n"
        ),
        ClockEvent::InvalidPts {
            wav_frame,
            expected_pts,
            block_frames,
        } => format!(
            "{{\"kind\":\"invalid_pts\",\"wav_frame\":{wav_frame},\"expected_pts\":{expected_pts},\"block_frames\":{block_frames}}}\n"
        ),
        ClockEvent::PtsResumed {
            wav_frame,
            invalid_start_wav_frame,
            invalid_buffers,
            invalid_frames,
            expected_pts,
            observed_pts,
            delta_frames,
            block_frames,
        } => format!(
            "{{\"kind\":\"pts_resumed\",\"wav_frame\":{wav_frame},\"invalid_start_wav_frame\":{invalid_start_wav_frame},\"invalid_buffers\":{invalid_buffers},\"invalid_frames\":{invalid_frames},\"expected_pts\":{expected_pts},\"observed_pts\":{observed_pts},\"delta_frames\":{delta_frames},\"block_frames\":{block_frames}}}\n"
        ),
    }
}

fn format_finish(summary: &ClockSummary, events_logged: u64, events_dropped: u64) -> String {
    let ClockSummary {
        delivery,
        clean_close,
        check_timing: summary_check_timing,
        total_frames,
        actual_frames,
        opening_pad_frames,
        buffers,
        discontinuities,
        gap_events,
        overlap_events,
        gap_frames,
        overlap_frames,
        max_abs_delta_frames,
        invalid_pts_runs,
        invalid_pts_buffers,
        invalid_pts_frames,
        pts_resumptions,
        ended_with_invalid_pts,
    } = *summary;
    let delivery = delivery.fields();
    let overflowed = events_dropped > 0;
    let check_timing = summary_check_timing || overflowed;
    let quality = if !clean_close {
        "interrupted"
    } else if total_frames == 0 {
        "empty"
    } else if check_timing {
        "check_timing"
    } else {
        "clean"
    };
    format!(
        "{{\"kind\":\"finish\",\"quality\":\"{quality}\",\"clean_close\":{clean_close},\"check_timing\":{check_timing},\"total_frames\":{total_frames},\"actual_frames\":{actual_frames},\"opening_pad_frames\":{opening_pad_frames},\"buffers\":{buffers},\"discontinuities\":{discontinuities},\"gap_events\":{gap_events},\"overlap_events\":{overlap_events},\"gap_frames\":{gap_frames},\"overlap_frames\":{overlap_frames},\"max_abs_delta_frames\":{max_abs_delta_frames},\"invalid_pts_runs\":{invalid_pts_runs},\"invalid_pts_buffers\":{invalid_pts_buffers},\"invalid_pts_frames\":{invalid_pts_frames},\"pts_resumptions\":{pts_resumptions},\"ended_with_invalid_pts\":{ended_with_invalid_pts},\"events_logged\":{events_logged},\"events_dropped\":{events_dropped},\"overflowed\":{overflowed},{delivery}}}\n"
    )
}

/// Read-side handle owned by `Master` to wait (bounded) for report finalisation
/// after WAV completion without ever blocking WAV close.
pub(crate) struct ClockObserver {
    timing_flagged: Arc<AtomicBool>,
    sinks: Vec<Arc<SinkShared>>,
    wait_timeout: Duration,
    deadline: OnceLock<Instant>,
}

impl ClockObserver {
    fn is_closing(&self) -> bool {
        self.sinks.iter().all(|s| s.is_closing())
    }

    // WAV and clock workers close concurrently. Grant the clock its own
    // bounded wait from the first poll or blocking check after WAV close.
    fn deadline(&self) -> Instant {
        *self
            .deadline
            .get_or_init(|| Instant::now() + self.wait_timeout)
    }

    // The UI never waits on a drive. Each report keeps its own timeout
    // verdict. A late sidecar cannot make its healthy peer look damaged.
    pub fn pending(&self) -> bool {
        if !self.is_closing() {
            return false;
        }
        for sink in &self.sinks {
            if !*sink.finished.lock().unwrap_or_else(|e| e.into_inner()) {
                if Instant::now() < self.deadline() {
                    return true;
                }
                sink.late.store(true, Ordering::Release);
            }
        }
        false
    }

    fn wait_all(&self) {
        let deadline = self.deadline();
        for sink in &self.sinks {
            if !sink.wait_until(deadline) {
                sink.late.store(true, Ordering::Release);
            }
        }
    }

    /// Only wait on a failed capture if the clock worker was asked to close.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn wait_if_closing(&self) {
        if self.is_closing() {
            self.wait_all();
        }
    }

    /// A capture-clock fault affects both copies. Storage faults affect
    /// only the report on the corresponding volume.
    fn check(&self, index: usize) -> bool {
        self.sinks
            .get(index)
            .is_some_and(|sink| self.timing_flagged.load(Ordering::Acquire) || sink.is_degraded())
    }

    pub fn wait_and_check(&self) -> bool {
        self.wait_all();
        self.check(0)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub fn await_backup_for_test(&self) {
        assert!(self.sinks[1].wait_until(Instant::now() + Duration::from_secs(2)));
    }

    pub fn backup_warning(&self) -> bool {
        self.check(1)
    }
}

/// Write-side clock state owned exclusively by the serial capture queue.
pub(crate) struct ClockTracker {
    staged_delivery_us: Option<u64>,
    delivery: Delivery,
    timing_flagged: Arc<AtomicBool>,
    sinks: Vec<SinkSender>,
    wav_frames: u64,
    actual_frames: u64,
    opening_pad_frames: u64,
    buffers: u64,
    expected_pts: i128,
    discontinuities: u64,
    gap_events: u64,
    overlap_events: u64,
    gap_frames: u64,
    overlap_frames: u64,
    max_abs_delta_frames: u64,
    invalid_pts_runs: u64,
    invalid_pts_buffers: u64,
    invalid_pts_frames: u64,
    pts_resumptions: u64,
    in_invalid_run: bool,
    invalid_run_start_wav_frame: u64,
    invalid_run_buffers: u64,
    invalid_run_frames: u64,
    check_timing: bool,
    finished: bool,
}

impl ClockTracker {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn start(dir: &Path, backup: Option<&Path>) -> (ClockObserver, Self) {
        Self::start_with_format(dir, backup, SAMPLE_RATE, CHANNELS, "mac-master-pcm-clock")
    }

    pub fn start_with_format(
        dir: &Path,
        backup: Option<&Path>,
        sample_rate: u32,
        channels: u16,
        scope: &str,
    ) -> (ClockObserver, Self) {
        let mut senders = Vec::with_capacity(if backup.is_some() { 2 } else { 1 });
        let mut shared = Vec::with_capacity(senders.capacity());
        let (primary_tx, primary_shared) = SinkSender::open(
            dir,
            DEFAULT_QUEUE_CAPACITY,
            sample_rate,
            channels,
            scope,
            WriterHooks::default(),
        );
        senders.push(primary_tx);
        shared.push(primary_shared);
        if let Some(backup_dir) = backup {
            let (backup_tx, backup_shared) = SinkSender::open(
                backup_dir,
                DEFAULT_QUEUE_CAPACITY,
                sample_rate,
                channels,
                scope,
                WriterHooks::default(),
            );
            senders.push(backup_tx);
            shared.push(backup_shared);
        }
        Self::from_parts(senders, shared, DEFAULT_FINALISE_TIMEOUT)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub fn start_with_config(
        dir: &Path,
        backup: Option<&Path>,
        primary_cfg: SinkConfig,
        backup_cfg: SinkConfig,
        wait_timeout: Duration,
    ) -> (ClockObserver, Self) {
        let mut senders = Vec::with_capacity(if backup.is_some() { 2 } else { 1 });
        let mut shared = Vec::with_capacity(senders.capacity());
        let (primary_tx, primary_shared) = SinkSender::open(
            dir,
            primary_cfg.capacity,
            SAMPLE_RATE,
            CHANNELS,
            "mac-master-pcm-clock",
            WriterHooks {
                fault: primary_cfg.fault,
            },
        );
        senders.push(primary_tx);
        shared.push(primary_shared);
        if let Some(backup_dir) = backup {
            let (backup_tx, backup_shared) = SinkSender::open(
                backup_dir,
                backup_cfg.capacity,
                SAMPLE_RATE,
                CHANNELS,
                "mac-master-pcm-clock",
                WriterHooks {
                    fault: backup_cfg.fault,
                },
            );
            senders.push(backup_tx);
            shared.push(backup_shared);
        }
        Self::from_parts(senders, shared, wait_timeout)
    }

    fn from_parts(
        sinks: Vec<SinkSender>,
        shared: Vec<Arc<SinkShared>>,
        wait_timeout: Duration,
    ) -> (ClockObserver, Self) {
        let timing_flagged = Arc::new(AtomicBool::new(false));
        let observer = ClockObserver {
            timing_flagged: timing_flagged.clone(),
            sinks: shared,
            wait_timeout,
            deadline: OnceLock::new(),
        };
        let tracker = Self {
            staged_delivery_us: None,
            delivery: Delivery::default(),
            timing_flagged,
            sinks,
            wav_frames: 0,
            actual_frames: 0,
            opening_pad_frames: 0,
            buffers: 0,
            expected_pts: 0,
            discontinuities: 0,
            gap_events: 0,
            overlap_events: 0,
            gap_frames: 0,
            overlap_frames: 0,
            max_abs_delta_frames: 0,
            invalid_pts_runs: 0,
            invalid_pts_buffers: 0,
            invalid_pts_frames: 0,
            pts_resumptions: 0,
            in_invalid_run: false,
            invalid_run_start_wav_frame: 0,
            invalid_run_buffers: 0,
            invalid_run_frames: 0,
            check_timing: false,
            finished: false,
        };
        (observer, tracker)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn opening_pad(&self, pts: i64) -> usize {
        if self.buffers == 0 && (1..=MAX_OPENING_PAD_FRAMES).contains(&pts) {
            pts as usize
        } else {
            0
        }
    }

    fn flag_timing(&mut self) {
        self.check_timing = true;
        self.timing_flagged.store(true, Ordering::Release);
    }

    fn emit(&mut self, event: ClockEvent) {
        for sink in &mut self.sinks {
            sink.send(event);
        }
    }

    fn record_delta(&mut self, delta: i128) {
        debug_assert_ne!(delta, 0);
        self.flag_timing();
        self.discontinuities = self.discontinuities.saturating_add(1);
        let magnitude = u64::try_from(delta.unsigned_abs()).unwrap_or(u64::MAX);
        if delta > 0 {
            self.gap_events = self.gap_events.saturating_add(1);
            self.gap_frames = self.gap_frames.saturating_add(magnitude);
        } else {
            self.overlap_events = self.overlap_events.saturating_add(1);
            self.overlap_frames = self.overlap_frames.saturating_add(magnitude);
        }
        if magnitude > self.max_abs_delta_frames {
            self.max_abs_delta_frames = magnitude;
        }
    }

    /// One serial mixer call precedes each PCM handoff. Ignore synthetic
    /// or unavailable timestamps and blocks rejected by both WAV writers.
    pub fn stage_delivery(&mut self, age_us: i64) {
        self.staged_delivery_us = u64::try_from(age_us).ok();
    }

    /// Record a finite PCM block that has already been accepted into the WAV
    /// queue. Never blocks capture and never fails WAV delivery.
    pub fn observe_accepted(&mut self, pts: i64, pad: usize, block_frames: usize) {
        if let Some(age) = self.staged_delivery_us.take() {
            self.delivery.observe(age);
        }
        let wav_frame = self.wav_frames;
        let is_first = self.buffers == 0;
        let pad_frames = pad as u64;
        let block = block_frames as u64;

        self.buffers = self.buffers.saturating_add(1);
        self.opening_pad_frames = self.opening_pad_frames.saturating_add(pad_frames);
        self.actual_frames = self.actual_frames.saturating_add(block);
        self.wav_frames = self
            .wav_frames
            .saturating_add(pad_frames)
            .saturating_add(block);

        if pts == INVALID_PTS {
            self.flag_timing();
            self.invalid_pts_buffers = self.invalid_pts_buffers.saturating_add(1);
            self.invalid_pts_frames = self.invalid_pts_frames.saturating_add(block);
            if !self.in_invalid_run {
                self.in_invalid_run = true;
                self.invalid_pts_runs = self.invalid_pts_runs.saturating_add(1);
                self.invalid_run_start_wav_frame = wav_frame;
                self.invalid_run_buffers = 1;
                self.invalid_run_frames = block;
                self.emit(ClockEvent::InvalidPts {
                    wav_frame,
                    expected_pts: self.expected_pts,
                    block_frames: block,
                });
            } else {
                self.invalid_run_buffers = self.invalid_run_buffers.saturating_add(1);
                self.invalid_run_frames = self.invalid_run_frames.saturating_add(block);
            }
            self.expected_pts = self.expected_pts.saturating_add(i128::from(block));
            return;
        }

        let observed = i128::from(pts);
        if self.in_invalid_run {
            let expected = self.expected_pts;
            let delta = observed.saturating_sub(expected);
            let invalid_start_wav_frame = self.invalid_run_start_wav_frame;
            let invalid_buffers = self.invalid_run_buffers;
            let invalid_frames = self.invalid_run_frames;
            self.in_invalid_run = false;
            self.invalid_run_buffers = 0;
            self.invalid_run_frames = 0;
            self.pts_resumptions = self.pts_resumptions.saturating_add(1);
            if delta != 0 {
                self.record_delta(delta);
            }
            self.emit(ClockEvent::PtsResumed {
                wav_frame,
                invalid_start_wav_frame,
                invalid_buffers,
                invalid_frames,
                expected_pts: expected,
                observed_pts: pts,
                delta_frames: delta,
                block_frames: block,
            });
            self.expected_pts = observed.saturating_add(i128::from(block));
            return;
        }

        if is_first && pad > 0 {
            debug_assert_eq!(pad as i64, pts);
            self.emit(ClockEvent::OpeningPad {
                wav_frame: 0,
                observed_pts: pts,
                pad_frames,
                block_frames: block,
            });
            self.expected_pts = observed.saturating_add(i128::from(block));
            return;
        }

        let expected = self.expected_pts;
        let delta = observed.saturating_sub(expected);
        if delta != 0 {
            self.record_delta(delta);
            self.emit(ClockEvent::Discontinuity {
                wav_frame,
                expected_pts: expected,
                observed_pts: pts,
                delta_frames: delta,
                block_frames: block,
            });
        }
        self.expected_pts = observed.saturating_add(i128::from(block));
    }

    fn summary(&self, clean_close: bool) -> ClockSummary {
        ClockSummary {
            delivery: self.delivery,
            clean_close,
            check_timing: self.check_timing,
            total_frames: self.wav_frames,
            actual_frames: self.actual_frames,
            opening_pad_frames: self.opening_pad_frames,
            buffers: self.buffers,
            discontinuities: self.discontinuities,
            gap_events: self.gap_events,
            overlap_events: self.overlap_events,
            gap_frames: self.gap_frames,
            overlap_frames: self.overlap_frames,
            max_abs_delta_frames: self.max_abs_delta_frames,
            invalid_pts_runs: self.invalid_pts_runs,
            invalid_pts_buffers: self.invalid_pts_buffers,
            invalid_pts_frames: self.invalid_pts_frames,
            pts_resumptions: self.pts_resumptions,
            ended_with_invalid_pts: self.in_invalid_run,
        }
    }

    fn finish_inner(&mut self, clean: bool) {
        if self.finished {
            return;
        }
        self.finished = true;
        let summary = self.summary(clean);
        for sink in &mut self.sinks {
            sink.close(summary);
        }
    }

    /// Publish the final summary and close all bounded channels without blocking.
    pub fn finish(mut self, clean: bool) {
        self.finish_inner(clean);
    }
}

impl Drop for ClockTracker {
    fn drop(&mut self) {
        self.finish_inner(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::{fs, path::PathBuf};

    static NEXT_TEST_DIR: AtomicU64 = AtomicU64::new(1);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("studio-clock-{label}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn parse_jsonl(path: &Path) -> Vec<Value> {
        let raw = fs::read_to_string(path).unwrap();
        assert!(raw.ends_with('\n'));
        raw.lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect()
    }

    #[test]
    fn microphone_estimates_are_optional_and_never_change_the_recorded_clock() {
        let dir = TempDir::new("delivery");
        let backup = TempDir::new("delivery-copy");
        let (observer, mut tracker) = ClockTracker::start(dir.path(), Some(backup.path()));
        for (pts, age) in [-1, 10_000, 250_000, 250_001].into_iter().enumerate() {
            tracker.stage_delivery(age);
            tracker.observe_accepted(pts as i64, 0, 1);
        }
        tracker.stage_delivery(1_000_000); // Rejected PCM never enters the summary.
        tracker.finish(true);
        assert!(!observer.wait_and_check());
        for folder in [dir.path(), backup.path()] {
            let entries = parse_jsonl(&folder.join(FILE_NAME));
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[1]["quality"], "clean");
            assert_eq!(entries[1]["buffers"], 4);
            let delivery = &entries[1];
            assert_eq!(delivery["microphone_delivery_buffers"], 3);
            assert_eq!(delivery["mean_first_sample_age_us"], 170_000);
            assert_eq!(delivery["max_first_sample_age_us"], 250_001);
            assert_eq!(delivery["over_250ms_buffers"], 1);
        }
    }

    #[test]
    fn extreme_pts_deltas_and_opening_bounds_never_overflow() {
        let dir = TempDir::new("bounds");
        let (observer, mut tracker) = ClockTracker::start(dir.path(), None);

        // Opening PTS above the 12,000-frame pad limit is not padded and logs
        // a measured discontinuity from expected origin 0.
        assert_eq!(tracker.opening_pad(MAX_OPENING_PAD_FRAMES), 12_000);
        assert_eq!(tracker.opening_pad(MAX_OPENING_PAD_FRAMES + 1), 0);
        assert_eq!(tracker.opening_pad(-1), 0);
        assert_eq!(tracker.opening_pad(INVALID_PTS), 0);

        let pad0 = tracker.opening_pad(i64::MIN + 1);
        assert_eq!(pad0, 0);
        tracker.observe_accepted(i64::MIN + 1, pad0, 1);
        tracker.observe_accepted(i64::MAX, 0, 1);
        tracker.finish(true);

        assert!(observer.wait_and_check());

        let log_path = dir.path().join(FILE_NAME);
        let raw = fs::read_to_string(&log_path).unwrap();
        assert!(!raw.contains(dir.path().to_string_lossy().as_ref()));
        let lines = parse_jsonl(&log_path);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["kind"], "header");
        assert_eq!(lines[1]["kind"], "discontinuity");
        assert_eq!(lines[1]["wav_frame"], 0);
        assert_eq!(lines[1]["expected_pts"], 0);
        assert_eq!(lines[1]["observed_pts"], i64::MIN + 1);
        assert_eq!(lines[1]["delta_frames"], i64::MIN + 1);
        assert_eq!(lines[2]["kind"], "discontinuity");
        assert_eq!(lines[2]["wav_frame"], 1);
        assert_eq!(lines[2]["observed_pts"], i64::MAX);
        assert_eq!(lines[2]["delta_frames"], 18_446_744_073_709_551_613u64);
        assert_eq!(lines[3]["kind"], "finish");
        assert_eq!(lines[3]["microphone_delivery_buffers"], 0);
        assert!(lines[3].get("max_first_sample_age_us").is_none());
        assert_eq!(lines[3]["quality"], "check_timing");
        assert_eq!(lines[3]["total_frames"], 2);
        assert_eq!(lines[3]["discontinuities"], 2);
        assert_eq!(lines[3]["gap_events"], 1);
        assert_eq!(lines[3]["overlap_events"], 1);
        assert_eq!(lines[3]["gap_frames"], 18_446_744_073_709_551_613u64);
        assert_eq!(lines[3]["overlap_frames"], i64::MAX as u64);
        assert_eq!(
            lines[3]["max_abs_delta_frames"],
            18_446_744_073_709_551_613u64
        );
        assert_eq!(lines[3]["events_logged"], 2);
        assert_eq!(lines[3]["events_dropped"], 0);
        assert_eq!(lines[3]["overflowed"], false);
    }

    #[test]
    fn empty_clean_and_drop_without_finish_record_honest_quality() {
        let clean_dir = TempDir::new("empty");
        let (observer, tracker) = ClockTracker::start(clean_dir.path(), None);
        tracker.finish(true);
        assert!(!observer.wait_and_check());
        let lines = parse_jsonl(&clean_dir.path().join(FILE_NAME));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["kind"], "finish");
        assert_eq!(lines[1]["quality"], "empty");
        assert_eq!(lines[1]["clean_close"], true);
        assert_eq!(lines[1]["total_frames"], 0);

        let dropped_dir = TempDir::new("drop");
        let (observer, mut tracker) = ClockTracker::start(dropped_dir.path(), None);
        tracker.observe_accepted(0, 0, 480);
        drop(tracker);
        observer.wait_if_closing();
        let lines = parse_jsonl(&dropped_dir.path().join(FILE_NAME));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["kind"], "finish");
        assert_eq!(lines[1]["quality"], "interrupted");
        assert_eq!(lines[1]["clean_close"], false);
        assert_eq!(lines[1]["total_frames"], 480);
    }

    #[test]
    fn opening_pad_at_exact_limit_remains_clean() {
        let dir = TempDir::new("max-pad");
        let (observer, mut tracker) = ClockTracker::start(dir.path(), None);
        let pad = tracker.opening_pad(MAX_OPENING_PAD_FRAMES);
        assert_eq!(pad, 12_000);
        tracker.observe_accepted(MAX_OPENING_PAD_FRAMES, pad, 16);
        tracker.observe_accepted(MAX_OPENING_PAD_FRAMES + 16, 0, 16);
        tracker.finish(true);
        assert!(!observer.wait_and_check());
        let lines = parse_jsonl(&dir.path().join(FILE_NAME));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1]["kind"], "opening_pad");
        assert_eq!(lines[1]["wav_frame"], 0);
        assert_eq!(lines[1]["observed_pts"], 12_000);
        assert_eq!(lines[1]["pad_frames"], 12_000);
        assert_eq!(lines[1]["block_frames"], 16);
        assert_eq!(lines[2]["kind"], "finish");
        assert_eq!(lines[2]["quality"], "clean");
        assert_eq!(lines[2]["total_frames"], 12_032);
        assert_eq!(lines[2]["actual_frames"], 32);
        assert_eq!(lines[2]["opening_pad_frames"], 12_000);
        assert_eq!(lines[2]["events_logged"], 1);
    }
}
