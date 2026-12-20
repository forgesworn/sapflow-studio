//! A bounded hand-off from capture to compression, upstream of the network
//! queue. Under CPU load discard pictures before spending time decoding them.
use super::{
    Frame,
    codecs::{Music, Picture},
};
use crate::{Stream, StreamStatus, relay};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
};
use studio_audio::Format;
use studio_stream::{Packet, Progress, Result, VideoBudget};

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
        if newer && self.backlog_ms() >= 100 && last.is_some_and(|t| ms - t < REFRESH_MS) {
            self.skipped.fetch_add(1, Relaxed);
            return false;
        }
        true
    }
}

pub(super) struct Monitor {
    queued: Arc<Load>,
    pub progress: Progress,
    pub rate: Option<Arc<AtomicU32>>,
}

impl Monitor {
    pub fn skipped(&self) -> u64 {
        self.queued.skipped.load(Relaxed) as u64
    }
}

struct Block {
    ms: u64,
    jpeg: Option<Arc<[u8]>>,
    pcm: Vec<f32>,
}

pub(super) struct Feed {
    tx: mpsc::SyncSender<Option<Block>>,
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
                tx,
                queued,
                progress,
                last: None,
            },
            rx,
        )
    }

    pub fn start(stream: Stream, dir: &Path, format: Option<Format>) -> (Monitor, Option<Self>) {
        let external = !matches!(stream, Stream::Rehearsal);
        let audio = format.map(|f| {
            studio_stream::AacRate::from_hz(f.rate).expect("validated before opening take")
        });
        let (progress, rate, owner) = relay::publisher(stream.destination(dir), audio);
        let (feed, rx) = Self::channel(progress.clone(), format);
        let monitor = Monitor {
            queued: feed.queued.clone(),
            progress: progress.clone(),
            rate: external.then_some(rate),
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
                let run = || encode(rx, pending, &indicator, format, external, owner);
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

    pub fn busy(&self) -> bool {
        self.queued.backlog_ms() >= 50 && !self.progress.read().finished()
    }

    pub fn push(&mut self, us: u64, frame: Option<&Frame>, pcm: &[f32]) {
        let status = self.progress.read();
        if status.finished() && !self.progress.secondary_active() {
            return;
        }
        let ms = us / 1000;
        let depth = self.queued.blocks.load(Relaxed);
        // Keep a low cadence during a stall so Sapflow can advance both
        // tracks. Bound retained pictures independently of the PCM backlog.
        let jpeg = frame
            .filter(|_| {
                self.queued.pictures.load(Relaxed) < PICTURES
                    && accept_picture(self.last, ms, depth, self.queued.backlog_ms())
            })
            .map(|f| {
                self.queued.pictures.fetch_add(1, Relaxed);
                self.last = Some(ms);
                f.jpeg.clone()
            });
        if frame.is_some() && jpeg.is_none() {
            self.queued.skipped.fetch_add(1, Relaxed);
        }
        if jpeg.is_none() && pcm.is_empty() {
            return;
        }
        // One producer. Only the consumer can reduce either count between
        // this check and the enqueue. Never skip PCM and splice over a gap.
        if depth >= DEPTH
            || self.queued.samples.load(Relaxed) + pcm.len()
                > SOUND_SECONDS * self.queued.samples_per_second
        {
            self.progress.fail(SLOW);
            return;
        }
        self.queued.samples.fetch_add(pcm.len(), Relaxed);
        self.queued.blocks.fetch_add(1, Relaxed);
        if self
            .tx
            .try_send(Some(Block {
                ms,
                jpeg,
                pcm: pcm.to_vec(),
            }))
            .is_err()
        {
            self.progress.fail(SLOW);
        }
    }

    pub fn finish(self) {
        if self.tx.try_send(None).is_err() {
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
    picture: &mut Picture,
    ms: u64,
    data: Packet,
) -> Result<()> {
    if let Some(held) = picture.hold(ms)? {
        sender.offer(ms, held)?;
    }
    sender.offer(ms, data).map(drop)
}

fn encode(
    rx: mpsc::Receiver<Option<Block>>,
    pending: Arc<Load>,
    progress: &Progress,
    format: Option<Format>,
    external: bool,
    mut sender: relay::Owner,
) -> Result<()> {
    let mut rate = VideoBudget::default().target();
    let mut sound = format.map(Music::new).transpose()?;
    let mut picture = Picture::new(rate)?;
    let lead = sound.as_ref().map_or(0, Music::lead_ms);
    let mut last_refresh = None;
    while let Ok(block) = rx.recv() {
        let state = progress.read();
        if state.finished() && !progress.secondary_active() {
            return Ok(());
        }
        if state == StreamStatus::Stopping {
            sender.end();
            return Ok(());
        }
        let Some(block) = block else {
            if let Some(sound) = &mut sound {
                sound.finish(|ms, data| offer_sound(&mut sender, &mut picture, ms, data))?;
            }
            sender.end();
            return Ok(());
        };
        pending.blocks.fetch_sub(1, Relaxed);
        pending.samples.fetch_sub(block.pcm.len(), Relaxed);
        if sender.take_keyframe_request() {
            picture.request_keyframe();
        }
        // A delayed input callback can supply more than a second of sound.
        // Offer the picture at the start of that block before advancing AAC.
        if let Some(jpeg) = block.jpeg
            && pending.take_picture(last_refresh, block.ms)
        {
            // Hold the opening picture through AAC priming. Anchor a camera
            // that supplied its first JPEG slightly late to the WAV start.
            let ms = if last_refresh.is_none() && !picture.has_started() {
                0
            } else {
                block.ms + lead
            };
            if let Some(data) = picture.encode(&jpeg, ms, rate)? {
                last_refresh = Some(block.ms);
                let target = sender.offer(ms, data)?;
                if external {
                    rate = target;
                }
            } else {
                pending.skipped.fetch_add(1, Relaxed);
            }
        }
        if let Some(sound) = &mut sound {
            sound.push(&block.pcm, |ms, data| {
                offer_sound(&mut sender, &mut picture, ms, data)
            })?;
        }
    }
    Err(INTERRUPTED)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let frame = Frame {
            jpeg: Arc::from([123]),
            missed: 0,
        };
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
            count += usize::from(block.jpeg.is_some());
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
            Some(studio_stream::AacRate::Hz48000),
        );
        encode(
            rx,
            pending.clone(),
            &status,
            Some(format),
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
