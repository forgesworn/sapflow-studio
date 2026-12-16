//! Keep native reads and preview decoding off the audio thread. Slow previews
//! simply skip frames. No microphone samples pass through either worker.
use super::{Frame, Shared, native};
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

pub(super) const CAMERA: &str =
    "Choose a camera that offers 1280 × 720 MJPEG. Check access and close other camera apps.";
pub(super) const LOST: &str = "Camera interrupted. Check the connection and the recording.";

pub(super) fn rgb(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoder = JpegDecoder::new(Cursor::new(bytes)).ok()?;
    if decoder.dimensions() != (1280, 720) || decoder.color_type() != image::ColorType::Rgb8 {
        return None;
    }
    let mut rgb = vec![0; 1280 * 720 * 3];
    decoder.read_image(&mut rgb).ok()?;
    Some(rgb)
}

fn decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let rgb = rgb(bytes)?;
    let mut preview = Vec::with_capacity(crate::PREVIEW_BYTES);
    for row in rgb.chunks_exact(1280 * 3).step_by(2) {
        for pixel in row.chunks_exact(6) {
            preview.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
        }
    }
    Some(preview)
}

pub(super) fn previews(shared: Shared) -> mpsc::SyncSender<Arc<[u8]>> {
    let (tx, rx) = mpsc::sync_channel::<Arc<[u8]>>(1);
    thread::spawn(move || {
        while let Ok(frame) = rx.recv() {
            let Some(pixels) = decode(&frame) else { break };
            let mut state = shared.lock().unwrap();
            state.pixels = pixels;
            state.status.preview += 1;
        }
    });
    tx
}

pub(super) struct CameraFeed {
    rx: mpsc::Receiver<Frame>,
    cancelled: Arc<AtomicBool>,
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
                last: Instant::now(),
                started: false,
            },
            tx,
        )
    }
    pub fn open(id: String) -> Self {
        let (tx, rx) = mpsc::sync_channel(2);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        thread::spawn(move || {
            let Some(mut camera) = native::Camera::open(&id) else {
                return;
            };
            let mut missed = 0u32;
            while !stop.load(Ordering::Acquire) {
                let mut frame = match camera.read() {
                    Ok(Some(f)) => f,
                    Ok(None) => continue,
                    Err(()) => break,
                };
                if !frame.jpeg.starts_with(&[0xff, 0xd8]) {
                    break;
                }
                frame.missed = frame.missed.saturating_add(missed);
                missed = match tx.try_send(frame) {
                    Ok(()) => 0,
                    Err(mpsc::TrySendError::Full(f)) => f.missed.saturating_add(1),
                    Err(_) => break,
                };
            }
        });
        Self {
            rx,
            cancelled,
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
        self.cancelled.store(true, Ordering::Release)
    }
}

// Use the same JPEG preview, bounded movie queue and writer as a camera.
// Only two pictures are needed for a 30 Hz clock with a sync flash.
pub(super) struct Pattern {
    bars: Vec<Arc<[u8]>>,
    flash: Arc<[u8]>,
    next: u64,
}

impl Pattern {
    pub fn reset(&mut self) {
        self.next = 0
    }
    pub fn new() -> Self {
        let encode = |colour: bool, mut noise: u32| {
            let mut rgb = vec![255u8; 1280 * 720 * 3];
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
                for row in rgb.chunks_exact_mut(1280 * 3) {
                    for (bar, colour) in row.chunks_exact_mut(160 * 3).zip(colours) {
                        for pixel in bar.chunks_exact_mut(3) {
                            pixel.copy_from_slice(&colour);
                        }
                    }
                }
            }
            // Optional synthetic motion for the slow uplink check only.
            if noise != 0 {
                for byte in &mut rgb[160 * 1280 * 3..400 * 1280 * 3] {
                    noise ^= noise << 13;
                    noise ^= noise >> 17;
                    noise ^= noise << 5;
                    *byte = noise as u8;
                }
            }
            let mut bytes = vec![];
            JpegEncoder::new_with_quality(&mut bytes, 88)
                .encode(&rgb, 1280, 720, ExtendedColorType::Rgb8)
                .unwrap();
            Arc::from(bytes)
        };
        Self {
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
        let n = us * 30 / 1_000_000;
        if n < self.next {
            return None;
        }
        let missed = n - self.next;
        self.next = n + 1;
        Some(Frame {
            jpeg: if n % 30 < 3 {
                self.flash.clone()
            } else {
                self.bars[n as usize % self.bars.len()].clone()
            },
            missed: missed as u32,
        })
    }
}
