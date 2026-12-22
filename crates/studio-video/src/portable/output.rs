//! The WAV owns the audio clock. A bounded, separate movie writer can shed
//! pictures, then retire completely without taking the WAV down with it.
use super::{
    Frame, Shared,
    codecs::{frame_to_hw_planes, open_archive_encoder},
    mkv::{EncodedTrack, Movie},
};
use crate::VideoProfile;
use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};
use studio_audio::pcm24;
use studio_stream::Packet;

pub(super) const MOVIE: &str = crate::FAILED_MOVIE;
const SHED_AT: usize = 6;
const LIMIT: usize = 128;

struct Block {
    start: u64,
    end: u64,
    video: Option<Frame>,
    pcm: Vec<u8>,
}

pub(super) struct Output {
    tx: Option<mpsc::SyncSender<Block>>,
    worker: Option<thread::JoinHandle<io::Result<()>>>,
    mirror: Option<mpsc::SyncSender<Block>>,
    mirror_worker: Option<thread::JoinHandle<()>>,
    depth: Arc<AtomicUsize>,
}

fn prefer_sound(depth: usize, frame: Option<Frame>, pcm: &[f32]) -> (Option<Frame>, i64) {
    let Some(frame) = frame else { return (None, 0) };
    let dropped = i64::from(frame.missed);
    if depth >= SHED_AT && !pcm.is_empty() {
        (None, dropped + 1)
    } else {
        (Some(frame), dropped)
    }
}

#[derive(Clone)]
struct EncodedMirrorVideo {
    data: Arc<[u8]>,
    keyframe: bool,
    config: Option<Arc<[u8]>>,
    is_hevc: bool,
}

struct MirrorSample {
    start: u64,
    end: u64,
    video: Option<EncodedMirrorVideo>,
    pcm: Vec<u8>,
}

fn open_encoded_part(
    dir: &Path,
    format: Option<studio_audio::Format>,
    profile: VideoProfile,
    part_max: u64,
    av_sync_offset_ms: i32,
    is_hevc: bool,
    codec_private: &[u8],
) -> io::Result<Option<Movie>> {
    let track = EncodedTrack {
        is_hevc,
        codec_private: codec_private.to_vec(),
    };
    Movie::new_encoded_with_sync(dir, format, profile, track, part_max, av_sync_offset_ms).map(Some)
}

fn run_raw_loop(
    rx: mpsc::Receiver<Block>,
    mut movie: Movie,
    mut mirror: Option<mpsc::SyncSender<Block>>,
    mirror_worker: Option<thread::JoinHandle<()>>,
    shared: Shared,
    pending: Arc<AtomicUsize>,
) -> io::Result<()> {
    let mut end = 0;
    for block in rx {
        let has_video = block.video.is_some();
        movie.write(
            block.start,
            block.video.as_ref().map_or(&[][..], |f| f.data.as_ref()),
            &block.pcm,
        )?;
        end = block.end;
        if let Some(mtx) = &mirror
            && mtx.try_send(block).is_err()
        {
            mirror = None;
        }
        if has_video {
            let mut state = shared.lock().unwrap();
            state.status.frames += 1;
            state.status.video_bytes = movie.bytes();
        }
        pending.fetch_sub(1, Ordering::Relaxed);
    }
    drop(mirror);
    if let Some(handle) = mirror_worker {
        let _ = handle.join();
    }
    movie.finish(end)
}

impl Output {
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_archive(
        dir: &Path,
        mirror_dir: Option<&Path>,
        format: Option<studio_audio::Format>,
        profile: VideoProfile,
        config: crate::RecordConfig,
        shared: Shared,
    ) -> Result<Self, &'static str> {
        let part_max = config.effective_part_max_bytes();
        let (tx, rx) = mpsc::sync_channel::<Block>(LIMIT);
        let depth = Arc::new(AtomicUsize::new(0));
        let pending = depth.clone();
        let dir = dir.to_path_buf();
        let mirror_dir = mirror_dir.map(Path::to_path_buf);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), &'static str>>(1);

        let worker = thread::spawn(move || {
            if let Some(mut hw) = open_archive_encoder(profile, config) {
                shared.lock().unwrap().status.hardware = true;
                let (mirror_tx, mirror_rx) = if mirror_dir.is_some() {
                    let (mtx, mrx) = mpsc::sync_channel::<MirrorSample>(32);
                    (Some(mtx), Some(mrx))
                } else {
                    (None, None)
                };
                let mirror_worker = mirror_dir.as_deref().zip(mirror_rx).map(|(mdir, mrx)| {
                    let mdir = mdir.to_path_buf();
                    let sync_ms = config.av_sync_offset_ms;
                    thread::spawn(move || {
                        let mut m_movie: Option<Movie> = None;
                        let mut pre_pcm: Vec<(u64, Vec<u8>)> = Vec::new();
                        let mut end = 0;
                        for sample in mrx {
                            if let Some(vid) = sample.video {
                                if m_movie.is_none() {
                                    let Some(cfg) = vid.config else { continue };
                                    match open_encoded_part(
                                        &mdir,
                                        format,
                                        profile,
                                        part_max,
                                        sync_ms,
                                        vid.is_hevc,
                                        &cfg,
                                    ) {
                                        Ok(Some(mut m)) => {
                                            for (t, p) in pre_pcm.drain(..) {
                                                if m.write_sample(t, &[], false, &p).is_err() {
                                                    return;
                                                }
                                            }
                                            m_movie = Some(m);
                                        }
                                        Ok(None) => continue,
                                        Err(_) => return,
                                    }
                                }
                                if m_movie
                                    .as_mut()
                                    .unwrap()
                                    .write_sample(
                                        sample.start,
                                        &vid.data,
                                        vid.keyframe,
                                        &sample.pcm,
                                    )
                                    .is_err()
                                {
                                    return;
                                }
                            } else if let Some(m) = m_movie.as_mut() {
                                if m.write_sample(sample.start, &[], false, &sample.pcm)
                                    .is_err()
                                {
                                    return;
                                }
                            } else if !sample.pcm.is_empty() && pre_pcm.len() < 64 {
                                pre_pcm.push((sample.start, sample.pcm));
                            }
                            end = sample.end;
                        }
                        if let Some(m) = m_movie {
                            let _ = m.finish(end);
                        }
                    })
                });
                let _ = ready_tx.send(Ok(()));
                let mut movie: Option<Movie> = None;
                let mut pre_pcm: Vec<(u64, Vec<u8>)> = Vec::new();
                let mut end = 0;
                let mut force_key = true;
                let is_10bit = config.codec.is_10bit();
                let sync_us = i128::from(config.av_sync_offset_ms) * 1000;
                let mut mirror_sender = mirror_tx;
                for block in rx {
                    let video_in_range = i128::from(block.start) + sync_us >= 0;
                    let encoded =
                        block
                            .video
                            .as_ref()
                            .filter(|_| video_in_range)
                            .and_then(|frame| {
                                let planes = frame_to_hw_planes(
                                    frame,
                                    profile.width,
                                    profile.height,
                                    is_10bit,
                                    profile.colour,
                                )?;
                                hw.encode(&planes, block.start / 1000, force_key, 0)
                                    .ok()
                                    .flatten()
                            });
                    let packed = encoded.and_then(|pkt| match pkt {
                        Packet::Picture { data, avcc } => Some(EncodedMirrorVideo {
                            data: Arc::<[u8]>::from(data),
                            keyframe: avcc.is_some(),
                            config: avcc.map(Arc::<[u8]>::from),
                            is_hevc: false,
                        }),
                        Packet::HevcPicture { data, hvcc } => Some(EncodedMirrorVideo {
                            data: Arc::<[u8]>::from(data),
                            keyframe: hvcc.is_some(),
                            config: hvcc.map(Arc::<[u8]>::from),
                            is_hevc: true,
                        }),
                        Packet::Sound(_) => None,
                    });
                    if let Some(vid) = packed.as_ref()
                        && let Some(cfg) = vid.config.as_deref()
                    {
                        force_key = false;
                        if movie.is_none() {
                            movie = open_encoded_part(
                                &dir,
                                format,
                                profile,
                                part_max,
                                config.av_sync_offset_ms,
                                vid.is_hevc,
                                cfg,
                            )?;
                            if let Some(m) = movie.as_mut() {
                                for (t, p) in pre_pcm.drain(..) {
                                    m.write_sample(t, &[], false, &p)?;
                                }
                            }
                        }
                    }
                    if let Some(mtx) = &mirror_sender
                        && mtx
                            .try_send(MirrorSample {
                                start: block.start,
                                end: block.end,
                                video: packed.clone(),
                                pcm: block.pcm.clone(),
                            })
                            .is_err()
                    {
                        mirror_sender = None;
                    }
                    if let Some(m) = movie.as_mut() {
                        if let Some(vid) = packed {
                            m.write_sample(block.start, &vid.data, vid.keyframe, &block.pcm)?;
                            let mut state = shared.lock().unwrap();
                            state.status.frames += 1;
                            state.status.video_bytes = m.bytes();
                        } else if !block.pcm.is_empty() {
                            m.write_sample(block.start, &[], false, &block.pcm)?;
                        }
                    } else if !block.pcm.is_empty() && pre_pcm.len() < 64 {
                        pre_pcm.push((block.start, block.pcm));
                    }
                    end = block.end;
                    pending.fetch_sub(1, Ordering::Relaxed);
                }
                drop(mirror_sender);
                if let Some(handle) = mirror_worker {
                    let _ = handle.join();
                }
                return match movie {
                    Some(m) => m.finish(end),
                    None => Err(io::ErrorKind::UnexpectedEof.into()),
                };
            }

            let movie = match Movie::new_with_sync(
                &dir,
                format,
                profile,
                part_max,
                config.av_sync_offset_ms,
            ) {
                Ok(m) => m,
                Err(e) => {
                    let _ = ready_tx.send(Err(MOVIE));
                    return Err(e);
                }
            };
            let mirror_movie = mirror_dir.as_deref().and_then(|d| {
                Movie::new_with_sync(d, format, profile, part_max, config.av_sync_offset_ms).ok()
            });
            let (mirror_tx, mirror_worker) = match mirror_movie {
                Some(mut m) => {
                    let (mtx, mrx) = mpsc::sync_channel::<Block>(32);
                    let handle = thread::spawn(move || {
                        let mut end = 0;
                        for block in mrx {
                            if m.write(
                                block.start,
                                block.video.as_ref().map_or(&[][..], |f| f.data.as_ref()),
                                &block.pcm,
                            )
                            .is_err()
                            {
                                return;
                            }
                            end = block.end;
                        }
                        let _ = m.finish(end);
                    });
                    (Some(mtx), Some(handle))
                }
                None => (None, None),
            };
            let _ = ready_tx.send(Ok(()));
            run_raw_loop(rx, movie, mirror_tx, mirror_worker, shared, pending)
        });

        ready_rx.recv().map_err(|_| MOVIE)??;
        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            mirror: None,
            mirror_worker: None,
            depth,
        })
    }

    #[cfg(test)]
    pub fn start(mut movie: Movie, mirror_movie: Option<Movie>, shared: Shared) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Block>(LIMIT);
        let depth = Arc::new(AtomicUsize::new(0));
        let pending = depth.clone();
        let worker = thread::spawn(move || {
            let mut end = 0;
            for block in rx {
                let has_video = block.video.is_some();
                movie.write(
                    block.start,
                    block.video.as_ref().map_or(&[][..], |f| f.data.as_ref()),
                    &block.pcm,
                )?;
                end = block.end;
                if has_video {
                    let mut state = shared.lock().unwrap();
                    state.status.frames += 1;
                    state.status.video_bytes = movie.bytes();
                }
                pending.fetch_sub(1, Ordering::Relaxed);
            }
            movie.finish(end)
        });
        let (mirror, mirror_worker) = match mirror_movie {
            Some(mut m) => {
                let (mtx, mrx) = mpsc::sync_channel::<Block>(32);
                let handle = thread::spawn(move || {
                    let mut end = 0;
                    for block in mrx {
                        if m.write(
                            block.start,
                            block.video.as_ref().map_or(&[][..], |f| f.data.as_ref()),
                            &block.pcm,
                        )
                        .is_err()
                        {
                            return;
                        }
                        end = block.end;
                    }
                    let _ = m.finish(end);
                });
                (Some(mtx), Some(handle))
            }
            None => (None, None),
        };
        Self {
            tx: Some(tx),
            worker: Some(worker),
            mirror,
            mirror_worker,
            depth,
        }
    }

    pub fn push(
        &mut self,
        start: u64,
        end: u64,
        frame: Option<Frame>,
        samples: &[f32],
    ) -> Result<i64, &'static str> {
        let (video, dropped) = prefer_sound(self.depth.load(Ordering::Relaxed), frame, samples);
        if video.is_none() && samples.is_empty() {
            return Ok(dropped);
        }
        let mut pcm = Vec::new();
        pcm24(samples, &mut pcm);
        if let Some(mtx) = &self.mirror
            && mtx
                .try_send(Block {
                    start,
                    end,
                    video: video.clone(),
                    pcm: pcm.clone(),
                })
                .is_err()
        {
            self.mirror = None;
        }
        self.depth.fetch_add(1, Ordering::Relaxed);
        self.tx
            .as_ref()
            .ok_or(MOVIE)?
            .try_send(Block {
                start,
                end,
                video,
                pcm,
            })
            .map_err(|_| MOVIE)?;
        Ok(dropped)
    }
    pub fn close(&mut self) {
        self.tx = None;
        self.mirror = None;
    }
    pub fn finish(mut self) -> Result<(), &'static str> {
        self.close();
        if let Some(mirror) = self.mirror_worker.take() {
            let _ = mirror.join();
        }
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
        use crate::{PixelFormat, Take, VideoProfile, portable::picture::Pattern};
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
        let profile = VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        };
        let mut out = Output::start(
            Movie::new(&take.dir, Some(format), profile).unwrap(),
            None,
            shared.clone(),
        );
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
                data: Arc::from([0u8; 3]),
                width: 1280,
                height: 720,
                pixel_format: crate::PixelFormat::Mjpeg,
                missed: 2,
            })
        };
        assert_eq!(prefer_sound(SHED_AT, frame(), &[0.2, -0.3]), (None, 3));
        assert!(prefer_sound(SHED_AT - 1, frame(), &[0.2, -0.3]).0.is_some());
        assert!(prefer_sound(SHED_AT, frame(), &[]).0.is_some());
    }
}
