//! Media Foundation in a dedicated MTA. An async reader allows the worker
//! to release a camera even when a driver stops delivering pictures.
use super::{Device, Frame, MAX_VIDEO_FRAME};
use crate::{PixelFormat, VideoProfile};
use std::{
    ptr, slice,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
use windows::Win32::{Media::MediaFoundation::*, System::Com::*};
use windows_core::{GUID, HRESULT, Ref, Result as ComResult, implement};

struct Runtime;
impl Runtime {
    fn start() -> Option<Self> {
        // SAFETY: each runtime is confined to one new worker thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
                CoUninitialize();
                return None;
            }
        }
        Some(Self)
    }

    fn sources(&self) -> Option<Vec<IMFActivate>> {
        let attrs = attributes()?;
        let mut ptr = ptr::null_mut();
        let mut count = 0;
        // SAFETY: MF supplies count COM interface slots in a CoTaskMem block.
        // Move each owned interface out before releasing only the pointer array.
        unsafe {
            attrs
                .SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
                .ok()?;
            MFEnumDeviceSources(&attrs, &mut ptr, &mut count).ok()?;
            if ptr.is_null() {
                return Some(vec![]);
            }
            let sources = slice::from_raw_parts_mut(ptr, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            CoTaskMemFree(Some(ptr.cast()));
            Some(sources)
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: balances successful startup after releasing COM objects.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize()
        }
    }
}

fn attributes() -> Option<IMFAttributes> {
    let mut attrs = None;
    // SAFETY: out parameter is an initialised, owned Option.
    unsafe { MFCreateAttributes(&mut attrs, 1).ok()? };
    attrs
}

fn property(source: &IMFActivate, key: &GUID) -> Option<String> {
    // SAFETY: the binding supplies the size of our writable UTF-16 buffer.
    unsafe {
        let len = source.GetStringLength(key).ok()? as usize;
        let mut buf = vec![0; len + 1];
        source.GetString(key, &mut buf, None).ok()?;
        String::from_utf16(&buf[..len]).ok()
    }
}

fn id(source: &IMFActivate) -> Option<String> {
    property(
        source,
        &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
    )
}

pub(super) fn devices() -> Vec<Device> {
    std::thread::spawn(|| {
        let runtime = Runtime::start()?;
        Some(
            runtime
                .sources()?
                .into_iter()
                .filter_map(|source| {
                    Some(Device::camera(
                        property(&source, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)?,
                        id(&source)?,
                    ))
                })
                .collect::<Vec<_>>(),
        )
    })
    .join()
    .ok()
    .flatten()
    .unwrap_or_default()
}

fn tighten_frame(
    raw: &[u8],
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    stride: i32,
) -> Result<Arc<[u8]>, ()> {
    if pixel_format == PixelFormat::Mjpeg {
        return Ok(Arc::from(raw));
    }
    let w = width as usize;
    let h = height as usize;
    let expected = pixel_format.buffer_bytes(width, height);
    let (row_bytes, rows) = match pixel_format {
        PixelFormat::Nv12 => (w, h + h / 2),
        PixelFormat::P010 => (w * 2, h + h / 2),
        PixelFormat::Yuyv | PixelFormat::Uyvy => (w * 2, h),
        PixelFormat::Bgra => (w * 4, h),
        PixelFormat::Mjpeg => unreachable!(),
    };
    let abs_stride = stride.unsigned_abs() as usize;
    let bottom_up = stride < 0;
    if (abs_stride == 0 || abs_stride <= row_bytes) && !bottom_up {
        if raw.len() < expected {
            return Err(());
        }
        return Ok(Arc::from(&raw[..expected]));
    }
    let step = abs_stride.max(row_bytes);
    if raw.len() < step * (rows - 1) + row_bytes {
        return Err(());
    }
    let mut tight = Vec::with_capacity(expected);
    if bottom_up
        && matches!(
            pixel_format,
            PixelFormat::Bgra | PixelFormat::Yuyv | PixelFormat::Uyvy
        )
    {
        for row in (0..rows).rev() {
            let start = row * step;
            tight.extend_from_slice(&raw[start..start + row_bytes]);
        }
    } else {
        for row in 0..rows {
            let start = row * step;
            tight.extend_from_slice(&raw[start..start + row_bytes]);
        }
    }
    Ok(tight.into())
}

fn copy_frame(
    sample: &IMFSample,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    stride: i32,
) -> Result<Arc<[u8]>, ()> {
    // SAFETY: keep the buffer locked for the bounded copy only. Do not
    // transfer the sample, COM pointer or its backing storage to another thread.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|_| ())?;
        let mut bytes = ptr::null_mut();
        let mut length = 0;
        buffer
            .Lock(&mut bytes, None, Some(&mut length))
            .map_err(|_| ())?;
        let frame = if !bytes.is_null() && (1..=MAX_VIDEO_FRAME).contains(&(length as usize)) {
            let raw = slice::from_raw_parts(bytes, length as usize);
            tighten_frame(raw, width, height, pixel_format, stride)
        } else {
            Err(())
        };
        buffer.Unlock().map_err(|_| ())?;
        frame
    }
}

#[implement(IMFSourceReaderCallback)]
struct Callback {
    tx: mpsc::SyncSender<Result<Option<Arc<[u8]>>, ()>>,
    cancelled: Arc<AtomicBool>,
    flushed: mpsc::SyncSender<()>,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    stride: i32,
}

#[allow(non_snake_case)]
impl IMFSourceReaderCallback_Impl for Callback_Impl {
    fn OnReadSample(
        &self,
        status: HRESULT,
        _: u32,
        flags: u32,
        _: i64,
        sample: Ref<IMFSample>,
    ) -> ComResult<()> {
        if self.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }
        let stop = MF_SOURCE_READERF_ERROR.0
            | MF_SOURCE_READERF_ENDOFSTREAM.0
            | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0;
        let result = if status.is_err() || flags & stop as u32 != 0 {
            Err(())
        } else {
            sample
                .as_ref()
                .map(|s| copy_frame(s, self.width, self.height, self.pixel_format, self.stride))
                .transpose()
        };
        let _ = self.tx.try_send(result);
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> ComResult<()> {
        let _ = self.flushed.try_send(());
        Ok(())
    }
    fn OnEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> ComResult<()> {
        Ok(())
    }
}

struct Active(IMFActivate);
impl Drop for Active {
    fn drop(&mut self) {
        // SAFETY: a successful activation belongs exclusively to this worker.
        unsafe {
            let _ = self.0.ShutdownObject();
        }
    }
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn subtype_to_pixel_format(subtype: GUID) -> Option<PixelFormat> {
    if subtype == MFVideoFormat_NV12 {
        Some(PixelFormat::Nv12)
    } else if subtype == MFVideoFormat_P010 {
        Some(PixelFormat::P010)
    } else if subtype == MFVideoFormat_YUY2 {
        Some(PixelFormat::Yuyv)
    } else if subtype == MFVideoFormat_UYVY {
        Some(PixelFormat::Uyvy)
    } else if subtype == MFVideoFormat_MJPG {
        Some(PixelFormat::Mjpeg)
    } else if subtype == MFVideoFormat_RGB32 {
        Some(PixelFormat::Bgra)
    } else {
        None
    }
}

fn format_priority(requested: PixelFormat, candidate: PixelFormat) -> Option<u8> {
    if requested == PixelFormat::P010 {
        return (candidate == PixelFormat::P010).then_some(0);
    }
    if candidate == requested {
        return Some(0);
    }
    match candidate {
        PixelFormat::Nv12 => Some(1),
        PixelFormat::Yuyv => Some(2),
        PixelFormat::Uyvy => Some(3),
        PixelFormat::Mjpeg => Some(4),
        PixelFormat::Bgra => Some(5),
        PixelFormat::P010 => None,
    }
}

pub(super) struct Camera {
    reader: IMFSourceReader,
    _device: Active,
    _runtime: Runtime,
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    pending: bool,
    cancelled: Arc<AtomicBool>,
    flush_rx: mpsc::Receiver<()>,
    rx: mpsc::Receiver<Result<Option<Arc<[u8]>>, ()>>,
}

impl Camera {
    pub fn open(selected: &str, profile: VideoProfile) -> Option<Self> {
        let runtime = Runtime::start()?;
        let source = runtime
            .sources()?
            .into_iter()
            .find(|s| id(s).as_deref() == Some(selected))?;
        let (tx, rx) = mpsc::sync_channel(1);
        let (flushed, flush_rx) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let attrs = attributes()?;
        // SAFETY: all objects stay in the MTA and the reader retains the
        // callback. Only activate the exact symbolic link selected by the user.
        unsafe {
            let media: IMFMediaSource = source.ActivateObject().ok()?;
            let device = Active(source);
            let probe_reader = MFCreateSourceReaderFromMediaSource(&media, None).ok()?;
            let want_size = (u64::from(profile.width) << 32) | u64::from(profile.height);
            let target_fps = profile.fps();
            let mut best: Option<(IMFMediaType, PixelFormat, u8, f64, i32)> = None;
            for i in 0..1024 {
                let Ok(kind) = probe_reader.GetNativeMediaType(VIDEO, i) else {
                    break;
                };
                if kind.GetUINT64(&MF_MT_FRAME_SIZE).ok() != Some(want_size) {
                    continue;
                }
                let Ok(subtype) = kind.GetGUID(&MF_MT_SUBTYPE) else {
                    continue;
                };
                let Some(fmt) = subtype_to_pixel_format(subtype) else {
                    continue;
                };
                let Some(rank) = format_priority(profile.pixel_format, fmt) else {
                    continue;
                };
                let ratio = kind.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let rate = (ratio >> 32) as f64 / f64::from((ratio as u32).max(1));
                let diff = (rate - target_fps).abs();
                let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(0) as i32;
                let better = match &best {
                    None => true,
                    Some((_, _, best_rank, best_diff, _)) => {
                        rank < *best_rank || (rank == *best_rank && diff < *best_diff)
                    }
                };
                if better {
                    best = Some((kind, fmt, rank, diff, stride));
                }
            }
            let (chosen, pixel_format, _, _, stride) = best?;
            drop(probe_reader);
            let callback: IMFSourceReaderCallback = Callback {
                tx,
                cancelled: cancelled.clone(),
                flushed,
                width: profile.width,
                height: profile.height,
                pixel_format,
                stride,
            }
            .into();
            attrs
                .SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)
                .ok()?;
            let reader = MFCreateSourceReaderFromMediaSource(&media, &attrs).ok()?;
            reader.SetCurrentMediaType(VIDEO, None, &chosen).ok()?;
            Some(Self {
                reader,
                _device: device,
                _runtime: runtime,
                width: profile.width,
                height: profile.height,
                pixel_format,
                pending: false,
                cancelled,
                flush_rx,
                rx,
            })
        }
    }

    pub fn read(&mut self) -> Result<Option<Frame>, ()> {
        if !self.pending {
            // SAFETY: async mode requires null output parameters. Keep just
            // one request in flight until its callback supplies an answer.
            unsafe { self.reader.ReadSample(VIDEO, 0, None, None, None, None) }.map_err(|_| ())?;
            self.pending = true;
        }
        match self.rx.recv_timeout(Duration::from_millis(50)) {
            Ok(result) => {
                self.pending = false;
                result.map(|opt| {
                    opt.map(|data| Frame {
                        data,
                        width: self.width,
                        height: self.height,
                        pixel_format: self.pixel_format,
                        missed: 0,
                    })
                })
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(()),
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        // SAFETY: keep the reader and callback alive through bounded cancellation.
        unsafe {
            if self.reader.Flush(VIDEO).is_ok() {
                let _ = self.flush_rx.recv_timeout(Duration::from_millis(300));
            }
        }
    }
}
