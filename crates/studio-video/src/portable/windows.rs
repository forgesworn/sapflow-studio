//! Media Foundation in a dedicated MTA. An async reader allows the worker
//! to release a camera even when a driver stops delivering pictures.
use super::{Device, Frame, MAX_JPEG};
use std::{
    ptr, slice,
    sync::{Arc, mpsc},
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

fn copy_frame(sample: &IMFSample) -> Result<Frame, ()> {
    // SAFETY: keep the buffer locked for the bounded copy only. Do not
    // transfer the sample, COM pointer or its backing storage to another thread.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|_| ())?;
        let mut bytes = ptr::null_mut();
        let mut length = 0;
        buffer
            .Lock(&mut bytes, None, Some(&mut length))
            .map_err(|_| ())?;
        let frame = if !bytes.is_null() && (1..=MAX_JPEG).contains(&(length as usize)) {
            Ok(Frame {
                jpeg: Arc::from(slice::from_raw_parts(bytes, length as usize)),
                missed: 0,
            })
        } else {
            Err(())
        };
        buffer.Unlock().map_err(|_| ())?;
        frame
    }
}

#[implement(IMFSourceReaderCallback)]
struct Callback(mpsc::SyncSender<Result<Option<Frame>, ()>>);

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
        let stop = MF_SOURCE_READERF_ERROR.0
            | MF_SOURCE_READERF_ENDOFSTREAM.0
            | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0;
        let result = if status.is_err() || flags & stop as u32 != 0 {
            Err(())
        } else {
            sample.as_ref().map(copy_frame).transpose()
        };
        let _ = self.0.try_send(result);
        Ok(())
    }
    fn OnFlush(&self, _: u32) -> ComResult<()> {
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

pub(super) struct Camera {
    reader: IMFSourceReader,
    _device: Active,
    _runtime: Runtime,
    pending: bool,
    rx: mpsc::Receiver<Result<Option<Frame>, ()>>,
}

impl Camera {
    pub fn open(selected: &str) -> Option<Self> {
        let runtime = Runtime::start()?;
        let source = runtime
            .sources()?
            .into_iter()
            .find(|s| id(s).as_deref() == Some(selected))?;
        let (tx, rx) = mpsc::sync_channel(1);
        let callback: IMFSourceReaderCallback = Callback(tx).into();
        let attrs = attributes()?;
        // SAFETY: all objects stay in the MTA and the reader retains the
        // callback. Only activate the exact symbolic link selected by the user.
        unsafe {
            attrs
                .SetUnknown(&MF_SOURCE_READER_ASYNC_CALLBACK, &callback)
                .ok()?;
            let media: IMFMediaSource = source.ActivateObject().ok()?;
            let device = Active(source);
            let reader = MFCreateSourceReaderFromMediaSource(&media, &attrs).ok()?;
            let mut best = None;
            let mut distance = f64::INFINITY;
            for i in 0..1024 {
                let Ok(kind) = reader.GetNativeMediaType(VIDEO, i) else {
                    break;
                };
                if kind.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_MJPG)
                    || kind.GetUINT64(&MF_MT_FRAME_SIZE).ok() != Some((1280u64 << 32) | 720)
                {
                    continue;
                }
                let ratio = kind.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let rate = (ratio >> 32) as f64 / f64::from((ratio as u32).max(1));
                if (rate - 30.).abs() < distance {
                    distance = (rate - 30.).abs();
                    best = Some(kind);
                }
            }
            reader.SetCurrentMediaType(VIDEO, None, &best?).ok()?;
            Some(Self {
                reader,
                _device: device,
                _runtime: runtime,
                pending: false,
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
        match self.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => {
                self.pending = false;
                result
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(()),
        }
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        // SAFETY: keep the reader and callback alive through cancellation.
        unsafe {
            let _ = self.reader.Flush(VIDEO);
        }
    }
}
