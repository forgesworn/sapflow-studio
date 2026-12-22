//! Keep native reads and preview decoding off the audio thread. Slow previews
//! simply skip frames. No microphone samples pass through either worker.
use super::{Frame, Shared, native};
use crate::{ColourSpace, PixelFormat, VideoProfile, convert};
use image::{
    ExtendedColorType, ImageDecoder,
    codecs::jpeg::{JpegDecoder, JpegEncoder},
};
use std::{
    io::Cursor,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub(super) const CAMERA: &str = "Choose a camera that offers the selected video format. Check access and close other camera apps.";
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const LOST: &str = "Camera interrupted. Check the connection and the recording.";

pub(super) fn holding_slate_data(profile: VideoProfile) -> Arc<[u8]> {
    let w = profile.width as usize;
    let h = profile.height as usize;
    let mut rgb = vec![0u8; w * h * 3];
    for (y, row) in rgb.chunks_exact_mut(w * 3).enumerate() {
        let in_band = y >= h * 46 / 100 && y <= h * 54 / 100;
        let in_center = y >= h * 49 / 100 && y <= h * 51 / 100;
        let px: [u8; 3] = if in_center {
            [45, 212, 191]
        } else if in_band {
            [24, 30, 38]
        } else {
            [18, 22, 28]
        };
        for chunk in row.chunks_exact_mut(3) {
            chunk.copy_from_slice(&px);
        }
    }
    let encoded = match profile.pixel_format {
        PixelFormat::Mjpeg => {
            let mut bytes = Vec::new();
            JpegEncoder::new_with_quality(&mut bytes, 88)
                .encode(&rgb, profile.width, profile.height, ExtendedColorType::Rgb8)
                .unwrap();
            bytes
        }
        PixelFormat::Bgra => convert::rgb24_to_bgra(&rgb),
        PixelFormat::Nv12 => {
            convert::rgb24_to_nv12(&rgb, profile.width, profile.height, profile.colour)
        }
        PixelFormat::P010 => {
            convert::rgb24_to_p010(&rgb, profile.width, profile.height, profile.colour)
        }
        PixelFormat::Yuyv => {
            convert::rgb24_to_yuyv(&rgb, profile.width, profile.height, profile.colour)
        }
        PixelFormat::Uyvy => {
            convert::rgb24_to_uyvy(&rgb, profile.width, profile.height, profile.colour)
        }
    };
    Arc::from(encoded)
}

pub(super) fn rgb_sized(bytes: &[u8], expected: (u32, u32)) -> Option<Vec<u8>> {
    let decoder = JpegDecoder::new(Cursor::new(bytes)).ok()?;
    if decoder.dimensions() != expected || decoder.color_type() != image::ColorType::Rgb8 {
        return None;
    }
    let mut rgb = vec![0; (expected.0 as usize) * (expected.1 as usize) * 3];
    decoder.read_image(&mut rgb).ok()?;
    Some(rgb)
}

fn decode(frame: &Frame, colour: ColourSpace) -> Option<Vec<u8>> {
    if frame.pixel_format == PixelFormat::Mjpeg {
        let rgb = rgb_sized(&frame.data, (frame.width, frame.height))?;
        return Some(convert::scale_rgb24_to_rgba(
            &rgb,
            frame.width,
            frame.height,
            640,
            360,
        ));
    }
    convert::frame_to_rgba_preview(
        &frame.data,
        frame.width,
        frame.height,
        frame.pixel_format,
        colour,
        640,
        360,
    )
}

pub(super) fn previews(shared: Shared, colour: ColourSpace) -> mpsc::SyncSender<Frame> {
    let (tx, rx) = mpsc::sync_channel::<Frame>(1);
    thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            let Some(pixels) = decode(&frame, colour) else {
                break;
            };
            let mut state = shared.lock().unwrap();
            state.pixels = pixels;
            state.status.preview += 1;
        }
    });
    tx
}

#[cfg(test)]
static CAMERA_TEARDOWN_WORKERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
struct CameraTeardownPermit(&'static std::sync::atomic::AtomicUsize);

#[cfg(test)]
impl Drop for CameraTeardownPermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
fn retire_camera_bounded<T: Send + 'static>(camera: T, wait: Duration) {
    let permit = CAMERA_TEARDOWN_WORKERS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < 8).then_some(n + 1)
    });
    if permit.is_err() {
        return;
    }
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    let spawned = thread::Builder::new()
        .name("Studio camera teardown".into())
        .spawn(move || {
            let _permit = CameraTeardownPermit(&CAMERA_TEARDOWN_WORKERS);
            drop(camera);
            let _ = tx.send(());
        });
    match spawned {
        Ok(_) => {
            let _ = rx.recv_timeout(wait);
        }
        Err(_) => {
            CAMERA_TEARDOWN_WORKERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct CameraFeed {
    rx: mpsc::Receiver<Frame>,
    cancelled: Arc<AtomicBool>,
    done: Option<mpsc::Receiver<()>>,
    last: Instant,
    started: bool,
}

impl CameraFeed {
    #[cfg(test)]
    pub fn fixture() -> (Self, mpsc::SyncSender<Frame>) {
        let (tx, rx) = mpsc::sync_channel(2);
        (
            Self {
                rx,
                cancelled: Arc::default(),
                done: None,
                last: Instant::now(),
                started: false,
            },
            tx,
        )
    }
    pub fn open(id: String, profile: VideoProfile) -> Self {
        let (tx, rx) = mpsc::sync_channel(2);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        thread::spawn(move || {
            let Some(mut camera) = native::Camera::open(&id, profile) else {
                let _ = done_tx.send(());
                return;
            };
            let mut missed = 0u32;
            while !stop.load(Ordering::Acquire) {
                let mut frame = match camera.read() {
                    Ok(Some(f)) => f,
                    Ok(None) => continue,
                    Err(()) => break,
                };
                let valid = if frame.pixel_format == PixelFormat::Mjpeg {
                    frame.data.starts_with(&[0xff, 0xd8])
                } else {
                    frame.data.len() == frame.pixel_format.buffer_bytes(frame.width, frame.height)
                };
                if !valid {
                    break;
                }
                frame.missed = frame.missed.saturating_add(missed);
                missed = match tx.try_send(frame) {
                    Ok(()) => 0,
                    Err(mpsc::TrySendError::Full(f)) => f.missed.saturating_add(1),
                    Err(_) => break,
                };
            }
            drop(camera);
            let _ = done_tx.send(());
        });
        Self {
            rx,
            cancelled,
            done: Some(done_rx),
            last: Instant::now(),
            started: false,
        }
    }
    pub fn poll(&mut self) -> Result<Option<Frame>, &'static str> {
        match self.rx.try_recv() {
            Ok(frame) => {
                self.started = true;
                self.last = Instant::now();
                Ok(Some(frame))
            }
            Err(mpsc::TryRecvError::Empty) if self.last.elapsed() < Duration::from_secs(4) => {
                Ok(None)
            }
            Err(_) if self.started => Err(LOST),
            Err(_) => Err(CAMERA),
        }
    }
}

impl Drop for CameraFeed {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(done) = self.done.take() {
            let _ = done.recv_timeout(Duration::from_millis(500));
        }
    }
}

// Use the same JPEG preview, bounded movie queue and writer as a camera.
// Only two pictures are needed for a 30 Hz clock with a sync flash.
pub(super) struct Pattern {
    profile: VideoProfile,
    bars: Vec<Arc<[u8]>>,
    flash: Arc<[u8]>,
    next: u64,
}

impl Pattern {
    pub fn reset(&mut self) {
        self.next = 0
    }
    #[cfg(test)]
    pub fn new() -> Self {
        Self::new_for_profile(VideoProfile {
            pixel_format: PixelFormat::Mjpeg,
            ..VideoProfile::HD720P30
        })
    }
    pub fn new_for_profile(profile: VideoProfile) -> Self {
        let w = profile.width;
        let h = profile.height;
        let encode = |colour: bool, mut noise: u32| -> Arc<[u8]> {
            let mut rgb = vec![255u8; (w as usize) * (h as usize) * 3];
            if colour {
                let colours = [
                    [186, 186, 186],
                    [185, 185, 29],
                    [30, 186, 186],
                    [25, 183, 29],
                    [186, 29, 182],
                    [186, 29, 29],
                    [32, 35, 184],
                    [16, 16, 16],
                ];
                let bar_w = (w as usize / 8).max(1);
                for row in rgb.chunks_exact_mut((w as usize) * 3) {
                    for (x, px) in row.chunks_exact_mut(3).enumerate() {
                        let bar = (x / bar_w).min(7);
                        px.copy_from_slice(&colours[bar]);
                    }
                }
            }
            // Optional synthetic motion for the slow uplink check only.
            if noise != 0 {
                let start = ((160 * h as usize) / 720) * (w as usize) * 3;
                let end = (((400 * h as usize) / 720) * (w as usize) * 3).min(rgb.len());
                for byte in &mut rgb[start..end] {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    *byte = noise as u8;
                }
            }
            let encoded = match profile.pixel_format {
                PixelFormat::Mjpeg => {
                    let mut bytes = vec![];
                    JpegEncoder::new_with_quality(&mut bytes, 88)
                        .encode(&rgb, w, h, ExtendedColorType::Rgb8)
                        .unwrap();
                    bytes
                }
                PixelFormat::Bgra => convert::rgb24_to_bgra(&rgb),
                PixelFormat::Nv12 => convert::rgb24_to_nv12(&rgb, w, h, profile.colour),
                PixelFormat::P010 => convert::rgb24_to_p010(&rgb, w, h, profile.colour),
                PixelFormat::Yuyv => convert::rgb24_to_yuyv(&rgb, w, h, profile.colour),
                PixelFormat::Uyvy => convert::rgb24_to_uyvy(&rgb, w, h, profile.colour),
            };
            Arc::from(encoded)
        };
        Self {
            profile,
            bars: if std::env::var_os("STUDIO_STRESS_PATTERN").is_some() {
                (1..=5).map(|seed| encode(true, seed)).collect()
            } else {
                vec![encode(true, 0)]
            },
            flash: encode(false, 0),
            next: 0,
        }
    }
    pub fn frame(&mut self, us: u64) -> Option<Frame> {
        let num = u64::from(self.profile.fps_num.max(1));
        let den = u64::from(self.profile.fps_den.max(1));
        let n = (us * num) / (1_000_000 * den);
        if n < self.next {
            return None;
        }
        let missed = n - self.next;
        self.next = n + 1;
        let cycle = (self.profile.fps().round() as u64).max(1);
        let flash_frames = (cycle / 10).max(1);
        Some(Frame {
            data: if n % cycle < flash_frames {
                self.flash.clone()
            } else {
                self.bars[n as usize % self.bars.len()].clone()
            },
            width: self.profile.width,
            height: self.profile.height,
            pixel_format: self.profile.pixel_format,
            missed: missed as u32,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WedgedCamera(mpsc::Receiver<()>);
    impl Drop for WedgedCamera {
        fn drop(&mut self) {
            let _ = self.0.recv_timeout(Duration::from_secs(5));
        }
    }

    #[test]
    fn wedged_camera_teardown_completes_within_bound() {
        let (tx, rx) = mpsc::channel();
        let start = Instant::now();
        retire_camera_bounded(WedgedCamera(rx), Duration::from_millis(120));
        assert!(start.elapsed() < Duration::from_millis(600));
        let _ = tx.send(());
    }
}
