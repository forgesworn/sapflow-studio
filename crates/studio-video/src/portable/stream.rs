//! A bounded hand-off from capture to compression, upstream of the network
//! queue. Under CPU load discard pictures before spending time decoding them.
use super::{
    Frame,
    codecs::{Music, Picture},
};
#[cfg(test)]
use crate::VideoProfile;
use crate::{RecordConfig, Stream, StreamStatus, relay};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{
            AtomicBool, AtomicU32, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc,
    },
    thread,
};
use studio_audio::Format;
use studio_stream::{Packet, Progress, Result, StreamCodec, VideoBudget};

const SLOW: &str = "Stream encoder fell behind. Close other apps and try again.";
const INTERRUPTED: &str = "Stream interrupted. Check the inputs.";
// A few seconds of stereo cost far less than one 720p image. Bound the
// sample count as well as the metadata for unusually small callbacks.
const DEPTH: usize = 512;
const SOUND_SECONDS: usize = 3;
const PICTURES: usize = 10;
// Space the retained JPEGs across the audio reserve. Even if the queue
// never quite drains, keep refreshing the image while sound catches up.
const REFRESH_MS: u64 = SOUND_SECONDS as u64 * 1000 / PICTURES as u64;

#[derive(Default)]
struct Load {
    blocks: AtomicUsize,
    samples: AtomicUsize,
    samples_per_second: usize,
    pictures: AtomicUsize,
    skipped: AtomicUsize,
    overflowed: AtomicBool,
}

impl Load {
    fn backlog_ms(&self) -> usize {
        (self.samples.load(Relaxed) * 1000)
            .checked_div(self.samples_per_second)
            .unwrap_or(0)
    }

    fn take_picture(&self, last: Option<u64>, ms: u64) -> bool {
        let newer = self.pictures.fetch_sub(1, Relaxed) > 1;
        // A picture selected during capture can itself go stale in the
        // queue. Keep the opener and newest picture. AAC advances the video
        // clock with the last converted pixels as necessary while we drain.
        if newer
            && self.backlog_ms() >= 100
            && last.is_some_and(|t| ms.saturating_sub(t) < REFRESH_MS)
        {
            self.skipped.fetch_add(1, Relaxed);
            return false;
        }
        true
    }
}

fn primary_active(progress: &Progress) -> bool {
    let status = progress.read();
    !status.finished() && status != StreamStatus::Stopping
}

fn secondary_running(progress: &Progress) -> bool {
    progress
        .secondary()
        .is_some_and(|s| !s.finished() && s != StreamStatus::Stopping)
}

pub(super) struct Monitor {
    queued: Arc<Load>,
    pub progress: Progress,
    pub rate: Option<Arc<AtomicU32>>,
    hardware: Arc<AtomicBool>,
}

impl Monitor {
    pub fn skipped(&self) -> u64 {
        self.queued.skipped.load(Relaxed) as u64
    }

    pub fn hardware(&self) -> bool {
        self.hardware.load(Acquire)
    }
}

struct Block {
    ms: u64,
    frame: Option<Frame>,
    pcm: Vec<f32>,
}

pub(super) struct Feed {
    tx: Option<mpsc::SyncSender<Option<Block>>>,
    queued: Arc<Load>,
    progress: Progress,
    last: Option<u64>,
}

impl Feed {
    fn channel(
        progress: Progress,
        format: Option<Format>,
    ) -> (Self, mpsc::Receiver<Option<Block>>) {
        // The producer reserves one slot for Stop so a full, intact queue
        // can still flush the last AAC packet without blocking capture.
        let (tx, rx) = mpsc::sync_channel(DEPTH + 1);
        let queued = Arc::new(Load {
            samples_per_second: format.map_or(0, |f| f.rate as usize * usize::from(f.channels)),
            ..Default::default()
        });
        (
            Self {
                tx: Some(tx),
                queued,
                progress,
                last: None,
            },
            rx,
        )
    }

    #[cfg(test)]
    pub fn start(
        stream: Stream,
        dir: &Path,
        format: Option<Format>,
        profile: VideoProfile,
    ) -> (Monitor, Option<Self>) {
        let mut cfg = RecordConfig::for_profile(profile);
        cfg.stream_profile = profile;
        Self::start_with_meta(stream, dir, format, cfg, None)
    }

    pub(crate) fn start_with_meta(
        stream: Stream,
        dir: &Path,
        format: Option<Format>,
        config: RecordConfig,
        meta: Option<relay::StreamMeta>,
    ) -> (Monitor, Option<Self>) {
        let external = !matches!(stream, Stream::Rehearsal);
        let audio = format.map(|f| {
            studio_stream::AacRate::from_hz(f.rate).expect("validated before opening take")
        });
        let (progress, rate, owner) = relay::publisher_with_meta(
            stream.destination_with_config(dir, &config),
            dir,
            audio,
            meta,
        );
        let (feed, rx) = Self::channel(progress.clone(), format);
        let hardware = Arc::new(AtomicBool::new(false));
        let monitor = Monitor {
            queued: feed.queued.clone(),
            progress: progress.clone(),
            rate: external.then_some(rate),
            hardware: hardware.clone(),
        };
        let Some(owner) = owner else {
            return (monitor, None);
        };
        let pending = feed.queued.clone();
        let indicator = progress.clone();
        let work = thread::Builder::new()
            .name("Studio stream encoder".into())
            .stack_size(8 << 20)
            .spawn(move || {
                let run = || {
                    encode(
                        rx, pending, &indicator, &hardware, format, config, external, owner,
                    )
                };
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                    Ok(Ok(())) => (),
                    Ok(Err(e)) => indicator.fail(e),
                    Err(_) => indicator.fail("Stream encoder stopped unexpectedly."),
                }
            });
        if work.is_err() {
            progress.fail("Cannot start the stream encoder.");
            return (monitor, None);
        }
        (monitor, Some(feed))
    }

    fn overflow(&mut self) {
        self.queued.overflowed.store(true, Release);
        self.progress.fail(SLOW);
        self.tx = None;
    }

    pub fn busy(&self) -> bool {
        self.tx.is_some()
            && self.queued.backlog_ms() >= 50
            && (primary_active(&self.progress) || secondary_running(&self.progress))
    }

    pub fn push(&mut self, us: u64, frame: Option<&Frame>, pcm: &[f32]) {
        if self.tx.is_none() {
            return;
        }
        let video = primary_active(&self.progress);
        if !video && !secondary_running(&self.progress) {
            self.tx = None;
            return;
        }
        let ms = us / 1000;
        let depth = self.queued.blocks.load(Relaxed);
        // Keep a low cadence during a stall so Sapflow can advance both
        // tracks. Bound retained pictures independently of the PCM backlog.
        let take_jpeg = video
            && frame.is_some()
            && self.queued.pictures.load(Relaxed) < PICTURES
            && accept_picture(self.last, ms, depth, self.queued.backlog_ms());
        if !take_jpeg && pcm.is_empty() {
            if video && frame.is_some() {
                self.queued.skipped.fetch_add(1, Relaxed);
            }
            return;
        }
        // One producer. Only the consumer can reduce either count between
        // this check and the enqueue. Never skip PCM and splice over a gap.
        if depth >= DEPTH
            || self.queued.samples.load(Relaxed).saturating_add(pcm.len())
                > SOUND_SECONDS * self.queued.samples_per_second
        {
            self.overflow();
            return;
        }
        let queued_frame = frame.filter(|_| take_jpeg).cloned();
        if queued_frame.is_some() {
            self.queued.pictures.fetch_add(1, Relaxed);
        }
        self.queued.samples.fetch_add(pcm.len(), Relaxed);
        self.queued.blocks.fetch_add(1, Relaxed);
        let sent = self.tx.as_ref().unwrap().try_send(Some(Block {
            ms,
            frame: queued_frame,
            pcm: pcm.to_vec(),
        }));
        match sent {
            Ok(()) => {
                if take_jpeg {
                    self.last = Some(ms);
                } else if video && frame.is_some() {
                    self.queued.skipped.fetch_add(1, Relaxed);
                }
            }
            Err(error) => {
                self.queued.blocks.fetch_sub(1, Relaxed);
                self.queued.samples.fetch_sub(pcm.len(), Relaxed);
                if take_jpeg {
                    self.queued.pictures.fetch_sub(1, Relaxed);
                }
                match error {
                    mpsc::TrySendError::Full(_) => self.overflow(),
                    mpsc::TrySendError::Disconnected(_) => self.tx = None,
                }
            }
        }
    }

    pub fn finish(self) {
        if let Some(tx) = self.tx
            && matches!(tx.try_send(None), Err(mpsc::TrySendError::Full(_)))
        {
            self.queued.overflowed.store(true, Release);
            self.progress.fail(SLOW);
        }
    }
}

fn accept_picture(last: Option<u64>, ms: u64, depth: usize, queued_ms: usize) -> bool {
    let interval = match (depth, queued_ms) {
        (0..=2, 0..=20) => 25,
        (0..=5, 0..=50) => 95,
        (_, 100..) => REFRESH_MS,
        _ => 190,
    };
    last.is_none_or(|t| ms >= t + interval)
}

fn offer_sound(
    sender: &mut relay::Owner,
    picture: &mut Option<Picture>,
    progress: &Progress,
    ms: u64,
    data: Packet,
) -> Result<()> {
    if !primary_active(progress) {
        *picture = None;
    }
    let held = match picture.as_mut() {
        Some(video) => video.hold(ms)?,
        None => None,
    };
    if let Some(held) = held {
        sender.offer(ms, held)?;
        if !primary_active(progress) {
            *picture = None;
        }
    }
    sender.offer(ms, data).map(drop)
}

#[allow(clippy::too_many_arguments)]
fn encode(
    rx: mpsc::Receiver<Option<Block>>,
    pending: Arc<Load>,
    progress: &Progress,
    hardware: &AtomicBool,
    format: Option<Format>,
    config: RecordConfig,
    external: bool,
    mut sender: relay::Owner,
) -> Result<()> {
    let profile = config.stream_profile;
    let preset = config.preset();
    let audio_bps = config.audio_bitrate_pref().bps();
    let stream_codec = config.stream_codec_pref();
    let mut rate = if external {
        VideoBudget::for_preset(
            preset,
            profile.width,
            profile.height,
            profile.fps().round().max(1.0) as u32,
        )
        .target()
    } else {
        profile
            .default_bitrate_bps()
            .min(VideoBudget::default().target())
    };
    let mut sound = format
        .map(|f| Music::new_with_bitrate(f, audio_bps))
        .transpose()?;
    let mut picture = primary_active(progress)
        .then(|| Picture::new_with_codec(rate, profile, stream_codec))
        .transpose()?;
    hardware.store(picture.as_ref().is_some_and(Picture::is_hardware), Release);
    let lead = sound.as_ref().map_or(0, Music::lead_ms);
    let mut last_refresh = None;
    while let Ok(block) = rx.recv() {
        if pending.overflowed.load(Acquire) {
            progress.fail(SLOW);
            return Err(SLOW);
        }
        let video = primary_active(progress);
        if !video {
            picture = None;
            if sound.is_none() || !secondary_running(progress) {
                if progress.read() == StreamStatus::Stopping
                    || progress.secondary() == Some(StreamStatus::Stopping)
                {
                    sender.end();
                }
                return Ok(());
            }
        }
        let Some(block) = block else {
            if let Some(sound) = &mut sound {
                sound.finish(|ms, data| {
                    offer_sound(&mut sender, &mut picture, progress, ms, data)
                })?;
            }
            sender.end();
            return Ok(());
        };
        pending.blocks.fetch_sub(1, Relaxed);
        pending.samples.fetch_sub(block.pcm.len(), Relaxed);
        if let Some(video_encoder) = picture.as_mut() {
            if sender.wants_h264() && video_encoder.codec() == StreamCodec::Hevc {
                video_encoder.switch_to_h264(rate)?;
                hardware.store(video_encoder.is_hardware(), Release);
            }
            if sender.take_keyframe_request() {
                video_encoder.request_keyframe();
            }
        }
        // A delayed input callback can supply more than a second of sound.
        // Offer the picture at the start of that block before advancing AAC.
        if let Some(frame) = block.frame {
            if let Some(video_encoder) = picture.as_mut() {
                if pending.take_picture(last_refresh, block.ms) {
                    // The first picture has the same presentation clock as all
                    // later pictures. The RTMP publisher handles early decoding.
                    let raw_ms = block.ms + lead;
                    let shifted = i64::try_from(raw_ms).unwrap_or(i64::MAX)
                        + i64::from(config.av_sync_offset_ms);
                    if shifted < 0 {
                        pending.skipped.fetch_add(1, Relaxed);
                    } else if let Some(data) = video_encoder.encode(&frame, shifted as u64, rate)? {
                        last_refresh = Some(block.ms);
                        let target = sender.offer(shifted as u64, data)?;
                        if external {
                            rate = target;
                        }
                    } else {
                        pending.skipped.fetch_add(1, Relaxed);
                    }
                }
            } else {
                pending.pictures.fetch_sub(1, Relaxed);
            }
            if !primary_active(progress) {
                picture = None;
            }
        }
        if let Some(sound) = &mut sound {
            sound.push(&block.pcm, |ms, data| {
                offer_sound(&mut sender, &mut picture, progress, ms, data)
            })?;
        }
    }
    if pending.overflowed.load(Acquire) {
        progress.fail(SLOW);
        return Err(SLOW);
    }
    if !primary_active(progress) && !secondary_running(progress) {
        if progress.read() == StreamStatus::Stopping
            || progress.secondary() == Some(StreamStatus::Stopping)
        {
            sender.end();
        }
        return Ok(());
    }
    progress.fail(INTERRUPTED);
    Err(INTERRUPTED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PixelFormat;

    fn test_profile() -> VideoProfile {
        VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        }
    }

    fn test_config() -> RecordConfig {
        RecordConfig {
            stream_profile: test_profile(),
            ..RecordConfig::for_profile(test_profile())
        }
    }

    fn jpeg_frame(bytes: &[u8], missed: u32) -> Frame {
        Frame {
            data: Arc::from(bytes),
            width: 1280,
            height: 720,
            pixel_format: PixelFormat::Mjpeg,
            missed,
        }
    }

    #[test]
    fn a_late_camera_and_batched_audio_keep_the_rehearsal_running() {
        use std::time::{Duration, Instant};
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let mut pattern = crate::portable::picture::Pattern::new();
        let (monitor, feed) = Feed::start(
            Stream::Rehearsal,
            &take.dir,
            Some(Format {
                rate: 48000,
                channels: 2,
            }),
            test_profile(),
        );
        let mut feed = feed.unwrap();
        for start in [0, 72000] {
            let us = start * 1000000u64 / 48000;
            let samples = pilots(start, 72000);
            feed.push(us, pattern.frame(us).as_ref(), &samples);
        }
        feed.finish();
        let start = Instant::now();
        while !monitor.progress.read().finished() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        let result = monitor.progress.read();
        assert!(matches!(result,StreamStatus::Saved(n) if n>0), "{result:?}");
        if let Some(output) = std::env::var_os("STUDIO_GAP_CHECK") {
            let mut file = crate::create_file(std::path::Path::new(&output)).unwrap();
            std::io::copy(
                &mut std::fs::File::open(take.dir.join("Stream.mp4")).unwrap(),
                &mut file,
            )
            .unwrap();
        }
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn busy_encoder_discards_only_pictures_until_the_hard_limit() {
        let (mut feed, rx) = Feed::channel(
            Progress::default(),
            Some(Format {
                rate: 48000,
                channels: 2,
            }),
        );
        let frame = jpeg_frame(&[123], 0);
        for n in 0..DEPTH {
            feed.push(n as u64 * 33000, Some(&frame), &[n as f32, -(n as f32)]);
        }
        assert_eq!(feed.progress.read(), StreamStatus::Starting);
        assert_eq!(feed.queued.skipped.load(Relaxed), DEPTH - PICTURES);
        feed.push(5000000, Some(&frame), &[0., 0.]);
        assert_eq!(feed.progress.read(), StreamStatus::Failed(SLOW));
        drop(feed);
        let mut count = 0;
        for n in 0..DEPTH {
            let block = rx.recv().unwrap().unwrap();
            count += usize::from(block.frame.is_some());
            assert_eq!(block.pcm, [n as f32, -(n as f32)]);
        }
        assert_eq!(count, PICTURES);
    }

    #[test]
    fn a_paused_encoder_keeps_three_seconds_of_stereo_in_eight_ms_blocks() {
        use std::time::{Duration, Instant};
        let mut pattern = crate::portable::picture::Pattern::new();
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let progress = Progress::default();
        let (mut feed, rx) = Feed::channel(progress.clone(), Some(format));
        let pending = feed.queued.clone();
        // Leave the consumer entirely unscheduled, including when Stop arrives.
        // The same three seconds as the batched test, in normal capture blocks.
        for start in (0..144000u64).step_by(384) {
            let us = start * 1_000_000 / 48000;
            feed.push(us, pattern.frame(us).as_ref(), &pilots(start, 384));
            assert_eq!(progress.read(), StreamStatus::Starting, "at {us} us");
        }
        feed.finish();
        assert_eq!(progress.read(), StreamStatus::Starting);
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let (status, _, sender) = relay::publisher(
            Stream::Rehearsal.destination(&take.dir),
            &take.dir,
            Some(studio_stream::AacRate::Hz48000),
        );
        encode(
            rx,
            pending.clone(),
            &status,
            &AtomicBool::new(false),
            Some(format),
            RecordConfig {
                stream_profile: test_profile(),
                ..RecordConfig::for_profile(test_profile())
            },
            false,
            sender.unwrap(),
        )
        .unwrap();
        let start = Instant::now();
        while !status.read().finished() {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
        }
        let result = status.read();
        assert!(
            matches!(result, StreamStatus::Saved(n) if n>0),
            "{result:?}"
        );
        assert_eq!(pending.samples.load(Relaxed), 0);
        assert_eq!(pending.pictures.load(Relaxed), 0);
        let skipped = pending.skipped.load(Relaxed);
        eprintln!("{skipped} of 90 stream pictures skipped, {result:?}");
        assert_eq!(skipped, 90 - PICTURES);
        if let Some(output) = std::env::var_os("STUDIO_ENCODER_CHECK") {
            let mut file = crate::create_file(std::path::Path::new(&output)).unwrap();
            std::io::copy(
                &mut std::fs::File::open(take.dir.join("Stream.mp4")).unwrap(),
                &mut file,
            )
            .unwrap();
        }
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overloaded_encoder_skips_stale_pictures_but_still_refreshes_the_scene() {
        let load = Load {
            samples: AtomicUsize::new(12_000),
            samples_per_second: 96_000,
            pictures: AtomicUsize::new(6),
            ..Default::default()
        };
        assert!(load.take_picture(None, 0));
        assert!(!load.take_picture(Some(0), 40));
        assert!(!load.take_picture(Some(0), 299));
        assert!(load.take_picture(Some(0), 300));
        assert!(!load.take_picture(Some(300), 334));
        assert!(load.take_picture(Some(300), 368)); // newest queued image
        assert_eq!(load.skipped.load(Relaxed), 3);
        assert!(accept_picture(Some(300), 334, 0, 0)); // normal cadence resumes
    }

    #[test]
    fn sound_limit_tracks_the_mixer_format_and_reserves_stop() {
        for rate in [44100, 48000] {
            for channels in [1, 2] {
                let format = Format { rate, channels };
                let (mut feed, rx) = Feed::channel(Progress::default(), Some(format));
                let count = rate as usize * usize::from(channels);
                let samples = vec![0.; count];
                for i in 0..3 {
                    feed.push(i * 1_000_000, None, &samples);
                }
                assert_eq!(feed.progress.read(), StreamStatus::Starting);
                feed.push(3_000_000, None, &samples[..channels as usize]);
                assert_eq!(feed.progress.read(), StreamStatus::Failed(SLOW));
                drop(feed);
                assert_eq!(rx.into_iter().count(), 3);
            }
        }
        let progress = Progress::default();
        let (mut feed, rx) = Feed::channel(
            progress.clone(),
            Some(Format {
                rate: 44100,
                channels: 1,
            }),
        );
        for i in 0..DEPTH {
            feed.push(i as u64, None, &[0.]);
        }
        feed.finish();
        assert_eq!(progress.read(), StreamStatus::Starting);
        assert!(rx.into_iter().nth(DEPTH).unwrap().is_none());
    }

    #[test]
    fn overflow_latches_without_leaking_pictures_or_splicing_after_gap() {
        use std::net::{Ipv4Addr, UdpSocket};
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let progress = Progress::default();
        let secondary = studio_stream::Secondary::new(
            &udp.local_addr().unwrap().to_string(),
            "live/event-secondary",
            "",
        )
        .unwrap();
        let backup = secondary
            .start(studio_stream::AacRate::Hz48000, progress.clone())
            .unwrap();
        assert!(progress.secondary_active());
        let (mut feed, rx) = Feed::channel(
            progress.clone(),
            Some(Format {
                rate: 48000,
                channels: 2,
            }),
        );
        let frame = jpeg_frame(&[123], 0);
        let one_second = vec![0.; 96_000];
        feed.push(0, Some(&frame), &one_second);
        feed.push(1_000_000, Some(&frame), &one_second);
        feed.push(2_000_000, None, &one_second);
        assert_eq!(feed.queued.pictures.load(Relaxed), 2);
        assert!(feed.busy());
        // Exceed the 3-second PCM reserve with a frame present; pictures must not leak.
        feed.push(3_000_000, Some(&frame), &[1., -1.]);
        assert_eq!(progress.read(), StreamStatus::Failed(SLOW));
        assert!(progress.secondary_active());
        assert_eq!(feed.queued.pictures.load(Relaxed), 2);
        assert_eq!(feed.queued.samples.load(Relaxed), 288_000);
        assert_eq!(feed.queued.blocks.load(Relaxed), 3);
        assert!(feed.queued.overflowed.load(Acquire));
        assert!(!feed.busy());
        // Draining pre-gap blocks frees capacity, but latched overflow blocks any splice.
        for _ in 0..3 {
            let block = rx.recv().unwrap().unwrap();
            feed.queued.blocks.fetch_sub(1, Relaxed);
            feed.queued.samples.fetch_sub(block.pcm.len(), Relaxed);
            if block.frame.is_some() {
                feed.queued.pictures.fetch_sub(1, Relaxed);
            }
        }
        assert_eq!(feed.queued.pictures.load(Relaxed), 0);
        feed.push(4_000_000, Some(&frame), &[2., -2.]);
        assert_eq!(feed.queued.blocks.load(Relaxed), 0);
        assert_eq!(feed.queued.samples.load(Relaxed), 0);
        assert_eq!(feed.queued.pictures.load(Relaxed), 0);
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        feed.finish();
        backup.stop();
    }

    #[test]
    fn overflow_stops_encoder_and_fails_secondary_instead_of_encoding_after_gap() {
        use std::{
            io::ErrorKind,
            net::{Ipv4Addr, TcpListener, UdpSocket},
            time::{Duration, Instant},
        };
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        udp.set_nonblocking(true).unwrap();
        let closed_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = crate::LocalServer::new(closed_port, "unused").unwrap();
        server.secondary = Some(
            studio_stream::Secondary::new(
                &udp.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let (progress, _, owner) = relay::publisher(
            Stream::Server(server).destination(&take.dir),
            &take.dir,
            Some(studio_stream::AacRate::Hz48000),
        );
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let (mut feed, rx) = Feed::channel(progress.clone(), Some(format));
        let pending = feed.queued.clone();
        let invalid = jpeg_frame(&[1, 2, 3], 0);
        let one_second = vec![0.; 96_000];
        feed.push(0, Some(&invalid), &one_second);
        feed.push(1_000_000, None, &one_second);
        feed.push(2_000_000, None, &one_second);
        feed.push(3_000_000, Some(&invalid), &[0., 0.]);
        assert_eq!(progress.read(), StreamStatus::Failed(SLOW));
        assert_eq!(pending.pictures.load(Relaxed), 1);
        feed.finish();
        let outcome = encode(
            rx,
            pending,
            &progress,
            &AtomicBool::new(false),
            Some(format),
            test_config(),
            true,
            owner.unwrap(),
        );
        assert_eq!(outcome, Err(SLOW));
        let start = Instant::now();
        while progress.secondary_active() {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(
            progress.secondary(),
            Some(StreamStatus::Failed(_))
        ));
        assert_eq!(
            udp.recv_from(&mut [0; 2048]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stop_sending_interrupts_both_unanswered_handshakes_without_more_input() {
        use std::{
            io::{ErrorKind, Read},
            net::{Ipv4Addr, TcpListener, UdpSocket},
            time::{Duration, Instant},
        };
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        tcp.set_nonblocking(true).unwrap();
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut server =
            crate::LocalServer::new(tcp.local_addr().unwrap().port(), "unused").unwrap();
        server.secondary = Some(
            studio_stream::Secondary::new(
                &udp.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let (monitor, feed) = Feed::start(
            Stream::Server(server),
            &take.dir,
            Some(Format {
                rate: 48000,
                channels: 2,
            }),
            test_profile(),
        );
        let mut feed = feed.unwrap();
        let mut pattern = crate::portable::picture::Pattern::new();
        feed.push(0, pattern.frame(0).as_ref(), &pilots(0, 4800));
        udp.recv_from(&mut [0; 2048]).expect("SRT induction");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut peer = loop {
            match tcp.accept() {
                Ok((socket, _)) => break socket,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no RTMP connection");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("{e}"),
            }
        };
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.read_exact(&mut [0; 1537]).expect("RTMP C0 and C1");
        let progress = &monitor.progress;
        assert_eq!(progress.read(), StreamStatus::Starting);
        assert!(progress.secondary_active());
        let start = Instant::now();
        progress.stop_sending();
        while !progress.read().finished() || progress.secondary_active() {
            assert!(start.elapsed() < Duration::from_millis(500));
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(progress.read(), StreamStatus::Stopped);
        assert_eq!(progress.secondary(), Some(StreamStatus::Stopped));
        eprintln!(
            "Both unanswered handshakes stopped in {:?}",
            start.elapsed()
        );
        feed.finish();
        let deadline = Instant::now() + Duration::from_secs(2);
        while progress.report_pending() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn primary_failure_preserves_secondary_backup_and_skips_video_promptly() {
        use std::{
            net::{Ipv4Addr, TcpListener, UdpSocket},
            time::{Duration, Instant},
        };
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let closed_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = crate::LocalServer::new(closed_port, "unused").unwrap();
        server.secondary = Some(
            studio_stream::Secondary::new(
                &udp.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let (progress, _, owner) = relay::publisher(
            Stream::Server(server).destination(&take.dir),
            &take.dir,
            Some(studio_stream::AacRate::Hz48000),
        );
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let (mut feed, rx) = Feed::channel(progress.clone(), Some(format));
        let pending = feed.queued.clone();
        // Corrupt JPEG bytes would fail OpenH264 decode if video were ever encoded.
        let invalid = jpeg_frame(&[1, 2, 3], 0);
        feed.push(0, Some(&invalid), &pilots(0, 4800));
        assert_eq!(pending.pictures.load(Relaxed), 1);
        progress.fail("primary unavailable");
        assert!(progress.secondary_active());
        for step in 1..7u64 {
            feed.push(step * 100_000, Some(&invalid), &pilots(step * 4800, 4800));
        }
        // Video-only calls after primary failure must not enqueue or leak pictures.
        feed.push(750_000, Some(&invalid), &[]);
        assert_eq!(pending.pictures.load(Relaxed), 1);
        assert_eq!(pending.blocks.load(Relaxed), 7);
        let worker_pending = pending.clone();
        let worker_progress = progress.clone();
        let owner = owner.unwrap();
        let worker = thread::spawn(move || {
            encode(
                rx,
                worker_pending,
                &worker_progress,
                &AtomicBool::new(false),
                Some(format),
                test_config(),
                true,
                owner,
            )
        });
        let first = udp
            .recv_from(&mut [0; 2048])
            .expect("queued sound starts the secondary handshake");
        // Keep the take open through a real unanswered retry. The worker
        // owns a two-second handshake, so ending on the first datagram
        // would race its full deadline against the two-second close check.
        assert_eq!(udp.recv_from(&mut [0; 2048]).unwrap(), first);
        assert!(progress.secondary_active());
        feed.finish();
        worker.join().unwrap().unwrap();
        assert_eq!(pending.pictures.load(Relaxed), 0);
        assert_eq!(pending.samples.load(Relaxed), 0);
        assert_eq!(pending.blocks.load(Relaxed), 0);
        let start = Instant::now();
        while progress.secondary_active() {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(progress.read(), StreamStatus::Failed("primary unavailable"));
        // The UDP probe never answers the handshake. Finishing a feed with
        // queued music must report the undelivered backup, unlike Stop sending.
        assert_eq!(
            progress.secondary(),
            Some(StreamStatus::Failed(
                "Secondary SRT connection failed. Check the receiver and passphrase."
            ))
        );
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn midstream_primary_failure_drops_video_encoder_and_keeps_backup_audio() {
        use std::{
            net::{Ipv4Addr, TcpListener, UdpSocket},
            time::{Duration, Instant},
        };
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let closed_port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = crate::LocalServer::new(closed_port, "unused").unwrap();
        server.secondary = Some(
            studio_stream::Secondary::new(
                &udp.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let (progress, _, owner) = relay::publisher(
            Stream::Server(server).destination(&take.dir),
            &take.dir,
            Some(studio_stream::AacRate::Hz48000),
        );
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let (mut feed, rx) = Feed::channel(progress.clone(), Some(format));
        let pending = feed.queued.clone();
        let mut pattern = crate::portable::picture::Pattern::new();
        let worker_pending = pending.clone();
        let worker_progress = progress.clone();
        let owner = owner.unwrap();
        let worker = thread::spawn(move || {
            encode(
                rx,
                worker_pending,
                &worker_progress,
                &AtomicBool::new(false),
                Some(format),
                test_config(),
                true,
                owner,
            )
        });
        // Start with a valid frame so OpenH264 is initialised and running.
        feed.push(0, pattern.frame(0).as_ref(), &pilots(0, 4800));
        let first = udp
            .recv_from(&mut [0; 2048])
            .expect("initial audio starts the secondary handshake");
        let wait = Instant::now();
        while pending.blocks.load(Relaxed) > 0 {
            assert!(wait.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        progress.fail("primary unavailable");
        assert!(progress.secondary_active());
        let invalid = jpeg_frame(&[1, 2, 3], 0);
        for step in 1..7u64 {
            feed.push(step * 100_000, Some(&invalid), &pilots(step * 4800, 4800));
        }
        // The same SRT socket must keep trying after the primary fails.
        assert_eq!(udp.recv_from(&mut [0; 2048]).unwrap(), first);
        assert!(progress.secondary_active());
        assert_eq!(pending.pictures.load(Relaxed), 0);
        feed.finish();
        worker.join().unwrap().unwrap();
        assert_eq!(pending.pictures.load(Relaxed), 0);
        assert_eq!(pending.samples.load(Relaxed), 0);
        let start = Instant::now();
        while progress.secondary_active() {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(progress.read(), StreamStatus::Failed(_)));
        // Receiving an initial datagram does not establish an SRT session.
        assert_eq!(
            progress.secondary(),
            Some(StreamStatus::Failed(
                "Secondary SRT connection failed. Check the receiver and passphrase."
            ))
        );
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn pilots(start: u64, frames: u64) -> Vec<f32> {
        let mut samples = Vec::with_capacity(2 * frames as usize);
        for i in start..start + frames {
            let phase = i as f64 * std::f64::consts::TAU / 48000.;
            let gain = if i % 48000 < 4800 { 3. } else { 1. };
            samples.push(((phase * 440.).sin() * gain * 0.25) as f32);
            samples.push(((phase * 880.).sin() * gain * 0.125) as f32);
        }
        samples
    }
}
