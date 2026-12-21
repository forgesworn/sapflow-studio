//! Explicit opt-in bounded pre-roll for selected audio on the standalone
//! recorder and Record audio desk. Nothing is retained unless opted in, and
//! flushing into the WAV queues preserves primary/backup and cue parity.
use crate::{Format, WavProgress, WavQueue};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WAV_SAFE_SECONDS: u64 = 20;
const CHUNK_SECONDS: u64 = 2;
const LIVE_HEADROOM_SECONDS: u64 = 30;
const STALL_BYPASS_SECONDS: u64 = 10;
const SHUTDOWN_STALL_TIMEOUT: Duration = Duration::from_secs(6);
const FULL: &str = "WAV buffer full. Check the drive and the end of the recording.";

/// Explicit opt-in bounded pre-roll duration for the selected audio stream.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreRoll {
    #[default]
    Off,
    Seconds15,
    Seconds30,
    Seconds60,
}

impl PreRoll {
    pub const ALL: [Self; 4] = [Self::Off, Self::Seconds15, Self::Seconds30, Self::Seconds60];

    pub const fn seconds(self) -> u64 {
        match self {
            Self::Off => 0,
            Self::Seconds15 => 15,
            Self::Seconds30 => 30,
            Self::Seconds60 => 60,
        }
    }

    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub const fn from_seconds(seconds: u64) -> Option<Self> {
        match seconds {
            0 => Some(Self::Off),
            15 => Some(Self::Seconds15),
            30 => Some(Self::Seconds30),
            60 => Some(Self::Seconds60),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Seconds15 => "15 s",
            Self::Seconds30 => "30 s",
            Self::Seconds60 => "60 s",
        }
    }

    pub const fn max_frames(self, rate: u32) -> u64 {
        self.seconds() * rate as u64
    }
}

/// Strictly bounded rolling buffer of the currently selected audio channels.
/// Allocates nothing while pre-roll is off and discards immediately on reset.
pub(crate) struct PreRollBuffer {
    format: Format,
    preroll: PreRoll,
    chunks: VecDeque<Vec<f32>>,
    front_offset: usize,
    frames: u64,
}

impl PreRollBuffer {
    pub fn new(format: Format, preroll: PreRoll) -> Self {
        Self {
            format,
            preroll,
            chunks: VecDeque::new(),
            front_offset: 0,
            frames: 0,
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn preroll(&self) -> PreRoll {
        self.preroll
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.chunks.shrink_to_fit();
        self.front_offset = 0;
        self.frames = 0;
    }

    pub fn reconfigure(&mut self, format: Format) {
        self.format = format;
        self.clear();
    }

    pub fn set_preroll(&mut self, preroll: PreRoll) {
        self.preroll = preroll;
        if !preroll.enabled() {
            self.clear();
            return;
        }
        self.trim();
        self.chunks.shrink_to_fit();
    }

    pub fn push(&mut self, samples: &[f32]) {
        if !self.preroll.enabled() || samples.is_empty() {
            return;
        }
        let channels = usize::from(self.format.channels);
        if channels == 0 || !samples.len().is_multiple_of(channels) {
            return;
        }
        let limit = self.preroll.max_frames(self.format.rate) as usize;
        if limit == 0 {
            return;
        }
        let incoming = samples.len() / channels;
        let slice = if incoming >= limit {
            self.clear();
            &samples[(incoming - limit) * channels..]
        } else {
            samples
        };
        let chunk_samples = (self.format.rate as usize).max(1) * channels;
        let mut rest = slice;
        while !rest.is_empty() {
            let need_new = self
                .chunks
                .back()
                .is_none_or(|back| back.len() >= chunk_samples);
            if need_new {
                self.chunks
                    .push_back(Vec::with_capacity(rest.len().min(chunk_samples)));
            }
            let back = self.chunks.back_mut().expect("chunk exists");
            let space = chunk_samples - back.len();
            let take = rest.len().min(space);
            back.extend_from_slice(&rest[..take]);
            self.frames += (take / channels) as u64;
            rest = &rest[take..];
        }
        self.trim();
    }

    fn trim(&mut self) {
        let limit = self.preroll.max_frames(self.format.rate);
        let channels = usize::from(self.format.channels);
        if channels == 0 {
            self.clear();
            return;
        }
        while self.frames > limit {
            let excess = (self.frames - limit) as usize;
            let Some(front) = self.chunks.front() else {
                self.frames = 0;
                self.front_offset = 0;
                break;
            };
            let avail = front.len() / channels - self.front_offset;
            if excess >= avail {
                self.chunks.pop_front();
                self.front_offset = 0;
                self.frames -= avail as u64;
            } else {
                self.front_offset += excess;
                self.frames -= excess as u64;
            }
        }
        if self.frames == 0 {
            self.chunks.clear();
            self.chunks.shrink_to_fit();
            self.front_offset = 0;
        }
    }

    pub(crate) fn save_local(
        self,
        dir: &std::path::Path,
        protect: &std::sync::atomic::AtomicBool,
    ) -> std::io::Result<()> {
        crate::take::private_directory().create(dir)?;
        let mut wav = crate::WavWriter::new(dir, self.format)?;
        let mut skip = self.front_offset * usize::from(self.format.channels);
        for (index, block) in self.chunks.into_iter().enumerate() {
            // One second per block. Let live writers run between blocks
            // and retire the preview if their queues start to fill.
            if index > 0 {
                std::thread::sleep(Duration::from_millis(20));
            }
            if protect.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            wav.write_preview(&block[skip..])?;
            skip = 0;
        }
        wav.finish()
    }

    /// Move all buffered pre-roll audio into a take spool and release the ring.
    pub fn take_spool(&mut self) -> (TakeSpool, u64) {
        let total = self.frames;
        let channels = usize::from(self.format.channels);
        let target_samples =
            (self.format.rate as usize * CHUNK_SECONDS as usize).max(1) * channels.max(1);
        let mut out = VecDeque::new();
        let mut current = Vec::new();
        let mut first = true;
        for chunk in self.chunks.drain(..) {
            let start = if first {
                first = false;
                self.front_offset * channels
            } else {
                0
            };
            let mut slice = &chunk[start..];
            if current.is_empty() && start == 0 && slice.len() <= target_samples {
                if slice.len() == target_samples {
                    out.push_back(chunk);
                    continue;
                }
                current = chunk;
                continue;
            }
            while !slice.is_empty() {
                let space = target_samples - current.len();
                let take = slice.len().min(space);
                current.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                if current.len() == target_samples {
                    out.push_back(std::mem::take(&mut current));
                }
            }
        }
        if !current.is_empty() {
            out.push_back(current);
        }
        self.front_offset = 0;
        self.frames = 0;
        self.chunks.shrink_to_fit();
        (TakeSpool::from_preroll(self.format, out, total), total)
    }
}

enum SpoolItem {
    Samples { data: Vec<f32>, preroll: bool },
    Cue(String, String, Option<u64>),
}

/// Ordered FIFO bridge between capture/cues and WavQueue while pre-roll drains.
/// Keeps WavQueue safely below its 30-second buffer limit even with a 60-second
/// pre-roll, while preserving exact sample and cue parity across both drives.
pub(crate) struct TakeSpool {
    items: VecDeque<SpoolItem>,
    channels: usize,
    rate: u64,
    chunk_samples: usize,
    queued_frames: u64,
    live_queued_frames: u64,
    sent_frames: u64,
    max_live_frames: u64,
    bypass_live_frames: u64,
}

impl TakeSpool {
    fn from_preroll(
        format: Format,
        preroll_chunks: VecDeque<Vec<f32>>,
        preroll_frames: u64,
    ) -> Self {
        let channels = usize::from(format.channels);
        let rate = u64::from(format.rate);
        let chunk_samples =
            (format.rate as usize * CHUNK_SECONDS as usize).max(1) * channels.max(1);
        let items = preroll_chunks
            .into_iter()
            .filter(|c| !c.is_empty())
            .map(|data| SpoolItem::Samples {
                data,
                preroll: true,
            })
            .collect();
        Self {
            items,
            channels,
            rate,
            chunk_samples,
            queued_frames: preroll_frames,
            live_queued_frames: 0,
            sent_frames: 0,
            max_live_frames: LIVE_HEADROOM_SECONDS * rate,
            bypass_live_frames: STALL_BYPASS_SECONDS * rate,
        }
    }

    pub fn queued_frames(&self) -> u64 {
        self.queued_frames
    }

    pub fn push_live(
        &mut self,
        samples: Vec<f32>,
        queue: &mut WavQueue,
        progress: &WavProgress,
    ) -> Result<(), &'static str> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.channels == 0 || !samples.len().is_multiple_of(self.channels) {
            return Err(FULL);
        }
        let frames = (samples.len() / self.channels) as u64;
        if self.items.is_empty() {
            queue.push(samples)?;
            self.sent_frames += frames;
            return Ok(());
        }
        self.enqueue_live(samples);
        self.flush(queue, progress, false)?;
        if self.live_queued_frames > self.max_live_frames {
            return Err(FULL);
        }
        Ok(())
    }

    pub fn push_cue(
        &mut self,
        title: String,
        scene: String,
        obs_ms: Option<u64>,
        queue: &mut WavQueue,
        progress: &WavProgress,
    ) -> Result<(), &'static str> {
        if self.items.is_empty() {
            queue.cue(title, scene, obs_ms);
            return Ok(());
        }
        self.items.push_back(SpoolItem::Cue(title, scene, obs_ms));
        self.flush(queue, progress, false)
    }

    pub fn flush(
        &mut self,
        queue: &mut WavQueue,
        progress: &WavProgress,
        force_bypass: bool,
    ) -> Result<(), &'static str> {
        let bypass = force_bypass || self.live_queued_frames >= self.bypass_live_frames;
        while let Some(front) = self.items.front() {
            match front {
                SpoolItem::Cue(..) => {
                    let Some(SpoolItem::Cue(title, scene, obs_ms)) = self.items.pop_front() else {
                        unreachable!();
                    };
                    queue.cue(title, scene, obs_ms);
                }
                SpoolItem::Samples { data, .. } => {
                    let chunk_frames = (data.len() / self.channels) as u64;
                    if !self.can_send(progress, chunk_frames, bypass) {
                        break;
                    }
                    let Some(SpoolItem::Samples { data, preroll }) = self.items.pop_front() else {
                        unreachable!();
                    };
                    queue.push(data)?;
                    self.queued_frames -= chunk_frames;
                    if !preroll {
                        self.live_queued_frames -= chunk_frames;
                    }
                    self.sent_frames += chunk_frames;
                }
            }
        }
        Ok(())
    }

    /// Drain every accepted pre-roll chunk, live frame and cue before closing WavQueue.
    pub fn drain_on_stop(
        &mut self,
        queue: &mut WavQueue,
        progress: &WavProgress,
        mut on_tick: impl FnMut(u64),
    ) -> Result<(), &'static str> {
        let mut last_primary = progress.frames();
        let mut primary_changed = Instant::now();
        let mut last_backup = progress.backup().map_or(0, |b| b.frames);
        let mut backup_changed = Instant::now();
        while !self.items.is_empty() {
            let now = Instant::now();
            let p_frames = progress.frames();
            if p_frames != last_primary {
                last_primary = p_frames;
                primary_changed = now;
            }
            let b_frames = progress.backup().map_or(0, |b| b.frames);
            if b_frames != last_backup {
                last_backup = b_frames;
                backup_changed = now;
            }
            let one_stalled = now.duration_since(primary_changed) >= SHUTDOWN_STALL_TIMEOUT
                || now.duration_since(backup_changed) >= SHUTDOWN_STALL_TIMEOUT;
            self.flush(queue, progress, one_stalled)?;
            on_tick(self.queued_frames);
            if !self.items.is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    fn enqueue_live(&mut self, samples: Vec<f32>) {
        let frames = (samples.len() / self.channels) as u64;
        self.queued_frames += frames;
        self.live_queued_frames += frames;
        if let Some(SpoolItem::Samples {
            data,
            preroll: false,
        }) = self.items.back_mut()
            && data.len() + samples.len() <= self.chunk_samples
        {
            data.extend_from_slice(&samples);
            return;
        }
        if samples.len() <= self.chunk_samples {
            self.items.push_back(SpoolItem::Samples {
                data: samples,
                preroll: false,
            });
            return;
        }
        for chunk in samples.chunks(self.chunk_samples) {
            self.items.push_back(SpoolItem::Samples {
                data: chunk.to_vec(),
                preroll: false,
            });
        }
    }

    fn can_send(&self, progress: &WavProgress, chunk_frames: u64, bypass_slow_sink: bool) -> bool {
        let safe_limit = WAV_SAFE_SECONDS * self.rate;
        let primary_alive = !progress.failed();
        let primary_ok = primary_alive
            && self.sent_frames.saturating_sub(progress.frames()) + chunk_frames <= safe_limit;
        let backup = progress.backup();
        let backup_alive = backup.as_ref().is_some_and(|b| !b.failed());
        let backup_ok = backup.as_ref().is_some_and(|b| {
            !b.failed() && self.sent_frames.saturating_sub(b.frames) + chunk_frames <= safe_limit
        });
        match (primary_alive, backup_alive) {
            (false, false) => true,
            (true, false) => primary_ok,
            (false, true) => backup_ok,
            (true, true) => {
                if bypass_slow_sink {
                    primary_ok || backup_ok
                } else {
                    primary_ok && backup_ok
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::take::{Take, TakeMeta};
    use std::{env, fs};

    const FORMAT: Format = Format {
        rate: 8000,
        channels: 2,
    };

    #[test]
    fn preroll_is_explicit_opt_in_and_strictly_bounded() {
        assert_eq!(PreRoll::default(), PreRoll::Off);
        assert_eq!(PreRoll::from_seconds(0), Some(PreRoll::Off));
        assert_eq!(PreRoll::from_seconds(15), Some(PreRoll::Seconds15));
        assert_eq!(PreRoll::from_seconds(30), Some(PreRoll::Seconds30));
        assert_eq!(PreRoll::from_seconds(60), Some(PreRoll::Seconds60));
        assert_eq!(PreRoll::from_seconds(45), None);

        let mut buf = PreRollBuffer::new(FORMAT, PreRoll::Off);
        buf.push(&[0.25, -0.25].repeat(8000));
        assert_eq!(buf.frames(), 0);
        assert!(buf.chunks.is_empty());

        for duration in [PreRoll::Seconds15, PreRoll::Seconds30, PreRoll::Seconds60] {
            buf.set_preroll(duration);
            let total_seconds = duration.seconds() as usize + 5;
            for sec in 0..total_seconds {
                let sample = (sec as f32 + 1.0) / 128.0;
                buf.push(&[sample, -sample].repeat(8000));
            }
            assert_eq!(buf.frames(), duration.seconds() * 8000);
            let (spool, frames) = buf.take_spool();
            assert_eq!(frames, duration.seconds() * 8000);
            assert_eq!(buf.frames(), 0);
            assert!(buf.chunks.is_empty());
            let mut extracted = Vec::new();
            for item in spool.items {
                if let SpoolItem::Samples { data, preroll } = item {
                    assert!(preroll);
                    extracted.extend_from_slice(&data);
                }
            }
            assert_eq!(extracted.len(), duration.seconds() as usize * 8000 * 2);
            let first_expected = 6.0 / 128.0;
            let last_expected = total_seconds as f32 / 128.0;
            assert!((extracted[0] - first_expected).abs() < 1e-6);
            assert!((extracted[extracted.len() - 2] - last_expected).abs() < 1e-6);
        }
    }

    #[test]
    fn shrinking_disabling_or_reconfiguring_preroll_drops_stale_audio() {
        let mut buf = PreRollBuffer::new(FORMAT, PreRoll::Seconds60);
        for sec in 0..40 {
            let value = (sec as f32 + 1.0) / 64.0;
            buf.push(&[value, 0.0].repeat(8000));
        }
        assert_eq!(buf.frames(), 40 * 8000);

        buf.set_preroll(PreRoll::Seconds15);
        assert_eq!(buf.frames(), 15 * 8000);
        let (spool, frames) = buf.take_spool();
        assert_eq!(frames, 15 * 8000);
        let Some(SpoolItem::Samples { data, .. }) = spool.items.front() else {
            panic!("expected samples");
        };
        assert!((data[0] - 26.0 / 64.0).abs() < 1e-6);

        buf.push(&[0.5, -0.5].repeat(8000));
        assert_eq!(buf.frames(), 8000);
        buf.reconfigure(Format {
            rate: 8000,
            channels: 1,
        });
        assert_eq!(buf.frames(), 0);
        assert!(buf.chunks.is_empty());

        buf.push(&[0.25; 4000]);
        assert_eq!(buf.frames(), 4000);
        buf.set_preroll(PreRoll::Off);
        assert_eq!(buf.frames(), 0);
        assert!(buf.chunks.is_empty());
    }

    #[test]
    fn sixty_second_preroll_flushes_with_primary_backup_and_cue_parity() {
        let mut buf = PreRollBuffer::new(FORMAT, PreRoll::Seconds60);
        for sec in 0..60 {
            let left = (sec as f32 + 1.0) / 128.0;
            buf.push(&[left, -0.25].repeat(8000));
        }
        let (mut spool, preroll_frames) = buf.take_spool();
        assert_eq!(preroll_frames, 60 * 8000);

        let meta = TakeMeta {
            input_channels: 8,
            route: Some(crate::ChannelRoute::pair(5, 6).unwrap()),
            preroll: PreRoll::Seconds60,
            preroll_frames,
        };
        let primary = Take::create_with_meta(&env::temp_dir(), FORMAT, true, meta).unwrap();
        let main_dir = primary.wav.dir.clone();
        let backup = Take::create_with_meta(&env::temp_dir(), FORMAT, true, meta).unwrap();
        let (mut queue, progress) = WavQueue::start(primary, FORMAT, false, Some(backup)).unwrap();
        let copy_dir = progress.backup().unwrap().directory;

        spool.flush(&mut queue, &progress, false).unwrap();
        // Queue live samples and a cue while pre-roll is still draining.
        spool
            .push_live([0.5, -0.5].repeat(4000), &mut queue, &progress)
            .unwrap();
        spool
            .push_cue(
                "Downbeat".into(),
                "Stage".into(),
                Some(1200),
                &mut queue,
                &progress,
            )
            .unwrap();
        spool
            .push_live([0.75, -0.75].repeat(4000), &mut queue, &progress)
            .unwrap();
        spool.drain_on_stop(&mut queue, &progress, |_| {}).unwrap();
        queue.close(true);

        let (saved, _, cue_error) = progress.wait();
        assert_eq!(saved, Ok(61 * 8000));
        assert!(!cue_error);

        for name in ["Audio-001.wav", "Cues.jsonl"] {
            assert_eq!(
                fs::read(main_dir.join(name)).unwrap(),
                fs::read(copy_dir.join(name)).unwrap()
            );
        }
        let log: Vec<serde_json::Value> = fs::read_to_string(main_dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0]["preroll_seconds"], 60);
        assert_eq!(log[0]["preroll_frames"], 60 * 8000);
        assert_eq!(log[0]["preroll_ms"], 60_000);
        assert_eq!(log[0]["route"], serde_json::json!([5, 6]));
        assert_eq!(log[1]["title"], "Downbeat");
        assert_eq!(log[1]["frame"], 60 * 8000 + 4000);
        assert_eq!(log[1]["audio_ms"], 60_500);
        assert_eq!(log[2]["event"], "stop");

        fs::remove_dir_all(main_dir).unwrap();
        fs::remove_dir_all(copy_dir).unwrap();
    }
}
