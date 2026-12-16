//! The WAV owns the audio clock. A bounded, separate movie writer can shed
//! pictures, then retire completely without taking the WAV down with it.
use super::{Frame, Shared, mkv::Movie};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};
use studio_audio::pcm24;

pub(super) const MOVIE: &str = crate::FAILED_MOVIE;
const SHED_AT: usize = 6;
const LIMIT: usize = 128;

struct Block {
    start: u64,
    end: u64,
    jpeg: Option<Arc<[u8]>>,
    pcm: Vec<u8>,
}

pub(super) struct Output {
    tx: Option<mpsc::SyncSender<Block>>,
    worker: Option<thread::JoinHandle<io::Result<()>>>,
    depth: Arc<AtomicUsize>,
}

fn prefer_sound(depth: usize, frame: Option<Frame>, pcm: &[f32]) -> (Option<Arc<[u8]>>, i64) {
    let Some(frame) = frame else { return (None, 0) };
    let dropped = i64::from(frame.missed);
    if depth >= SHED_AT && !pcm.is_empty() {
        (None, dropped + 1)
    } else {
        (Some(frame.jpeg), dropped)
    }
}

impl Output {
    pub fn start(mut movie: Movie, shared: Shared) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Block>(LIMIT);
        let depth = Arc::new(AtomicUsize::new(0));
        let pending = depth.clone();
        let worker = thread::spawn(move || {
            let mut end = 0;
            for block in rx {
                movie.write(
                    block.start,
                    block.jpeg.as_deref().unwrap_or_default(),
                    &block.pcm,
                )?;
                end = block.end;
                if block.jpeg.is_some() {
                    let mut state = shared.lock().unwrap();
                    state.status.frames += 1;
                    state.status.video_bytes = movie.bytes();
                }
                pending.fetch_sub(1, Ordering::Relaxed);
            }
            movie.finish(end)
        });
        Self {
            tx: Some(tx),
            worker: Some(worker),
            depth,
        }
    }

    pub fn push(
        &self,
        start: u64,
        end: u64,
        frame: Option<Frame>,
        samples: &[f32],
    ) -> Result<i64, &'static str> {
        let (jpeg, dropped) = prefer_sound(self.depth.load(Ordering::Relaxed), frame, samples);
        if jpeg.is_none() && samples.is_empty() {
            return Ok(dropped);
        }
        let mut pcm = Vec::new();
        pcm24(samples, &mut pcm);
        self.depth.fetch_add(1, Ordering::Relaxed);
        self.tx
            .as_ref()
            .ok_or(MOVIE)?
            .try_send(Block {
                start,
                end,
                jpeg,
                pcm,
            })
            .map_err(|_| MOVIE)?;
        Ok(dropped)
    }
    pub fn close(&mut self) {
        self.tx = None
    }
    pub fn finish(mut self) -> Result<(), &'static str> {
        self.close();
        self.worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| MOVIE)?
            .map_err(|_| MOVIE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_writer_preserves_every_sound_block() {
        use crate::{Take, portable::picture::Pattern};
        use std::{env, fs, path::PathBuf};
        use studio_audio::{Format, WavWriter};
        let export = env::var_os("STUDIO_MKV_PRESSURE_CHECK").map(PathBuf::from);
        let take = Take::new(&export.clone().unwrap_or_else(env::temp_dir), true).unwrap();
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let mut wav = WavWriter::new(&take.dir, format).unwrap();
        let shared = Shared::default();
        let out = Output::start(Movie::new(&take.dir, Some(format)).unwrap(), shared.clone());
        let mut pattern = Pattern::new();
        // Block the movie worker at its first progress update until every
        // sound block has been accepted. The microphone path must never wait.
        let guard = shared.lock().unwrap();
        let mut skipped = 0;
        for n in 0..24 {
            let us = (n * 1_000_000u64).div_ceil(30);
            let end = ((n + 1) * 1_000_000u64).div_ceil(30);
            let v = (n + 1) as f32 / 32.;
            let samples = [v, -v].repeat(1600);
            wav.write(&samples).unwrap();
            skipped += out.push(us, end, pattern.frame(us), &samples).unwrap();
        }
        drop(guard);
        wav.checkpoint().unwrap();
        drop(wav);
        out.finish().unwrap();
        let frames = shared.lock().unwrap().status.frames;
        let dir = take.dir.clone();
        drop(take);
        let bytes = fs::metadata(dir.join("Audio-001.wav")).unwrap().len();
        if export.is_none() {
            fs::remove_dir_all(dir).unwrap();
        }
        assert_eq!(bytes, 60 + 24 * 1600 * 6);
        assert_eq!(frames, SHED_AT as i64);
        assert_eq!(frames + skipped, 24);
    }

    #[test]
    fn shed_only_the_picture_when_a_sound_block_is_waiting() {
        let frame = || {
            Some(Frame {
                jpeg: Arc::from([0u8; 3]),
                missed: 2,
            })
        };
        assert_eq!(prefer_sound(SHED_AT, frame(), &[0.2, -0.3]), (None, 3));
        assert!(prefer_sound(SHED_AT - 1, frame(), &[0.2, -0.3]).0.is_some());
        assert!(prefer_sound(SHED_AT, frame(), &[]).0.is_some());
    }
}
